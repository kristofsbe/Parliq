//! `MLModel` loading, I/O description and prediction.

use std::path::Path;

use objc2::AllocAnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_core_ml::{
    MLComputeUnits, MLDictionaryFeatureProvider, MLFeatureDescription, MLFeatureProvider,
    MLFeatureType, MLFeatureValue, MLModel, MLModelConfiguration, MLMultiArrayShapeConstraintType,
};
use objc2_foundation::{NSDictionary, NSString, NSURL};

use crate::error::ns_error_text;
use crate::tensor::usize_vec;
use crate::{CoreMlError, DType, Tensor};

/// Compute units for `MLModelConfiguration`. Parliq's daily path is always
/// `CpuAndNeuralEngine` (04 §3.1 zero-Metal policy); the others exist for diagnosis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComputeUnits {
    CpuAndNeuralEngine,
    CpuOnly,
    CpuAndGpu,
    All,
}

impl ComputeUnits {
    pub(crate) fn to_ml(self) -> MLComputeUnits {
        match self {
            Self::CpuAndNeuralEngine => MLComputeUnits::CPUAndNeuralEngine,
            Self::CpuOnly => MLComputeUnits::CPUOnly,
            Self::CpuAndGpu => MLComputeUnits::CPUAndGPU,
            Self::All => MLComputeUnits::All,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::CpuAndNeuralEngine => "cpuAndNeuralEngine",
            Self::CpuOnly => "cpuOnly",
            Self::CpuAndGpu => "cpuAndGPU",
            Self::All => "all",
        }
    }
}

pub(crate) fn configuration(units: ComputeUnits) -> Retained<MLModelConfiguration> {
    // SAFETY: plain object creation and property set.
    unsafe {
        let config = MLModelConfiguration::new();
        config.setComputeUnits(units.to_ml());
        config
    }
}

pub(crate) fn model_url(path: &Path) -> Result<Retained<NSURL>, CoreMlError> {
    NSURL::from_directory_path(path).ok_or_else(|| CoreMlError::BadPath(path.display().to_string()))
}

/// One input, output or state of a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureInfo {
    pub name: String,
    /// `multiArray`, `int64`, `double`, `string`, `state`, ...
    pub kind: &'static str,
    /// Default shape for multi-arrays and states (empty otherwise).
    pub shape: Vec<usize>,
    pub dtype: Option<DType>,
    /// `fixed`, `enumerated [..]` or `range [..]` for flexible multi-arrays.
    pub shape_constraint: String,
    pub optional: bool,
}

/// A model's declared interface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelIo {
    pub inputs: Vec<FeatureInfo>,
    pub outputs: Vec<FeatureInfo>,
    pub states: Vec<FeatureInfo>,
}

impl ModelIo {
    pub fn input(&self, name: &str) -> Option<&FeatureInfo> {
        self.inputs.iter().find(|f| f.name == name)
    }

    pub fn output(&self, name: &str) -> Option<&FeatureInfo> {
        self.outputs.iter().find(|f| f.name == name)
    }
}

fn kind_name(t: MLFeatureType) -> &'static str {
    match t {
        MLFeatureType::Int64 => "int64",
        MLFeatureType::Double => "double",
        MLFeatureType::String => "string",
        MLFeatureType::Image => "image",
        MLFeatureType::MultiArray => "multiArray",
        MLFeatureType::Dictionary => "dictionary",
        MLFeatureType::Sequence => "sequence",
        MLFeatureType::State => "state",
        _ => "invalid",
    }
}

fn feature_info(desc: &MLFeatureDescription) -> FeatureInfo {
    // SAFETY: plain property reads on a model description owned by a loaded model.
    unsafe {
        let mut info = FeatureInfo {
            name: desc.name().to_string(),
            kind: kind_name(desc.r#type()),
            shape: Vec::new(),
            dtype: None,
            shape_constraint: String::new(),
            optional: desc.isOptional(),
        };
        if let Some(c) = desc.multiArrayConstraint() {
            info.shape = usize_vec(&c.shape());
            info.dtype = DType::from_ml(c.dataType());
            let sc = c.shapeConstraint();
            info.shape_constraint = match sc.r#type() {
                MLMultiArrayShapeConstraintType::Enumerated => {
                    let shapes: Vec<Vec<usize>> = sc
                        .enumeratedShapes()
                        .iter()
                        .map(|s| usize_vec(&s))
                        .collect();
                    format!("enumerated {shapes:?}")
                }
                MLMultiArrayShapeConstraintType::Range => {
                    let ranges: Vec<String> = sc
                        .sizeRangeForDimension()
                        .iter()
                        .map(|v| {
                            let r = v.rangeValue();
                            if r.length > 1_000_000_000 {
                                format!("{}..", r.location)
                            } else {
                                format!("{}..={}", r.location, r.location + r.length)
                            }
                        })
                        .collect();
                    format!("range [{}]", ranges.join(", "))
                }
                _ => "fixed".to_owned(),
            };
        }
        if let Some(s) = desc.stateConstraint() {
            info.shape = usize_vec(&s.bufferShape());
            info.dtype = DType::from_ml(s.dataType());
        }
        info
    }
}

fn sorted_infos(dict: &NSDictionary<NSString, MLFeatureDescription>) -> Vec<FeatureInfo> {
    let mut v: Vec<FeatureInfo> = dict.objects().map(|d| feature_info(&d)).collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// A loaded, compiled Core ML model (`.mlmodelc`). Not `Send`: engine thread only.
pub struct CoreMlModel {
    model: Retained<MLModel>,
    units: ComputeUnits,
}

impl std::fmt::Debug for CoreMlModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreMlModel")
            .field("units", &self.units)
            .finish_non_exhaustive()
    }
}

impl CoreMlModel {
    /// Loads a compiled `.mlmodelc` directory with the given compute units.
    pub fn load(path: &Path, units: ComputeUnits) -> Result<Self, CoreMlError> {
        let url = model_url(path)?;
        let config = configuration(units);
        autoreleasepool(|_| {
            // SAFETY: valid file URL and configuration.
            unsafe { MLModel::modelWithContentsOfURL_configuration_error(&url, &config) }
        })
        .map(|model| Self { model, units })
        .map_err(|e| CoreMlError::Load {
            path: path.display().to_string(),
            msg: ns_error_text(&e),
        })
    }

    pub fn units(&self) -> ComputeUnits {
        self.units
    }

    /// The declared inputs, outputs and states, sorted by name.
    pub fn io(&self) -> ModelIo {
        autoreleasepool(|_| {
            // SAFETY: plain property reads.
            let desc = unsafe { self.model.modelDescription() };
            // SAFETY: as above.
            unsafe {
                ModelIo {
                    inputs: sorted_infos(&desc.inputDescriptionsByName()),
                    outputs: sorted_infos(&desc.outputDescriptionsByName()),
                    states: sorted_infos(&desc.stateDescriptionsByName()),
                }
            }
        })
    }

    /// Runs one prediction. Every autoreleased object made on the way is drained before
    /// returning (04 §3.1); the returned outputs are retained, not autoreleased.
    pub fn predict(&self, inputs: &[(&str, &Tensor)]) -> Result<Outputs, CoreMlError> {
        autoreleasepool(|_| {
            let keys: Vec<Retained<NSString>> =
                inputs.iter().map(|(k, _)| NSString::from_str(k)).collect();
            let values: Vec<Retained<MLFeatureValue>> = inputs
                .iter()
                // SAFETY: wraps a valid MLMultiArray.
                .map(|(_, t)| unsafe { MLFeatureValue::featureValueWithMultiArray(t.array()) })
                .collect();
            let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
            let value_refs: Vec<&AnyObject> = values.iter().map(|v| v.as_ref()).collect();
            let dict = NSDictionary::<NSString, AnyObject>::from_slices(&key_refs, &value_refs);
            // SAFETY: the dictionary maps feature names to MLFeatureValues, as required.
            let provider = unsafe {
                MLDictionaryFeatureProvider::initWithDictionary_error(
                    MLDictionaryFeatureProvider::alloc(),
                    &dict,
                )
            }
            .map_err(|e| CoreMlError::Predict(ns_error_text(&e)))?;
            let provider = ProtocolObject::<dyn MLFeatureProvider>::from_ref(&*provider);
            // SAFETY: inputs were validated by Core ML when the provider was made; the model is
            // used from the thread that loaded it.
            let out = unsafe { self.model.predictionFromFeatures_error(provider) }
                .map_err(|e| CoreMlError::Predict(ns_error_text(&e)))?;
            collect_outputs(&out)
        })
    }
}

fn collect_outputs(out: &ProtocolObject<dyn MLFeatureProvider>) -> Result<Outputs, CoreMlError> {
    // SAFETY: plain reads on the returned feature provider.
    let names = unsafe { out.featureNames() };
    let mut items = Vec::with_capacity(names.len());
    for name in names.iter() {
        // SAFETY: `name` came from `featureNames`.
        let value = unsafe { out.featureValueForName(&name) };
        // SAFETY: plain property read.
        if let Some(array) = value.and_then(|v| unsafe { v.multiArrayValue() }) {
            items.push((name.to_string(), Tensor::from_array(array)));
        }
    }
    items.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Outputs { items })
}

/// Multi-array outputs of one prediction, by name.
#[derive(Debug)]
pub struct Outputs {
    items: Vec<(String, Tensor)>,
}

impl Outputs {
    pub fn get(&self, name: &str) -> Result<&Tensor, CoreMlError> {
        self.items
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t)
            .ok_or_else(|| CoreMlError::MissingOutput(name.to_owned()))
    }

    /// Takes ownership of one output (e.g. to feed a cache back as the next input).
    pub fn take(&mut self, name: &str) -> Result<Tensor, CoreMlError> {
        let i = self
            .items
            .iter()
            .position(|(n, _)| n == name)
            .ok_or_else(|| CoreMlError::MissingOutput(name.to_owned()))?;
        Ok(self.items.swap_remove(i).1)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|(n, _)| n.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Tensor)> {
        self.items.iter().map(|(n, t)| (n.as_str(), t))
    }
}
