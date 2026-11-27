//! The macOS `IpcTransport` (02b §Studio IPC, 08 §Private roots): a profile-scoped,
//! owner-only Unix stream socket whose peers are checked with `getpeereid`.
//!
//! The endpoint lives in the per-user temp directory (`confstr(_CS_DARWIN_USER_TEMP_DIR)`,
//! mode 0700 and owned by the user) as `<agent bundle ID>.sock`, so the normal and dev
//! agents never share one. Peer authority is the current UID only (02b: `ClientKind` asserts
//! nothing beyond it), so unsigned dev clients such as `cargo xtask ipc` can connect.

use parliq_core::Profile;
use parliq_platform::{IpcConn, IpcTransport, PeerCredentials};
use std::ffi::{CStr, c_char, c_int};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

unsafe extern "C" {
    fn getpeereid(fd: c_int, euid: *mut u32, egid: *mut u32) -> c_int;
    fn getuid() -> u32;
    fn confstr(name: c_int, buf: *mut c_char, len: usize) -> usize;
    fn getsockopt(fd: c_int, level: c_int, name: c_int, val: *mut i32, len: *mut u32) -> c_int;
}

/// `<unistd.h>`: `_CS_DARWIN_USER_TEMP_DIR`.
const CS_DARWIN_USER_TEMP_DIR: c_int = 65537;
/// `<sys/un.h>`: `sizeof(sockaddr_un.sun_path)`, including the NUL.
const SUN_PATH_CAPACITY: usize = 104;
/// `<sys/un.h>`: `SOL_LOCAL`, `LOCAL_PEERPID`.
const SOL_LOCAL: c_int = 0;
const LOCAL_PEERPID: c_int = 0x002;

fn current_uid() -> u32 {
    // SAFETY: `getuid` has no preconditions and cannot fail.
    unsafe { getuid() }
}

/// The per-user temp directory (`/var/folders/…/T/`).
fn user_temp_dir() -> io::Result<PathBuf> {
    let mut buf = vec![0 as c_char; 1024];
    // SAFETY: `buf` is writable for its length; `confstr` NUL-terminates within it.
    let n = unsafe { confstr(CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr(), buf.len()) };
    if n == 0 || n > buf.len() {
        return Err(io::Error::other("confstr(_CS_DARWIN_USER_TEMP_DIR) failed"));
    }
    // SAFETY: NUL-terminated by `confstr` (n ≤ len includes the NUL).
    let s = unsafe { CStr::from_ptr(buf.as_ptr()) };
    Ok(PathBuf::from(s.to_string_lossy().into_owned()))
}

/// The profile's socket path. Falls back to a short `/tmp/parliq-<uid>/` directory when
/// the temp path would overflow `sun_path`.
pub fn socket_path(profile: Profile) -> io::Result<PathBuf> {
    let name = format!("{}.sock", profile.agent_bundle_id());
    let preferred = user_temp_dir()?.join(&name);
    if fits(&preferred) {
        return Ok(preferred);
    }
    let dir = PathBuf::from(format!("/tmp/parliq-{}", current_uid()));
    let mut builder = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    check_parent(&dir, current_uid())?;
    let path = dir.join(name);
    if !fits(&path) {
        return Err(io::Error::other("socket path exceeds sun_path"));
    }
    Ok(path)
}

fn fits(p: &Path) -> bool {
    p.as_os_str().len() < SUN_PATH_CAPACITY
}

/// 08: the endpoint's parent is a real directory owned by this UID with no group or
/// world access.
fn check_parent(dir: &Path, uid: u32) -> io::Result<()> {
    let md = std::fs::symlink_metadata(dir)?;
    if md.file_type().is_symlink() || !md.is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a real directory",
            dir.display()
        )));
    }
    if md.uid() != uid {
        return Err(io::Error::other(format!(
            "{} is owned by uid {}",
            dir.display(),
            md.uid()
        )));
    }
    if md.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "{} allows group or world access",
            dir.display()
        )));
    }
    Ok(())
}

/// The listening endpoint. Dropping it removes the socket file.
pub struct UnixSocketTransport {
    listener: UnixListener,
    path: PathBuf,
    uid: u32,
}

impl UnixSocketTransport {
    /// Binds `path` (mode 0600). **The caller holds the agent instance lock**: only then is
    /// unlinking a stale socket at `path` safe. Anything else at `path` (a file, a symlink,
    /// another user's socket) is refused.
    pub fn bind(path: &Path) -> io::Result<Self> {
        let uid = current_uid();
        if !fits(path) {
            return Err(io::Error::other("socket path exceeds sun_path"));
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("socket path has no parent"))?;
        check_parent(parent, uid)?;
        match std::fs::symlink_metadata(path) {
            Ok(md) if md.file_type().is_socket() && md.uid() == uid => {
                std::fs::remove_file(path)?;
            }
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "{} exists and is not this user's socket",
                    path.display()
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            listener,
            path: path.to_owned(),
            uid,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for UnixSocketTransport {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The peer's effective UID and PID.
fn peer(stream: &UnixStream) -> io::Result<PeerCredentials> {
    let fd = stream.as_raw_fd();
    let (mut uid, mut gid) = (u32::MAX, u32::MAX);
    // SAFETY: `fd` is a connected Unix socket; the out-pointers are valid.
    if unsafe { getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut pid: i32 = 0;
    let mut len = std::mem::size_of::<i32>() as u32;
    // SAFETY: as above; `pid` is an `int`-sized buffer of `len` bytes.
    let ok = unsafe { getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, &mut pid, &mut len) } == 0;
    Ok(PeerCredentials {
        uid,
        pid: ok.then_some(pid),
    })
}

impl IpcTransport for UnixSocketTransport {
    type Conn = UnixConn;

    fn accept(&mut self) -> io::Result<(UnixConn, PeerCredentials)> {
        loop {
            let (stream, _) = self.listener.accept()?;
            match peer(&stream) {
                Ok(p) if p.uid == self.uid => return Ok((UnixConn(stream), p)),
                Ok(p) => {
                    tracing::warn!(uid = p.uid, pid = ?p.pid, "ipc: refused a peer with another uid");
                }
                Err(error) => tracing::warn!(%error, "ipc: peer credentials unavailable"),
            }
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// One authenticated connection.
pub struct UnixConn(UnixStream);

impl Read for UnixConn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for UnixConn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl IpcConn for UnixConn {
    fn try_clone_conn(&self) -> io::Result<Self> {
        self.0.try_clone().map(UnixConn)
    }
    fn shutdown(&self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }
    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_write_timeout(timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private_dir(tag: &str, mode: u32) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pq-ipc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode)).unwrap();
        d
    }

    // Protects 08 §Private roots for the IPC endpoint: the socket is 0600 in an owner-only
    // directory, a same-UID peer is accepted with its UID and PID, a stale socket is
    // replaced, and a group-readable parent or a non-socket at the path is refused.
    #[test]
    fn endpoint_rules() {
        let dir = private_dir("ok", 0o700);
        let path = dir.join("a.sock");
        let mut t = UnixSocketTransport::bind(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let client = std::thread::spawn({
            let p = path.clone();
            move || UnixStream::connect(p).unwrap()
        });
        let (_conn, who) = t.accept().unwrap();
        assert_eq!(who.uid, current_uid());
        assert_eq!(who.pid, Some(std::process::id() as i32));
        drop(client.join());
        // A crash leaves the socket file behind; the next bind (under the lock) replaces it.
        std::mem::forget(t);
        let t = UnixSocketTransport::bind(&path).unwrap();
        drop(t);
        assert!(!path.exists(), "drop removes the socket");

        std::fs::write(&path, b"not a socket").unwrap();
        assert!(UnixSocketTransport::bind(&path).is_err());
        let open = private_dir("open", 0o750);
        assert!(UnixSocketTransport::bind(&open.join("a.sock")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&open);
    }

    // Protects 08: the profile socket path fits `sun_path` and is profile-scoped.
    #[test]
    fn profile_paths_fit() {
        let dev = socket_path(Profile::Dev).unwrap();
        let normal = socket_path(Profile::Normal).unwrap();
        assert_ne!(dev, normal);
        assert!(fits(&dev) && fits(&normal));
    }
}
