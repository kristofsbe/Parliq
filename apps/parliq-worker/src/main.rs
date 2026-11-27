//! Parliq worker: Labs benches and optional inference runtimes over inherited pipes
//! (02b §Worker protocol, 04 §5.1, 09 §1).
//!
//! Stdin carries client frames, stdout worker frames only, stderr bounded diagnostics. A
//! reader thread decodes frames: pause, resume and cancel update the shared [`Control`]
//! at once (and are acknowledged there when the job thread is idle); everything else
//! queues for the job thread, which runs one backend call per command and stops at a
//! safe point before each. The worker exits on EOF, `Shutdown`, a failed handshake or
//! after a bounded idle period (bench role only: the daily role lives until the agent's
//! residency parks it, 04 §5.2).

mod control;
mod job;
mod os;

use control::{Control, Out};
use parliq_ipc::frame::{self, FrameError};
use parliq_ipc::worker::{
    PROTOCOL_MAJOR, PROTOCOL_MINOR, WorkerCmd, WorkerInit, WorkerReady, WorkerRole,
};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

/// Default bounded idle before the worker exits on its own (02b).
const IDLE_EXIT: Duration = Duration::from_secs(120);

/// What the reader thread hands the job thread.
pub enum Inbox {
    Cmd(WorkerCmd),
    /// Stdin closed or a malformed frame: the client is gone or broken.
    Closed(String),
}

fn main() -> ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_env("PARLIQ_WORKER_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e:#}");
            ExitCode::from(2)
        }
    }
}

fn run() -> anyhow::Result<()> {
    let mut stdin = std::io::stdin();
    let out = Out::new();
    let init: WorkerInit = frame::read(&mut stdin)?;
    if init.protocol_major != PROTOCOL_MAJOR {
        anyhow::bail!(
            "handshake refused: protocol {}.{} role {:?} (this worker: {PROTOCOL_MAJOR}.x)",
            init.protocol_major,
            init.protocol_minor,
            init.role
        );
    }
    // Highest common minor of the shared major (02b); the daily role needs minor 1.
    let minor = PROTOCOL_MINOR.min(init.protocol_minor);
    if init.role == WorkerRole::Daily && minor < 1 {
        anyhow::bail!("handshake refused: the daily role needs protocol 1.1");
    }
    out.send_ready(&WorkerReady {
        protocol_major: PROTOCOL_MAJOR,
        protocol_minor: minor,
        nonce: init.nonce,
        capabilities: parliq_backends::adapters()
            .into_iter()
            .map(String::from)
            .collect(),
        pid: std::process::id(),
    })?;
    let idle = match init.role {
        // The agent's residency decides when a daily worker ends (EOF or Shutdown).
        WorkerRole::Daily => Duration::MAX,
        WorkerRole::Bench => std::env::var("PARLIQ_WORKER_IDLE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(IDLE_EXIT, Duration::from_secs),
    };

    let control = Arc::new(Control::default());
    let (tx, rx) = mpsc::channel();
    {
        let control = control.clone();
        let out = out.clone();
        std::thread::Builder::new()
            .name("worker-reader".into())
            .spawn(move || reader(stdin, &control, &out, &tx))?;
    }
    job::Worker::new(control, out, init.role).run(&rx, idle);
    Ok(())
}

/// Decodes client frames until EOF; control commands take effect immediately.
fn reader(mut stdin: std::io::Stdin, control: &Control, out: &Out, tx: &mpsc::Sender<Inbox>) {
    loop {
        let msg = match frame::read::<_, WorkerCmd>(&mut stdin) {
            Ok(cmd) => {
                control.on_command(&cmd, out);
                Inbox::Cmd(cmd)
            }
            Err(FrameError::Eof) => Inbox::Closed("stdin closed".into()),
            Err(e) => Inbox::Closed(format!("bad frame: {e}")),
        };
        let closed = matches!(msg, Inbox::Closed(_));
        if closed {
            control.close();
        }
        if tx.send(msg).is_err() || closed {
            return;
        }
    }
}
