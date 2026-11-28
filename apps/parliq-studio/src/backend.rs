//! Where Studio's History data comes from, off the UI thread.
//!
//! [`HistorySource`] is the seam. [`IpcHistory`] asks the agent (02b `ListHistory`,
//! `GetTake`, `AcquireAudio`/`ReadAudio` under a playback lease), so a delete or expiry
//! racing a read is decided by the agent. [`LocalStore`] reads the agent's database
//! through a read-only connection and sealed audio through the spool reader; it is the
//! fallback while no agent answers (13 §1: Studio may read the store; never write), and
//! what headless snapshots on desk-1 use (ADR "Studio over IPC").

use parliq_audio::spool::SpoolReader;
use parliq_core::{SampleIndex, TakeId};
use parliq_store::{
    AudioInfo, AudioRowState, HistoryCursor, HistoryFilter, HistoryRow, StoreReader, TakeDetail,
};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

/// History page size (02b query page limit).
pub const PAGE: u32 = 50;

/// One take's audio, decoded: canonical 16 kHz mono PCM.
pub struct TakeAudio {
    pub take: TakeId,
    pub pcm: Vec<i16>,
}

/// Read access to History. Implementations run on Studio's backend thread.
pub trait HistorySource: Send {
    fn list(
        &mut self,
        filter: &HistoryFilter,
        after: Option<HistoryCursor>,
    ) -> Result<Vec<HistoryRow>, String>;
    fn detail(&mut self, take: TakeId) -> Result<Option<TakeDetail>, String>;
    fn audio(&mut self, take: TakeId, info: &AudioInfo) -> Result<TakeAudio, String>;
}

/// The agent's store directory, read directly (same user, read-only).
pub struct LocalStore {
    reader: StoreReader,
    spool: PathBuf,
}

impl LocalStore {
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        let reader = StoreReader::open_read_only(data_dir).map_err(|e| e.to_string())?;
        Ok(Self {
            reader,
            spool: data_dir.join("takes"),
        })
    }
}

impl HistorySource for LocalStore {
    fn list(
        &mut self,
        filter: &HistoryFilter,
        after: Option<HistoryCursor>,
    ) -> Result<Vec<HistoryRow>, String> {
        self.reader
            .history(filter, after, PAGE)
            .map_err(|e| e.to_string())
    }

    fn detail(&mut self, take: TakeId) -> Result<Option<TakeDetail>, String> {
        self.reader.take_detail(take).map_err(|e| e.to_string())
    }

    fn audio(&mut self, take: TakeId, info: &AudioInfo) -> Result<TakeAudio, String> {
        match info.state {
            AudioRowState::Sealed => {}
            AudioRowState::Gone => return Err("audio expired (retention)".into()),
            AudioRowState::Open => return Err("audio is still being written".into()),
            AudioRowState::Partial => return Err("audio is partial; nothing sealed to play".into()),
        }
        // The digest the store recorded must match the sealed spool (03 · SpoolReader).
        let mut r = SpoolReader::open(&self.spool.join(take.to_string()), info.sha256)
            .map_err(|e| format!("audio unavailable: {e}"))?;
        let pcm = r
            .range(SampleIndex(0)..r.end())
            .map_err(|e| format!("audio unreadable: {e}"))?;
        Ok(TakeAudio { take, pcm })
    }
}

/// History over the agent's socket (02b §Studio IPC).
pub struct IpcHistory(pub std::sync::Arc<crate::ipc_client::Client>);

impl IpcHistory {
    fn call(&self, req: parliq_ipc::IpcRequest) -> Result<parliq_ipc::IpcResponse, String> {
        self.0.call(req, crate::ipc_client::CALL_TIMEOUT)
    }
}

impl HistorySource for IpcHistory {
    fn list(
        &mut self,
        filter: &HistoryFilter,
        after: Option<HistoryCursor>,
    ) -> Result<Vec<HistoryRow>, String> {
        use parliq_ipc::{IpcRequest, IpcResponse, Page};
        let page = Page {
            cursor: after.as_ref().map(parliq_ipc::encode_history_cursor),
            limit: PAGE as u16,
        };
        match self.call(IpcRequest::ListHistory {
            query: filter.clone(),
            page,
        })? {
            IpcResponse::History(p) => Ok(p.items),
            other => {
                Err(crate::ipc_client::refused(&other).unwrap_or_else(|| "unexpected reply".into()))
            }
        }
    }

    fn detail(&mut self, take: TakeId) -> Result<Option<TakeDetail>, String> {
        use parliq_ipc::{ErrorCode, IpcRequest, IpcResponse, Page};
        match self.call(IpcRequest::GetTake {
            take,
            page: Page::default(),
        })? {
            IpcResponse::Take { view } => Ok(Some(*view)),
            IpcResponse::Error {
                code: ErrorCode::Gone | ErrorCode::Missing,
                ..
            } => Ok(None),
            other => {
                Err(crate::ipc_client::refused(&other).unwrap_or_else(|| "unexpected reply".into()))
            }
        }
    }

    /// Reads the whole take under one playback lease, in 02b's bounded chunks, then
    /// releases it. A delete during the read revokes the lease and the read fails.
    fn audio(&mut self, take: TakeId, _: &AudioInfo) -> Result<TakeAudio, String> {
        use parliq_ipc::{ErrorCode, IpcRequest, IpcResponse};
        let (lease, end) = match self.call(IpcRequest::AcquireAudio { take })? {
            IpcResponse::AudioLease { lease, end, .. } => (lease, end),
            IpcResponse::Error {
                code: ErrorCode::AudioExpired,
                ..
            } => return Err("audio expired (retention)".into()),
            IpcResponse::Error {
                code: ErrorCode::Gone,
                ..
            } => return Err("this take is gone".into()),
            other => {
                return Err(crate::ipc_client::refused(&other).map_or_else(
                    || "unexpected reply".into(),
                    |m| format!("audio unavailable: {m}"),
                ));
            }
        };
        let mut pcm = Vec::with_capacity(end.0 as usize);
        let read = loop {
            let req = IpcRequest::ReadAudio {
                lease,
                start: SampleIndex(pcm.len() as u64),
                frames: parliq_ipc::MAX_AUDIO_FRAMES,
            };
            match self.call(req) {
                Ok(IpcResponse::AudioChunk {
                    frames,
                    pcm_s16le_base64,
                    end,
                    ..
                }) => match parliq_ipc::worker::decode_pcm(&pcm_s16le_base64, frames) {
                    Ok(chunk) => {
                        pcm.extend(chunk);
                        if end || frames == 0 {
                            break Ok(());
                        }
                    }
                    Err(e) => break Err(e.to_string()),
                },
                Ok(other) => {
                    break Err(crate::ipc_client::refused(&other)
                        .unwrap_or_else(|| "unexpected reply".into()));
                }
                Err(e) => break Err(e),
            }
        };
        let _ = self.call(IpcRequest::ReleaseLease { lease });
        read.map(|()| TakeAudio { take, pcm })
            .map_err(|e| format!("audio unreadable: {e}"))
    }
}

/// A source that has nothing: Studio launched without a store (no `--data-dir`, or the
/// database couldn't be opened). The view shows `why`.
pub struct Unavailable(pub String);

impl HistorySource for Unavailable {
    fn list(
        &mut self,
        _: &HistoryFilter,
        _: Option<HistoryCursor>,
    ) -> Result<Vec<HistoryRow>, String> {
        Err(self.0.clone())
    }
    fn detail(&mut self, _: TakeId) -> Result<Option<TakeDetail>, String> {
        Err(self.0.clone())
    }
    fn audio(&mut self, _: TakeId, _: &AudioInfo) -> Result<TakeAudio, String> {
        Err(self.0.clone())
    }
}

pub enum Request {
    List {
        seq: u64,
        filter: HistoryFilter,
        after: Option<HistoryCursor>,
    },
    Detail {
        take: TakeId,
    },
    Audio {
        take: TakeId,
        info: AudioInfo,
    },
    /// Waveform preview for the open take before Play is pressed (screen review 2026-11-28 #15).
    Waveform {
        take: TakeId,
        info: AudioInfo,
    },
}

/// Audio ready to show and play: the waveform, and the WAV export view (none when the
/// export directory is unavailable; the waveform still shows).
pub struct ReadyAudio {
    pub wave: String,
    pub duration_ms: u64,
    pub wav: Option<PathBuf>,
}

pub enum Reply {
    List {
        seq: u64,
        append: bool,
        rows: Result<Vec<HistoryRow>, String>,
    },
    Detail {
        take: TakeId,
        detail: Result<Option<Box<TakeDetail>>, String>,
    },
    Audio {
        take: TakeId,
        audio: Result<ReadyAudio, String>,
    },
    Waveform {
        take: TakeId,
        wave: Result<(String, u64), String>,
    },
}

/// Decodes the waveform and writes the WAV, off the UI thread.
fn prepare(a: TakeAudio, export: Option<&Path>) -> ReadyAudio {
    let wav = export.and_then(|dir| {
        crate::audio::export(dir, &a.take.to_string(), &a.pcm)
            .map_err(|e| tracing::warn!(error = %e, "audio export failed"))
            .ok()
    });
    ReadyAudio {
        wave: crate::present::waveform(&crate::present::peaks(&a.pcm)),
        duration_ms: a.pcm.len() as u64 / 16,
        wav,
    }
}

fn serve(src: &mut dyn HistorySource, export: Option<&Path>, req: Request) -> Reply {
    match req {
        Request::List { seq, filter, after } => Reply::List {
            seq,
            append: after.is_some(),
            rows: src.list(&filter, after),
        },
        Request::Detail { take } => Reply::Detail {
            take,
            detail: src.detail(take).map(|d| d.map(Box::new)),
        },
        Request::Audio { take, info } => Reply::Audio {
            take,
            audio: src.audio(take, &info).map(|a| prepare(a, export)),
        },
        Request::Waveform { take, info } => Reply::Waveform {
            take,
            wave: src.audio(take, &info).map(|a| {
                (
                    crate::present::waveform(&crate::present::peaks(&a.pcm)),
                    a.pcm.len() as u64 / 16,
                )
            }),
        },
    }
}

type Inbox = Arc<Mutex<VecDeque<Reply>>>;
type WakerSlot = Arc<Mutex<Option<rune::Waker>>>;

/// Requests in, replies out. `Thread` serves them on a backend thread and wakes the UI;
/// `Inline` serves them at once, for headless snapshots (`--snap`, `--script`), whose
/// virtual clock doesn't wait for a thread.
pub enum Backend {
    Thread {
        tx: Sender<Request>,
        inbox: Inbox,
        waker: WakerSlot,
    },
    Inline {
        src: Box<dyn HistorySource>,
        export: Option<PathBuf>,
        inbox: VecDeque<Reply>,
    },
}

impl Backend {
    pub fn inline(src: Box<dyn HistorySource>, export: Option<PathBuf>) -> Self {
        Backend::Inline {
            src,
            export,
            inbox: VecDeque::new(),
        }
    }

    pub fn thread(mut src: Box<dyn HistorySource>, export: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel::<Request>();
        let inbox: Inbox = Arc::default();
        let waker: WakerSlot = Arc::default();
        let (i, w) = (inbox.clone(), waker.clone());
        let spawned = std::thread::Builder::new()
            .name("studio-history".into())
            .spawn(move || {
                // Ends when the UI drops its sender (the process is quitting).
                while let Ok(req) = rx.recv() {
                    let reply = serve(src.as_mut(), export.as_deref(), req);
                    if let Ok(mut q) = i.lock() {
                        q.push_back(reply);
                    }
                    if let Some(wake) = w.lock().ok().and_then(|g| g.clone()) {
                        wake();
                    }
                }
            });
        if let Err(e) = spawned {
            let why = Unavailable(format!("no backend thread: {e}"));
            return Backend::inline(Box::new(why), None);
        }
        Backend::Thread { tx, inbox, waker }
    }

    pub fn set_waker(&self, wake: rune::Waker) {
        if let Backend::Thread { waker, .. } = self
            && let Ok(mut slot) = waker.lock()
        {
            *slot = Some(wake);
        }
    }

    pub fn send(&mut self, req: Request) {
        match self {
            Backend::Thread { tx, .. } => {
                if tx.send(req).is_err() {
                    tracing::error!("History backend thread has stopped");
                }
            }
            Backend::Inline { src, export, inbox } => {
                inbox.push_back(serve(src.as_mut(), export.as_deref(), req))
            }
        }
    }

    /// Replies that arrived since the last call, oldest first.
    pub fn drain(&mut self) -> Vec<Reply> {
        match self {
            Backend::Thread { inbox, .. } => inbox
                .lock()
                .map(|mut q| q.drain(..).collect())
                .unwrap_or_default(),
            Backend::Inline { inbox, .. } => inbox.drain(..).collect(),
        }
    }
}
