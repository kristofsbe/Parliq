//! `MLComputePlan` preferred-placement diagnostic (04 §3.3).
//!
//! The plan reports where Core ML *prefers* to run each op, not where it ran. Gates pair this
//! with measured latency and a `vmmap` check.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::ClassType;
use objc2::rc::autoreleasepool;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_core_ml::{
    MLCPUComputeDevice, MLComputeDeviceProtocol, MLComputePlan, MLGPUComputeDevice,
    MLModelStructure, MLModelStructureProgramBlock, MLNeuralEngineComputeDevice,
};
use objc2_foundation::NSError;

use crate::error::ns_error_text;
use crate::model::{configuration, model_url};
use crate::{ComputeUnits, CoreMlError};

/// Preferred-device counts over every op that has a device usage. Ops without one (`const`,
/// `constexpr_*` weight decompression) are counted in `ops_without_usage` and excluded from the
/// ratios.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placement {
    /// `program`, `neuralNetwork`, `pipeline` or `unknown`.
    pub structure: &'static str,
    pub ops_total: usize,
    pub ops_ane: usize,
    pub ops_gpu: usize,
    pub ops_cpu: usize,
    pub ops_other: usize,
    pub ops_without_usage: usize,
    /// Sum of `estimatedCostOfMLProgramOperation` weights per preferred device.
    pub cost_ane: f64,
    pub cost_gpu: f64,
    pub cost_cpu: f64,
    /// Op name → count, for ops whose preferred device is the CPU.
    pub cpu_ops: BTreeMap<String, usize>,
    /// Op name → count, for ops whose preferred device is the GPU.
    pub gpu_ops: BTreeMap<String, usize>,
    /// CPU-preferred ops that list the Neural Engine among their supported devices.
    pub cpu_ops_ane_supported: usize,
}

impl Placement {
    fn pct(n: usize, d: usize) -> f64 {
        if d == 0 {
            0.0
        } else {
            #[allow(clippy::cast_precision_loss)]
            let r = n as f64 * 100.0 / d as f64;
            r
        }
    }

    pub fn preferred_ane_op_pct(&self) -> f64 {
        Self::pct(self.ops_ane, self.ops_total)
    }

    pub fn preferred_gpu_op_pct(&self) -> f64 {
        Self::pct(self.ops_gpu, self.ops_total)
    }

    pub fn preferred_cpu_op_pct(&self) -> f64 {
        Self::pct(self.ops_cpu, self.ops_total)
    }

    /// Cost-weighted Neural Engine share (`None` when Core ML gave no costs).
    pub fn ane_cost_pct(&self) -> Option<f64> {
        let total = self.cost_ane + self.cost_gpu + self.cost_cpu;
        (total > 0.0).then(|| self.cost_ane * 100.0 / total)
    }
}

#[derive(Clone, Copy)]
enum Device {
    Ane,
    Gpu,
    Cpu,
    Other,
}

fn classify(dev: &ProtocolObject<dyn MLComputeDeviceProtocol>) -> Device {
    if dev.isKindOfClass(MLNeuralEngineComputeDevice::class()) {
        Device::Ane
    } else if dev.isKindOfClass(MLGPUComputeDevice::class()) {
        Device::Gpu
    } else if dev.isKindOfClass(MLCPUComputeDevice::class()) {
        Device::Cpu
    } else {
        Device::Other
    }
}

fn record(p: &mut Placement, dev: Device, name: String, cost: f64, ane_supported: bool) {
    p.ops_total += 1;
    match dev {
        Device::Ane => {
            p.ops_ane += 1;
            p.cost_ane += cost;
        }
        Device::Gpu => {
            p.ops_gpu += 1;
            p.cost_gpu += cost;
            *p.gpu_ops.entry(name).or_default() += 1;
        }
        Device::Cpu => {
            p.ops_cpu += 1;
            p.cost_cpu += cost;
            if ane_supported {
                p.cpu_ops_ane_supported += 1;
            }
            *p.cpu_ops.entry(name).or_default() += 1;
        }
        Device::Other => p.ops_other += 1,
    }
}

fn walk_block(plan: &MLComputePlan, block: &MLModelStructureProgramBlock, p: &mut Placement) {
    // SAFETY: plain reads on structures owned by `plan`, inside its completion handler.
    unsafe {
        for op in block.operations().iter() {
            let name = op.operatorName().to_string();
            match plan.computeDeviceUsageForMLProgramOperation(&op) {
                Some(usage) => {
                    let dev = classify(&usage.preferredComputeDevice());
                    let ane_supported = usage
                        .supportedComputeDevices()
                        .iter()
                        .any(|d| matches!(classify(&d), Device::Ane));
                    let cost = plan
                        .estimatedCostOfMLProgramOperation(&op)
                        .map_or(0.0, |c| c.weight());
                    record(p, dev, name, cost, ane_supported);
                }
                None => p.ops_without_usage += 1,
            }
            for inner in op.blocks().iter() {
                walk_block(plan, &inner, p);
            }
        }
    }
}

fn walk_structure(plan: &MLComputePlan, s: &MLModelStructure, p: &mut Placement) {
    // SAFETY: plain reads on structures owned by `plan`.
    unsafe {
        if let Some(program) = s.program() {
            if p.structure == "unknown" {
                p.structure = "program";
            }
            for f in program.functions().objects() {
                walk_block(plan, &f.block(), p);
            }
        } else if let Some(nn) = s.neuralNetwork() {
            if p.structure == "unknown" {
                p.structure = "neuralNetwork";
            }
            for layer in nn.layers().iter() {
                let name = layer.r#type().to_string();
                match plan.computeDeviceUsageForNeuralNetworkLayer(&layer) {
                    Some(usage) => {
                        let dev = classify(&usage.preferredComputeDevice());
                        let ane_supported = usage
                            .supportedComputeDevices()
                            .iter()
                            .any(|d| matches!(classify(&d), Device::Ane));
                        record(p, dev, name, 0.0, ane_supported);
                    }
                    None => p.ops_without_usage += 1,
                }
            }
        } else if let Some(pipe) = s.pipeline() {
            p.structure = "pipeline";
            for sub in pipe.subModels().iter() {
                walk_structure(plan, &sub, p);
            }
        }
    }
}

/// Builds the compute plan for a compiled model and counts preferred devices. Blocks until
/// Core ML calls back (bounded by `timeout`).
pub fn compute_plan(
    path: &Path,
    units: ComputeUnits,
    timeout: Duration,
) -> Result<Placement, CoreMlError> {
    let url = model_url(path)?;
    let config = configuration(units);
    let (tx, rx) = mpsc::channel::<Result<Placement, String>>();
    let handler = RcBlock::new(move |plan: *mut MLComputePlan, err: *mut NSError| {
        let res = autoreleasepool(|_| {
            // SAFETY: Core ML passes either a valid plan or a valid error for the duration of
            // the handler.
            match unsafe { (plan.as_ref(), err.as_ref()) } {
                (Some(plan), _) => {
                    let mut p = Placement {
                        structure: "unknown",
                        ..Placement::default()
                    };
                    // SAFETY: plain property read.
                    walk_structure(plan, &*unsafe { plan.modelStructure() }, &mut p);
                    Ok(p)
                }
                (None, Some(e)) => Err(ns_error_text(e)),
                (None, None) => Err("no plan and no error".to_owned()),
            }
        });
        let _ = tx.send(res);
    });
    // SAFETY: valid URL, configuration and a completion handler with the declared signature.
    unsafe {
        MLComputePlan::loadContentsOfURL_configuration_completionHandler(&url, &config, &handler);
    }
    let err = |msg: String| CoreMlError::Plan {
        path: path.display().to_string(),
        msg,
    };
    match rx.recv_timeout(timeout) {
        Ok(Ok(p)) => Ok(p),
        Ok(Err(msg)) => Err(err(msg)),
        Err(_) => Err(err(format!("no callback within {timeout:?}"))),
    }
}
