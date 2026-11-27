//! `ipc`: a dev client for the agent's IPC socket (02b §Studio IPC) — read and change a
//! setting, read status, and watch events. The `Xtask` client kind; the agent checks only
//! that the peer is the same user.

use anyhow::{Context, Result, bail};
use parliq_core::{Profile, RequestId};
use parliq_ipc::{
    ClientHello, ClientKind, IpcEvent, IpcRequest, IpcResponse, PROTOCOL_MAJOR, PROTOCOL_MINOR,
    RequestFrame, ServerFrame, ServerHello, Topic, Welcome,
};
use serde_json::Value;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const USAGE: &str = "\
usage: cargo xtask ipc <command> [--normal] [--socket <path>]
  status                         the agent's live status
  get [<group.key>]              the current settings (or one value), with its revision
  set <group.key> <json|word>    change one setting (e.g. `set audio.warm_window off`)
  watch [<topic>,…]              print events until interrupted (default: every topic)
  login [on|off]                 the agent's open-at-login item (SMAppService), or set it
  permission <mic|ax|listen|tap|post> <probe|request|open>
                                 a permission probe or the agent's own request (the TCC prompt
                                 shows on that Mac's screen)
  quit-when-idle                 ask the agent to quit once no take runs (what `update` does)";

/// The profile's socket (macOS: the per-user temp dir, 08; the agent derives it the same
/// way with `confstr(_CS_DARWIN_USER_TEMP_DIR)`).
pub(crate) fn socket_path(profile: Profile) -> Result<PathBuf> {
    let out = std::process::Command::new("getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .context("getconf DARWIN_USER_TEMP_DIR (the agent socket is macOS-only until M8)")?;
    let dir = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || dir.is_empty() {
        bail!("getconf DARWIN_USER_TEMP_DIR failed (the agent socket is macOS-only until M8)");
    }
    let name = format!("{}.sock", profile.agent_bundle_id());
    let preferred = PathBuf::from(dir).join(&name);
    if preferred.as_os_str().len() < 104 {
        return Ok(preferred);
    }
    let uid = String::from_utf8_lossy(
        &std::process::Command::new("id")
            .arg("-u")
            .output()
            .context("id -u")?
            .stdout,
    )
    .trim()
    .to_owned();
    Ok(PathBuf::from(format!("/tmp/parliq-{uid}")).join(name))
}

pub(crate) struct IpcClient {
    stream: UnixStream,
    pub(crate) welcome: Welcome,
    /// Events that arrived while waiting for a reply, oldest first.
    pending: std::collections::VecDeque<IpcEvent>,
}

impl IpcClient {
    /// Connects and handshakes, retrying until `wait` passes (the agent may be starting).
    pub(crate) fn connect(path: &std::path::Path, wait: Duration) -> Result<Self> {
        let deadline = Instant::now() + wait;
        let mut stream = loop {
            match UnixStream::connect(path) {
                Ok(s) => break s,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(e) => bail!("agent IPC socket {}: {e}", path.display()),
            }
        };
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let hello = ClientHello::Hello {
            major: PROTOCOL_MAJOR,
            minor: PROTOCOL_MINOR,
            client: ClientKind::Xtask,
            nonce: RequestId::new().to_string(),
        };
        parliq_ipc::write_json(&mut stream, &hello)?;
        match parliq_ipc::read_json(&mut stream)? {
            ServerHello::Welcome(welcome) => Ok(Self {
                stream,
                welcome,
                pending: Default::default(),
            }),
            ServerHello::Error { code, message } => bail!("agent refused: {code:?}: {message}"),
        }
    }

    pub(crate) fn call(&mut self, request: IpcRequest) -> Result<IpcResponse> {
        let id = RequestId::new().to_string();
        let frame = RequestFrame {
            request_id: id.clone(),
            request,
        };
        parliq_ipc::write_json(&mut self.stream, &frame)?;
        loop {
            match parliq_ipc::read_json::<ServerFrame, _>(&mut self.stream)? {
                ServerFrame::Reply {
                    request_id,
                    response,
                } if request_id == id => return Ok(response),
                ServerFrame::Reply { request_id, .. } => bail!("unexpected reply {request_id}"),
                ServerFrame::Event { event } => self.pending.push_back(event),
            }
        }
    }

    /// The next event, waiting up to `timeout`.
    pub(crate) fn event(&mut self, timeout: Duration) -> Result<IpcEvent> {
        if let Some(e) = self.pending.pop_front() {
            return Ok(e);
        }
        self.stream.set_read_timeout(Some(timeout))?;
        let frame = parliq_ipc::read_json::<ServerFrame, _>(&mut self.stream);
        self.stream
            .set_read_timeout(Some(Duration::from_secs(10)))?;
        match frame? {
            ServerFrame::Event { event } => Ok(event),
            ServerFrame::Reply { request_id, .. } => bail!("unexpected reply {request_id}"),
        }
    }

    pub(crate) fn subscribe(&mut self, topics: Vec<Topic>) -> Result<()> {
        match self.call(IpcRequest::Subscribe {
            after_status_revision: None,
            topics,
        })? {
            IpcResponse::Subscribed { .. } => Ok(()),
            other => bail!("subscribe: {other:?}"),
        }
    }

    /// (revision, settings as JSON).
    pub(crate) fn settings(&mut self) -> Result<(u64, Value)> {
        match self.call(IpcRequest::GetSettings)? {
            IpcResponse::Settings {
                revision, settings, ..
            } => Ok((revision.get(), serde_json::to_value(&*settings)?)),
            other => bail!("get_settings: {other:?}"),
        }
    }

    /// Sets one dotted key by replacing its whole group (02b `SettingsPatch`); returns the
    /// new revision.
    pub(crate) fn set(&mut self, key: &str, value: Value) -> Result<u64> {
        let (revision, mut settings) = self.settings()?;
        let slot = key
            .split('.')
            .try_fold(&mut settings, |v, k| v.get_mut(k))
            .with_context(|| format!("no setting {key:?}"))?;
        *slot = value;
        let group = key.split('.').next().unwrap_or_default();
        let patch = serde_json::json!({ group: settings[group].clone() });
        let patch = serde_json::from_value(patch).with_context(|| format!("value for {key}"))?;
        let expected = parliq_core::SettingsRevision::new(revision)?;
        match self.call(IpcRequest::UpdateSettings { expected, patch })? {
            IpcResponse::Ack {
                revision: Some(r), ..
            } => Ok(r),
            IpcResponse::Error {
                code,
                message,
                current_revision,
            } => {
                bail!("{code:?}: {message} (current revision {current_revision:?})")
            }
            other => bail!("update_settings: {other:?}"),
        }
    }
}

/// A JSON value, or a bare word as a string (`off`, `labels+commands`).
fn parse_value(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.to_owned()))
}

pub fn ipc(args: &[String]) -> Result<()> {
    let profile = if args.iter().any(|a| a == "--normal") {
        Profile::Normal
    } else {
        Profile::Dev
    };
    let socket = match args.iter().position(|a| a == "--socket") {
        Some(i) => PathBuf::from(args.get(i + 1).context("--socket <path>")?),
        None => socket_path(profile)?,
    };
    let mut skip = false;
    let words: Vec<&str> = args
        .iter()
        .filter(|a| {
            let s = skip;
            skip = a.as_str() == "--socket";
            !s && !a.starts_with("--")
        })
        .map(String::as_str)
        .collect();
    let mut c = IpcClient::connect(&socket, Duration::from_secs(2))?;
    match words.as_slice() {
        ["status"] => {
            let r = c.call(IpcRequest::GetStatus)?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        ["get"] => {
            let (rev, s) = c.settings()?;
            println!("revision {rev}\n{}", serde_json::to_string_pretty(&s)?);
        }
        ["get", key] => {
            let (rev, s) = c.settings()?;
            let v = key
                .split('.')
                .try_fold(&s, |v, k| v.get(k))
                .with_context(|| format!("no setting {key:?}"))?;
            println!("revision {rev}\n{key} = {v}");
        }
        ["set", key, value] => {
            let rev = c.set(key, parse_value(value))?;
            println!("{key} = {value} (revision {rev})");
        }
        ["login"] | ["login", "on" | "off"] => {
            let enable = words.get(1).map(|w| *w == "on");
            let r = c.call(IpcRequest::LoginItem { enable })?;
            println!("{}", serde_json::to_string(&r)?);
        }
        ["permission", cap, action] => {
            use parliq_ipc::{PermissionAction as A, PermissionCapability as C};
            let capability = match *cap {
                "mic" => C::Microphone,
                "ax" => C::Ax,
                "listen" => C::Listen,
                "tap" => C::ActiveTap,
                "post" => C::Post,
                _ => bail!("{USAGE}"),
            };
            let action = match *action {
                "probe" => A::Probe,
                "request" => A::Request,
                "open" => A::OpenSettings,
                _ => bail!("{USAGE}"),
            };
            let r = c.call(IpcRequest::PermissionAction { capability, action })?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        ["quit-when-idle"] => {
            let r = c.call(IpcRequest::QuitWhenIdle)?;
            println!("{}", serde_json::to_string(&r)?);
        }
        ["watch", rest @ ..] => {
            let topics: Vec<Topic> = rest
                .iter()
                .flat_map(|t| t.split(','))
                .map(|t| serde_json::from_value(Value::String(t.to_owned())))
                .collect::<Result<_, _>>()
                .context("topics: status, history, drafts, settings, models, …")?;
            c.subscribe(topics)?;
            eprintln!(
                "watching (instance {}, commit {}); ^C to stop",
                c.welcome.instance_id, c.welcome.commit_revision
            );
            loop {
                match c.event(Duration::from_secs(3600)) {
                    Ok(e) => println!("{}", serde_json::to_string(&e)?),
                    Err(e) => {
                        let timeout = e.downcast_ref::<parliq_ipc::FrameError>().is_some_and(
                            |f| matches!(f, parliq_ipc::FrameError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock),
                        );
                        if !timeout {
                            return Err(e);
                        }
                    }
                }
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}
