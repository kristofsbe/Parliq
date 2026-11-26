//! The prediction network and joint as two ORT graphs behind `parliq_decode::DecoderRunner`,
//! so the greedy loop and its token evidence are the shared Rust code (04 §4.2, §5).

use ort::session::Session;
use ort::value::Tensor;
use parliq_decode::{DecodeError, DecoderRunner, DecoderSpec, LstmState};
use std::cell::RefCell;
use std::rc::Rc;

fn runner_err(e: impl std::fmt::Display) -> DecodeError {
    DecodeError::Runner(e.to_string())
}

/// Graph I/O names, resolved by position at load (the adapter contract pins the order:
/// decoder `targets, target_length, h, c → outputs, lengths, h, c`; joint
/// `encoder_outputs, decoder_outputs → logits`).
#[derive(Clone, Debug)]
pub(crate) struct StepNames {
    pub dec_in: [String; 4],
    pub dec_out: [String; 4],
    pub joint_in: [String; 2],
    pub joint_out: String,
}

pub struct OrtStepRunner {
    dec: Rc<RefCell<Session>>,
    joint: Rc<RefCell<Session>>,
    names: Rc<StepNames>,
    spec: DecoderSpec,
    token: Tensor<i32>,
    token_len: Tensor<i32>,
    h: Tensor<f32>,
    c: Tensor<f32>,
    enc: Tensor<f32>,
    pred: Tensor<f32>,
}

fn copy(src: &[f32], dst: &mut [f32]) -> Result<(), DecodeError> {
    if src.len() != dst.len() {
        return Err(DecodeError::Shape(format!(
            "runner produced {} values, expected {}",
            src.len(),
            dst.len()
        )));
    }
    dst.copy_from_slice(src);
    Ok(())
}

impl OrtStepRunner {
    pub(crate) fn new(
        dec: Rc<RefCell<Session>>,
        joint: Rc<RefCell<Session>>,
        names: Rc<StepNames>,
        spec: DecoderSpec,
    ) -> Result<Self, DecodeError> {
        let layers = spec.lstm_layers;
        let state = vec![0.0f32; layers * spec.pred_dim];
        let shape = [layers as i64, 1, spec.pred_dim as i64];
        Ok(Self {
            token: Tensor::from_array(([1i64, 1], vec![0i32])).map_err(runner_err)?,
            token_len: Tensor::from_array(([1i64], vec![1i32])).map_err(runner_err)?,
            h: Tensor::from_array((shape, state.clone())).map_err(runner_err)?,
            c: Tensor::from_array((shape, state)).map_err(runner_err)?,
            enc: Tensor::from_array(([1i64, spec.enc_dim as i64, 1], vec![0.0f32; spec.enc_dim]))
                .map_err(runner_err)?,
            pred: Tensor::from_array((
                [1i64, spec.pred_dim as i64, 1],
                vec![0.0f32; spec.pred_dim],
            ))
            .map_err(runner_err)?,
            dec,
            joint,
            names,
            spec,
        })
    }
}

impl DecoderRunner for OrtStepRunner {
    fn spec(&self) -> &DecoderSpec {
        &self.spec
    }

    fn step_predictor(
        &mut self,
        token_id: u32,
        state: &mut LstmState,
        pred_out: &mut [f32],
    ) -> Result<(), DecodeError> {
        let tok = i32::try_from(token_id).map_err(runner_err)?;
        self.token.extract_tensor_mut().1[0] = tok;
        copy(&state.h, self.h.extract_tensor_mut().1)?;
        copy(&state.c, self.c.extract_tensor_mut().1)?;
        let n = &self.names;
        let mut dec = self.dec.borrow_mut();
        let out = dec
            .run(ort::inputs![
                n.dec_in[0].as_str() => &self.token,
                n.dec_in[1].as_str() => &self.token_len,
                n.dec_in[2].as_str() => &self.h,
                n.dec_in[3].as_str() => &self.c,
            ])
            .map_err(runner_err)?;
        let (_, d) = out[n.dec_out[0].as_str()]
            .try_extract_tensor::<f32>()
            .map_err(runner_err)?;
        copy(d, pred_out)?;
        let (_, h) = out[n.dec_out[2].as_str()]
            .try_extract_tensor::<f32>()
            .map_err(runner_err)?;
        copy(h, &mut state.h)?;
        let (_, c) = out[n.dec_out[3].as_str()]
            .try_extract_tensor::<f32>()
            .map_err(runner_err)?;
        copy(c, &mut state.c)
    }

    fn step_joint(
        &mut self,
        enc_t: &[f32],
        pred_out: &[f32],
        logits_out: &mut [f32],
    ) -> Result<(), DecodeError> {
        copy(enc_t, self.enc.extract_tensor_mut().1)?;
        copy(pred_out, self.pred.extract_tensor_mut().1)?;
        let n = &self.names;
        let mut joint = self.joint.borrow_mut();
        let out = joint
            .run(ort::inputs![
                n.joint_in[0].as_str() => &self.enc,
                n.joint_in[1].as_str() => &self.pred,
            ])
            .map_err(runner_err)?;
        let (_, l) = out[n.joint_out.as_str()]
            .try_extract_tensor::<f32>()
            .map_err(runner_err)?;
        copy(l, logits_out)
    }
}
