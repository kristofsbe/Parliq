use objc2_foundation::NSError;

/// Errors from the Core ML layer. Native `NSError`s are flattened to their description so the
/// error is `Send` and can cross to the engine handle.
#[derive(Debug, thiserror::Error)]
pub enum CoreMlError {
    #[error("not a valid model path: {0}")]
    BadPath(String),
    #[error("loading {path}: {msg}")]
    Load { path: String, msg: String },
    #[error("compute plan for {path}: {msg}")]
    Plan { path: String, msg: String },
    #[error("prediction failed: {0}")]
    Predict(String),
    #[error("model has no output named `{0}`")]
    MissingOutput(String),
    #[error("tensor: {0}")]
    Tensor(String),
    #[error("proc_pid_rusage failed: {0}")]
    Rusage(std::io::Error),
}

pub(crate) fn ns_error_text(err: &NSError) -> String {
    format!(
        "{} (domain {}, code {})",
        err.localizedDescription(),
        err.domain(),
        err.code()
    )
}
