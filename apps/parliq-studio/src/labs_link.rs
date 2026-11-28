//! Studio › Labs data (02b Labs requests). The agent runs every bench (09 §1, 13 §2.13);
//! Studio asks for choices, runs, results, exports and Cleanup A/B, from a worker thread so
//! the UI never waits. Without an agent, [`LocalLabs`] reads stored runs from the store
//! read-only (and renders exports from it); starting or stopping a bench needs the agent.

use crate::ipc_client::{CALL_TIMEOUT, Client, refused};
use parliq_core::LeaseId;
use parliq_ipc::bench::BenchAction;
use parliq_ipc::bench::{
    BenchAttemptView, BenchChoices, BenchRunSummary, BenchRunView, BenchSpec, BenchTakeResultView,
    CleanupAbSpec, CleanupAbView, ExportFormat, MAX_EXPORT_CHUNK, MAX_RESULTS_PAGE, decode_bytes,
    export_digest,
};
use parliq_ipc::{IpcRequest, IpcResponse, Page};
use parliq_store::StoreReader;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Runs listed per page.
pub const RUNS_PAGE: u16 = 50;
/// A bench can take a while to freeze a large corpus before it answers.
const START_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
pub enum LabsCall {
    Choices,
    Runs,
    Run {
        run: String,
    },
    Results {
        attempt: String,
    },
    Start(BenchSpec),
    Stop {
        run: String,
    },
    /// Every export format of `run`, written into `dir`.
    Export {
        run: String,
        dir: PathBuf,
    },
    Ab(CleanupAbSpec),
}

/// A run and its attempts (boxed: replies queue by value).
pub type RunPair = Box<(BenchRunView, Vec<BenchAttemptView>)>;

#[derive(Clone, Debug, PartialEq)]
pub enum LabsReply {
    Choices(Result<BenchChoices, String>),
    Runs(Result<Vec<BenchRunSummary>, String>),
    Run {
        run: String,
        view: Result<Option<RunPair>, String>,
    },
    Results {
        attempt: String,
        rows: Result<Vec<BenchTakeResultView>, String>,
    },
    Started(Result<String, String>),
    Stopped(Result<(), String>),
    Exported {
        run: String,
        files: Result<Vec<PathBuf>, String>,
    },
    Ab(Result<Box<CleanupAbView>, String>),
}

/// Where Labs data comes from.
pub trait LabsSource: Send {
    fn perform(&mut self, call: LabsCall) -> LabsReply;
}

/// The agent over IPC.
pub struct IpcLabs(pub Arc<Client>);

/// The store, read-only: no agent answered.
pub struct LocalLabs(pub StoreReader);

/// No History and no agent.
pub struct NoLabs(pub String);

const NEEDS_AGENT: &str =
    "needs the agent: the bench runs inside Parliq, which isn't running or didn't answer";

fn call(c: &Client, r: IpcRequest, timeout: Duration) -> Result<IpcResponse, String> {
    let resp = c.call(r, timeout)?;
    match refused(&resp) {
        Some(m) => Err(m),
        None => Ok(resp),
    }
}

fn unexpected<T>() -> Result<T, String> {
    Err("unexpected reply from the agent".into())
}

fn page(limit: u16) -> Page {
    Page {
        cursor: None,
        limit,
    }
}

impl LabsSource for IpcLabs {
    fn perform(&mut self, c: LabsCall) -> LabsReply {
        let cl = &self.0;
        match c {
            LabsCall::Choices => LabsReply::Choices(
                match call(
                    cl,
                    IpcRequest::ListBenchCorpora { page: page(50) },
                    CALL_TIMEOUT,
                ) {
                    Ok(IpcResponse::Corpora(c)) => Ok(c),
                    Ok(_) => unexpected(),
                    Err(e) => Err(e),
                },
            ),
            LabsCall::Runs => LabsReply::Runs(
                match call(
                    cl,
                    IpcRequest::ListBenchRuns {
                        page: page(RUNS_PAGE),
                    },
                    CALL_TIMEOUT,
                ) {
                    Ok(IpcResponse::BenchRuns(p)) => Ok(p.items),
                    Ok(_) => unexpected(),
                    Err(e) => Err(e),
                },
            ),
            LabsCall::Run { run } => {
                let view = match call(
                    cl,
                    IpcRequest::GetBenchRun {
                        run: run.clone(),
                        page: page(50),
                    },
                    CALL_TIMEOUT,
                ) {
                    Ok(IpcResponse::BenchRun { run, attempts }) => {
                        Ok(Some(Box::new((*run, attempts.items))))
                    }
                    Ok(_) => unexpected(),
                    Err(e) if e.starts_with("Gone") => Ok(None),
                    Err(e) => Err(e),
                };
                LabsReply::Run { run, view }
            }
            LabsCall::Results { attempt } => {
                let mut rows = Vec::new();
                let mut cursor = None;
                let res = loop {
                    match call(
                        cl,
                        IpcRequest::GetBenchResults {
                            attempt: attempt.clone(),
                            page: Page {
                                cursor: cursor.take(),
                                limit: MAX_RESULTS_PAGE,
                            },
                        },
                        CALL_TIMEOUT,
                    ) {
                        Ok(IpcResponse::BenchResults(p)) => {
                            rows.extend(p.items);
                            match p.next_cursor {
                                Some(c) if rows.len() < 500 => cursor = Some(c),
                                _ => break Ok(rows),
                            }
                        }
                        Ok(_) => break unexpected(),
                        Err(e) => break Err(e),
                    }
                };
                LabsReply::Results { attempt, rows: res }
            }
            LabsCall::Start(spec) => LabsReply::Started(
                match call(cl, IpcRequest::StartBench { spec }, START_TIMEOUT) {
                    Ok(IpcResponse::BenchAccepted { run }) => Ok(run),
                    Ok(_) => unexpected(),
                    Err(e) => Err(e),
                },
            ),
            LabsCall::Stop { run } => LabsReply::Stopped(
                match call(
                    cl,
                    IpcRequest::ControlBench {
                        run,
                        expected: 0,
                        action: BenchAction::Cancel,
                    },
                    CALL_TIMEOUT,
                ) {
                    Ok(_) => Ok(()),
                    Err(e) => Err(e),
                },
            ),
            LabsCall::Export { run, dir } => {
                let files = ExportFormat::ALL
                    .iter()
                    .map(|f| export_one(cl, &run, *f, &dir))
                    .collect::<Result<Vec<_>, _>>();
                LabsReply::Exported { run, files }
            }
            LabsCall::Ab(spec) => LabsReply::Ab(
                match call(cl, IpcRequest::RunCleanupAb { spec }, CALL_TIMEOUT) {
                    Ok(IpcResponse::CleanupAb(v)) => Ok(v),
                    Ok(_) => unexpected(),
                    Err(e) => Err(e),
                },
            ),
        }
    }
}

/// One export: `ExportBench`, then `ReadExport` chunks, checked against the lease's
/// digest, then written to `dir` under the agent's suggested name.
fn export_one(c: &Client, run: &str, format: ExportFormat, dir: &Path) -> Result<PathBuf, String> {
    let IpcResponse::ExportLease {
        lease,
        suggested_name,
        length,
        digest,
    } = call(
        c,
        IpcRequest::ExportBench {
            run: run.to_owned(),
            expected: 0,
            format,
        },
        CALL_TIMEOUT,
    )?
    else {
        return unexpected();
    };
    let bytes = read_all(c, lease, length)?;
    if export_digest(&bytes) != digest {
        return Err("the export changed while it was read".into());
    }
    write_export(dir, &suggested_name, &bytes)
}

fn read_all(c: &Client, lease: LeaseId, length: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(length as usize);
    let mut offset = 0u64;
    loop {
        let IpcResponse::ExportChunk {
            bytes_base64,
            next_offset,
            ..
        } = call(
            c,
            IpcRequest::ReadExport {
                lease,
                offset,
                limit: MAX_EXPORT_CHUNK,
            },
            CALL_TIMEOUT,
        )?
        else {
            return unexpected();
        };
        out.extend(decode_bytes(&bytes_base64).ok_or("export chunk isn't base64")?);
        match next_offset {
            Some(n) if n > offset => offset = n,
            Some(_) => return Err("export read made no progress".into()),
            None => return Ok(out),
        }
    }
}

/// Writes atomically (unpredictable temp file created with `O_CREAT|O_EXCL` so symlinks
/// are never followed, then rename) into a directory the user chose.
pub fn write_export(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write as _;
    if name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(format!("refusing export name {name:?}"));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(name);
    let nonce = parliq_core::RequestId::new();
    let tmp = dir.join(format!(".{name}.{nonce}.part"));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let write = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if let Err(e) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(path)
}

impl LabsSource for LocalLabs {
    fn perform(&mut self, c: LabsCall) -> LabsReply {
        let r = &self.0;
        match c {
            LabsCall::Choices => LabsReply::Choices(Err(NEEDS_AGENT.into())),
            LabsCall::Runs => LabsReply::Runs(
                parliq_labs::views::runs(r, None, u32::from(RUNS_PAGE)).map(|(items, _)| items),
            ),
            LabsCall::Run { run } => LabsReply::Run {
                view: parliq_labs::views::run(r, &run).map(|v| v.map(Box::new)),
                run,
            },
            LabsCall::Results { attempt } => LabsReply::Results {
                rows: parliq_labs::views::results(r, &attempt, None, 500).map(|(x, _)| x),
                attempt,
            },
            LabsCall::Start(_) => LabsReply::Started(Err(NEEDS_AGENT.into())),
            LabsCall::Stop { .. } => LabsReply::Stopped(Err(NEEDS_AGENT.into())),
            LabsCall::Export { run, dir } => {
                let files = match parliq_labs::export::StoredRun::load(r, &run) {
                    Ok(Some(stored)) => ExportFormat::ALL
                        .iter()
                        .map(|f| {
                            write_export(&dir, &stored.file_name(*f), stored.render(*f).as_bytes())
                        })
                        .collect(),
                    Ok(None) => Err("this run is gone".into()),
                    Err(e) => Err(e),
                };
                LabsReply::Exported { run, files }
            }
            LabsCall::Ab(_) => LabsReply::Ab(Err(NEEDS_AGENT.into())),
        }
    }
}

impl LabsSource for NoLabs {
    fn perform(&mut self, c: LabsCall) -> LabsReply {
        let e = self.0.clone();
        match c {
            LabsCall::Choices => LabsReply::Choices(Err(e)),
            LabsCall::Runs => LabsReply::Runs(Err(e)),
            LabsCall::Run { run } => LabsReply::Run { run, view: Err(e) },
            LabsCall::Results { attempt } => LabsReply::Results {
                attempt,
                rows: Err(e),
            },
            LabsCall::Start(_) => LabsReply::Started(Err(e)),
            LabsCall::Stop { .. } => LabsReply::Stopped(Err(e)),
            LabsCall::Export { run, .. } => LabsReply::Exported { run, files: Err(e) },
            LabsCall::Ab(_) => LabsReply::Ab(Err(e)),
        }
    }
}

enum Mode {
    Thread(Sender<LabsCall>),
    Inline(Box<dyn LabsSource>),
}

/// Sends calls to a [`LabsSource`] off the UI thread (or inline for headless runs) and
/// queues the replies for the next frame.
pub struct LabsLink {
    mode: Mode,
    replies: Arc<Mutex<VecDeque<LabsReply>>>,
    waker: Arc<Mutex<Option<rune::Waker>>>,
    /// Calls sent and not answered yet (the view's `working…`).
    pub pending: usize,
    pub connected: bool,
}

impl LabsLink {
    pub fn thread(mut source: Box<dyn LabsSource>, connected: bool) -> Self {
        let replies: Arc<Mutex<VecDeque<LabsReply>>> = Arc::default();
        let waker: Arc<Mutex<Option<rune::Waker>>> = Arc::default();
        let (tx, rx) = mpsc::channel::<LabsCall>();
        let (q, w) = (replies.clone(), waker.clone());
        let spawned = std::thread::Builder::new()
            .name("studio-labs".into())
            .spawn(move || {
                for c in rx {
                    let r = source.perform(c);
                    if let Ok(mut q) = q.lock() {
                        q.push_back(r);
                    }
                    if let Some(w) = w.lock().ok().and_then(|g| g.clone()) {
                        w();
                    }
                }
            });
        let mode = match spawned {
            Ok(_) => Mode::Thread(tx),
            Err(e) => Mode::Inline(Box::new(NoLabs(format!("labs thread: {e}")))),
        };
        Self {
            mode,
            replies,
            waker,
            pending: 0,
            connected,
        }
    }

    pub fn inline(source: Box<dyn LabsSource>, connected: bool) -> Self {
        Self {
            mode: Mode::Inline(source),
            replies: Arc::default(),
            waker: Arc::default(),
            pending: 0,
            connected,
        }
    }

    pub fn send(&mut self, c: LabsCall) {
        self.pending += 1;
        match &mut self.mode {
            Mode::Thread(tx) => {
                if tx.send(c).is_err() {
                    self.pending -= 1;
                }
            }
            Mode::Inline(src) => {
                let r = src.perform(c);
                if let Ok(mut q) = self.replies.lock() {
                    q.push_back(r);
                }
            }
        }
    }

    pub fn drain(&mut self) -> Vec<LabsReply> {
        let out: Vec<LabsReply> = self
            .replies
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        self.pending = self.pending.saturating_sub(out.len());
        out
    }

    pub fn set_waker(&mut self, w: rune::Waker) {
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // review 2026-11-28 C8: write_export uses an unpredictable temp file with create_new
    // and never follows a pre-planted `.{name}.part` symlink.
    #[test]
    fn write_export_ignores_planted_part_symlink() {
        let dir = std::env::temp_dir().join(format!(
            "parliq-export-test-{}",
            parliq_core::RequestId::new()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&victim, dir.join(".report.md.part")).unwrap();

        let out = write_export(&dir, "report.md", b"# bench\n").unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"# bench\n");
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"untouched",
            "planted .part symlink must never be followed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
