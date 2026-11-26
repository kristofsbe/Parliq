//! Shared pause / cancel state and the frame writer.
//!
//! Safe points (02b): the job thread calls [`Control::checkpoint`] before every backend
//! call. A pause that arrives while the job thread is idle is acknowledged by the reader
//! thread at once; one that arrives mid-call is acknowledged at the next safe point, with
//! the sample cursor actually reached. While paused, no backend call starts.

use parliq_core::{JobId, SampleIndex};
use parliq_ipc::frame;
use parliq_ipc::worker::{WorkerCmd, WorkerReady, WorkerResp};
use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// Stdout, frames only. Cloned between the reader and job threads.
#[derive(Clone)]
pub struct Out(Arc<Mutex<std::io::Stdout>>);

impl Out {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(std::io::stdout())))
    }

    fn lock(&self) -> MutexGuard<'_, std::io::Stdout> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Writes one reply. A broken pipe means the client is gone; the reader thread will
    /// see EOF and stop the worker, so the error is only logged.
    pub fn send(&self, resp: &WorkerResp) {
        let mut w = self.lock();
        if let Err(e) = frame::write(&mut *w, resp) {
            tracing::warn!("reply not sent: {e}");
        }
    }

    pub fn send_ready(&self, ready: &WorkerReady) -> anyhow::Result<()> {
        let mut w = self.lock();
        frame::write(&mut *w, ready)?;
        w.flush()?;
        Ok(())
    }
}

#[derive(Default)]
struct State {
    job: Option<JobId>,
    /// Requested pause generation, until resumed.
    pause: Option<u64>,
    pause_acked: bool,
    /// Requested cancel generation, until the job thread acknowledges it.
    cancel: Option<u64>,
    /// The job thread is between a safe point and the end of its command.
    busy: bool,
    /// Take samples the active unit has consumed.
    through: Option<SampleIndex>,
    closed: bool,
}

#[derive(Default)]
pub struct Control {
    st: Mutex<State>,
    cv: Condvar,
}

/// Why the job thread must stop the current unit.
pub enum Stop {
    Cancelled,
    Closed,
}

impl Control {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Reader thread: applies pause, resume and cancel as soon as they arrive.
    pub fn on_command(&self, cmd: &WorkerCmd, out: &Out) {
        let mut st = self.lock();
        match *cmd {
            WorkerCmd::Pause { job, generation } => {
                st.pause = Some(generation);
                st.pause_acked = false;
                if !st.busy {
                    out.send(&WorkerResp::Paused {
                        job,
                        generation,
                        through: st.through,
                    });
                    st.pause_acked = true;
                }
            }
            WorkerCmd::Resume { generation, .. } => {
                if st.pause.is_some_and(|g| generation >= g) {
                    st.pause = None;
                    st.pause_acked = false;
                }
            }
            WorkerCmd::Cancel { generation, .. } => {
                st.cancel = Some(generation);
                st.pause = None;
            }
            _ => {}
        }
        self.cv.notify_all();
    }

    pub fn close(&self) {
        self.lock().closed = true;
        self.cv.notify_all();
    }

    pub fn set_job(&self, job: JobId) {
        self.lock().job = Some(job);
    }

    pub fn set_through(&self, through: Option<SampleIndex>) {
        self.lock().through = through;
    }

    /// Job thread, before a backend call: acknowledges a pending pause at this point and
    /// waits until resumed; returns a pending cancel or a closed pipe instead.
    pub fn checkpoint(&self, out: &Out) -> Result<(), Stop> {
        let mut st = self.lock();
        st.busy = true;
        loop {
            if st.closed {
                return Err(Stop::Closed);
            }
            if st.cancel.is_some() {
                return Err(Stop::Cancelled);
            }
            let Some(generation) = st.pause else {
                return Ok(());
            };
            if !st.pause_acked {
                if let Some(job) = st.job {
                    out.send(&WorkerResp::Paused {
                        job,
                        generation,
                        through: st.through,
                    });
                }
                st.pause_acked = true;
            }
            st = self.cv.wait(st).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Job thread, after its command: idle again. A pause that came in mid-call and found
    /// no later safe point is acknowledged here.
    pub fn idle(&self, out: &Out) {
        let mut st = self.lock();
        st.busy = false;
        if let (Some(generation), false, Some(job)) = (st.pause, st.pause_acked, st.job) {
            out.send(&WorkerResp::Paused {
                job,
                generation,
                through: st.through,
            });
            st.pause_acked = true;
        }
    }

    /// Takes a pending cancel (the job thread acknowledges it).
    pub fn take_cancel(&self) -> Option<u64> {
        self.lock().cancel.take()
    }
}
