//! Where the control socket lives, how it is bound, and who may use it.
//!
//! The socket is `$VAAKORA_SOCKET` (when set and non-empty) or `vaakora.sock`
//! in the per-user runtime directory: `$XDG_RUNTIME_DIR` on Linux, the
//! per-user temporary directory on macOS (`crate::runtime_dir`). It is created
//! owner-only (0600) in a directory only this user can enter, and the server
//! answers only peers running as this user (`SO_PEERCRED` on Linux,
//! `getpeereid` on macOS). Binding never deletes a regular file, a symlink, or
//! a socket another live instance still answers on.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// Names the socket path; a lane, test or dev build sets it to keep off the user's socket.
pub const SOCKET_ENV: &str = "VAAKORA_SOCKET";

/// The longest socket path: `sun_path` holds 108 bytes on Linux and 104 on
/// macOS, including the terminating NUL.
const fn max_path_bytes(macos: bool) -> usize {
    if macos {
        103
    } else {
        107
    }
}

/// [`max_path_bytes`] for the system this is built for.
pub const MAX_PATH_BYTES: usize = max_path_bytes(cfg!(target_os = "macos"));

#[derive(Debug, PartialEq, Eq)]
pub enum SocketPathError {
    /// `$VAAKORA_SOCKET` is not set and there is no runtime directory: on
    /// Linux `$XDG_RUNTIME_DIR` is not set; on macOS the system named no
    /// per-user temporary directory, which does not happen in practice.
    NoRuntimeDir,
    /// The path is longer than [`MAX_PATH_BYTES`].
    TooLong,
}

/// The socket path from `$VAAKORA_SOCKET`'s value and the runtime directory;
/// empty values count as unset.
pub fn socket_path(
    socket_env: Option<OsString>,
    runtime_dir: Option<OsString>,
) -> Result<PathBuf, SocketPathError> {
    socket_path_within(socket_env, runtime_dir, MAX_PATH_BYTES)
}

/// [`socket_path`] with the longest path allowed given.
fn socket_path_within(
    socket_env: Option<OsString>,
    runtime_dir: Option<OsString>,
    max_bytes: usize,
) -> Result<PathBuf, SocketPathError> {
    let set = |value: Option<OsString>| value.filter(|v| !v.is_empty());
    let path = match (set(socket_env), set(runtime_dir)) {
        (Some(socket), _) => PathBuf::from(socket),
        (None, Some(dir)) => {
            PathBuf::from(dir).join(format!("{}.sock", crate::brand::PACKAGE_NAME))
        }
        (None, None) => return Err(SocketPathError::NoRuntimeDir),
    };
    if path.as_os_str().len() > max_bytes {
        return Err(SocketPathError::TooLong);
    }
    Ok(path)
}

/// [`socket_path`] from this process's environment.
pub fn socket_path_from_env() -> Result<PathBuf, SocketPathError> {
    socket_path(
        std::env::var_os(SOCKET_ENV),
        crate::runtime_dir::runtime_dir().map(PathBuf::into_os_string),
    )
}

/// Why [`bind`] did not bind; nothing at the path was changed except a stale socket.
#[derive(Debug)]
pub enum BindError {
    /// Something other than a socket (a file, directory or symlink) is at the path.
    NotASocket,
    /// Another live instance answers on the socket at the path.
    InUse,
    /// The socket's directory is not this user's, or others can enter it.
    OpenDirectory,
    Io(io::Error),
}

impl BindError {
    /// A short name for logs; never a path or other user data.
    pub fn name(&self) -> String {
        match self {
            BindError::NotASocket => "not-a-socket".to_string(),
            BindError::InUse => "in-use".to_string(),
            BindError::OpenDirectory => "open-directory".to_string(),
            BindError::Io(e) => format!("io {:?}", e.kind()),
        }
    }
}

/// Binds the listening socket at `path`.
///
/// An existing path is replaced only when it is a socket that refuses
/// connections (left behind by a crash). Two instances starting at the same
/// moment could both find the old socket stale and the later one would replace
/// the earlier one's socket; the single-instance plugin prevents that in
/// normal use, and a lane or dev build uses its own `$VAAKORA_SOCKET`.
pub fn bind(path: &Path) -> Result<UnixListener, BindError> {
    check_directory(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_socket() => return Err(BindError::NotASocket),
        Ok(_) => match UnixStream::connect(path) {
            Ok(_) => return Err(BindError::InUse),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                fs::remove_file(path).map_err(BindError::Io)?;
            }
            Err(e) => return Err(BindError::Io(e)),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(BindError::Io(e)),
    }
    bind_owner_only(path).map_err(BindError::Io)
}

/// The directory holding the socket must belong to this user and be closed to
/// group and others (0700, as `$XDG_RUNTIME_DIR` and the macOS per-user
/// temporary directory are).
fn check_directory(path: &Path) -> Result<(), BindError> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let meta = fs::metadata(dir).map_err(BindError::Io)?;
    if !meta.is_dir() || meta.uid() != own_uid() || meta.mode() & 0o077 != 0 {
        return Err(BindError::OpenDirectory);
    }
    Ok(())
}

/// `bind(2)` on a socket whose inode mode is already 0600: Linux creates the
/// socket file with that mode (less the umask), so the file is owner-only from
/// the moment it exists, with no window before a later chmod.
#[cfg(target_os = "linux")]
fn bind_owner_only(path: &Path) -> io::Result<UnixListener> {
    // SAFETY: sockaddr_un is plain old data; all zeroes is a valid value.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = *src as libc::c_char;
    }

    // SAFETY: plain syscall; the result is checked before use.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh descriptor that nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: `fd` is a valid open descriptor for the calls below.
    unsafe {
        if libc::fchmod(fd.as_raw_fd(), 0o600) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::bind(
            fd.as_raw_fd(),
            (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        ) != 0
        {
            return Err(io::Error::last_os_error());
        }
        if libc::listen(fd.as_raw_fd(), 128) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(UnixListener::from(fd))
}

/// `bind(2)` where the socket file's mode comes from the umask alone (macOS
/// has no `SOCK_CLOEXEC` and its `fchmod` does not set a socket file's mode).
#[cfg(not(target_os = "linux"))]
fn bind_owner_only(path: &Path) -> io::Result<UnixListener> {
    bind_with_umask(path)
}

/// Binds with the umask set to 0177 for the one `bind(2)` call, so the socket
/// file is 0600 from the moment it exists, then checks that it is and fails
/// closed otherwise.
#[cfg(any(test, not(target_os = "linux")))]
fn bind_with_umask(path: &Path) -> io::Result<UnixListener> {
    bind_under_umask(path, 0o177)
}

/// [`bind_with_umask`] with the umask given; any that leaves the socket file
/// other than 0600 is refused.
#[cfg(any(test, not(target_os = "linux")))]
fn bind_under_umask(path: &Path, mask: libc::mode_t) -> io::Result<UnixListener> {
    // SAFETY: sockaddr_un is plain old data; all zeroes is a valid value.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = *src as libc::c_char;
    }

    // SAFETY: plain syscall; the result is checked before use.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh descriptor that nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: `fd` is a valid open descriptor.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // The umask belongs to the whole process: a file another thread creates
    // while it is changed gets at most mode 0600 as well. The change therefore
    // spans only the one bind(2) call, and the previous value is put back
    // whether the call succeeds or fails.
    // SAFETY: `fd` is a valid open descriptor and `addr` a filled-in address
    // of the size given; umask cannot fail.
    let bound = unsafe {
        let previous = libc::umask(mask);
        let rc = libc::bind(
            fd.as_raw_fd(),
            (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        );
        let error = io::Error::last_os_error();
        libc::umask(previous);
        if rc == 0 {
            Ok(())
        } else {
            Err(error)
        }
    };
    bound?;
    let mode = fs::symlink_metadata(path).map(|meta| meta.mode() & 0o777);
    if !matches!(mode, Ok(0o600)) {
        // The file is the one just bound here; do not leave it open to others.
        let _ = fs::remove_file(path);
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    // SAFETY: `fd` is a valid open descriptor.
    if unsafe { libc::listen(fd.as_raw_fd(), 128) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(UnixListener::from(fd))
}

/// The uid of the process at the other end, as the kernel recorded it at connect time.
#[cfg(target_os = "linux")]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for writes of the sizes given.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(cred.uid)
}

/// The effective uid of the process at the other end, as the kernel recorded it at connect time.
#[cfg(target_os = "macos")]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut uid = libc::uid_t::MAX;
    let mut gid = libc::gid_t::MAX;
    // SAFETY: `uid` and `gid` are valid for writes.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

/// Only processes running as this user may use the socket.
pub fn authorized(peer_uid: u32, own_uid: u32) -> bool {
    peer_uid == own_uid
}

pub(crate) fn own_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn os(s: &str) -> Option<OsString> {
        Some(OsString::from(s))
    }

    /// A temporary directory private to this user (0700), like `$XDG_RUNTIME_DIR`.
    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    #[test]
    fn socket_env_wins() {
        assert_eq!(
            socket_path(os("/a/b.sock"), os("/run/user/1000")),
            Ok(PathBuf::from("/a/b.sock"))
        );
    }

    #[test]
    fn runtime_dir_joins_package_socket() {
        assert_eq!(
            socket_path(None, os("/run/user/1000")),
            Ok(PathBuf::from("/run/user/1000/vaakora.sock"))
        );
    }

    #[test]
    fn empty_values_are_unset() {
        assert_eq!(
            socket_path(os(""), os("")),
            Err(SocketPathError::NoRuntimeDir)
        );
        assert_eq!(socket_path(None, None), Err(SocketPathError::NoRuntimeDir));
        assert_eq!(
            socket_path(os(""), os("/run/user/1000")),
            Ok(PathBuf::from("/run/user/1000/vaakora.sock"))
        );
    }

    #[cfg(target_os = "linux")] // pins Linux's limit; `each_system_has_its_own_limit` covers both
    #[test]
    fn long_path_is_refused() {
        let ok = format!("/{}", "a".repeat(106));
        let long = format!("/{}", "a".repeat(107));
        assert_eq!((ok.len(), long.len()), (107, 108));
        assert_eq!(socket_path(os(&long), None), Err(SocketPathError::TooLong));
        assert_eq!(socket_path(os(&ok), None), Ok(PathBuf::from(&ok)));
        let dir = format!("/{}", "d".repeat(100));
        assert_eq!(socket_path(None, os(&dir)), Err(SocketPathError::TooLong));
    }

    #[test]
    fn each_system_has_its_own_limit() {
        assert_eq!((max_path_bytes(false), max_path_bytes(true)), (107, 103));
        assert_eq!(
            MAX_PATH_BYTES,
            max_path_bytes(cfg!(target_os = "macos")),
            "the public limit is this system's"
        );
        // macOS: `sun_path` is 104 bytes, so 103 fit beside the NUL and 104 do not.
        let fits = format!("/{}", "a".repeat(102));
        let long = format!("/{}", "a".repeat(103));
        assert_eq!((fits.len(), long.len()), (103, 104));
        let macos = max_path_bytes(true);
        assert_eq!(
            socket_path_within(os(&long), None, macos),
            Err(SocketPathError::TooLong)
        );
        assert_eq!(
            socket_path_within(os(&fits), None, macos),
            Ok(PathBuf::from(&fits))
        );
        // The same 104 bytes fit on Linux.
        assert_eq!(
            socket_path_within(os(&long), None, max_path_bytes(false)),
            Ok(PathBuf::from(&long))
        );
        // A per-user temporary directory as macOS names them leaves room for the name.
        let dir = "/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T/";
        assert_eq!(
            socket_path_within(None, os(dir), macos),
            Ok(PathBuf::from(format!("{dir}vaakora.sock")))
        );
    }

    /// Runs `body` as the only test of a child test process. `bind_with_umask`
    /// changes the umask of the whole process for a moment; alone in a process
    /// it cannot change the mode of a file another test is creating, and no
    /// other test can change the umask this one reads.
    fn alone(test: &str, body: impl FnOnce()) {
        const CHILD: &str = "VAAKORA_TEST_ALONE";
        if std::env::var_os(CHILD).is_some() {
            return body();
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains("1 passed"),
            "{test} failed alone:\n{stdout}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
    }

    /// Sets the process umask and returns the one it replaced.
    fn swap_umask(mask: libc::mode_t) -> libc::mode_t {
        // SAFETY: umask has no preconditions and cannot fail.
        unsafe { libc::umask(mask) }
    }

    #[test]
    fn bind_with_umask_creates_an_owner_only_socket() {
        alone(
            "ipc::socket::tests::bind_with_umask_creates_an_owner_only_socket",
            || {
                let dir = private_dir();
                let path = dir.path().join("vaakora.sock");
                // A umask that alone would leave the socket open to the group (0750).
                let before = swap_umask(0o027);
                let listener = bind_with_umask(&path).unwrap();
                assert_eq!(swap_umask(0o027), 0o027, "the umask is put back");
                let meta = fs::symlink_metadata(&path).unwrap();
                assert!(meta.file_type().is_socket());
                assert_eq!(meta.mode() & 0o777, 0o600);

                let mut client = UnixStream::connect(&path).unwrap();
                client.write_all(b"x").unwrap();
                let (mut accepted, _) = listener.accept().unwrap();
                let mut byte = [0u8; 1];
                accepted.read_exact(&mut byte).unwrap();
                assert_eq!(&byte, b"x");

                // A bind that fails puts the umask back too.
                let missing = dir.path().join("no-such-folder/vaakora.sock");
                assert_eq!(
                    bind_with_umask(&missing).unwrap_err().kind(),
                    io::ErrorKind::NotFound
                );
                assert_eq!(swap_umask(before), 0o027, "the umask is put back on error");
            },
        );
    }

    #[test]
    fn bind_refuses_a_socket_the_umask_left_open() {
        alone(
            "ipc::socket::tests::bind_refuses_a_socket_the_umask_left_open",
            || {
                let dir = private_dir();
                let path = dir.path().join("vaakora.sock");
                assert_eq!(
                    bind_under_umask(&path, 0o027).unwrap_err().kind(),
                    io::ErrorKind::PermissionDenied
                );
                assert!(fs::symlink_metadata(&path).is_err(), "no socket is left");
            },
        );
    }

    #[test]
    fn bind_with_umask_sets_close_on_exec() {
        alone(
            "ipc::socket::tests::bind_with_umask_sets_close_on_exec",
            || {
                let dir = private_dir();
                let listener = bind_with_umask(&dir.path().join("vaakora.sock")).unwrap();
                // SAFETY: the listener's descriptor is open.
                let flags = unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFD) };
                assert!(flags >= 0, "{}", io::Error::last_os_error());
                assert_ne!(flags & libc::FD_CLOEXEC, 0, "flags {flags:#x}");
            },
        );
    }

    #[test]
    fn bind_sets_owner_only_mode() {
        let dir = private_dir();
        let path = dir.path().join("vaakora.sock");
        let _listener = bind(&path).unwrap();
        let meta = fs::symlink_metadata(&path).unwrap();
        assert!(meta.file_type().is_socket());
        assert_eq!(meta.mode() & 0o777, 0o600);
    }

    #[test]
    fn bind_replaces_a_stale_socket() {
        let dir = private_dir();
        let path = dir.path().join("vaakora.sock");
        drop(bind(&path).unwrap());
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_socket());
        let listener = bind(&path).unwrap();
        let mut client = UnixStream::connect(&path).unwrap();
        client.write_all(b"x").unwrap();
        let (mut accepted, _) = listener.accept().unwrap();
        let mut byte = [0u8; 1];
        accepted.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"x");
    }

    #[test]
    fn bind_keeps_a_live_socket() {
        let dir = private_dir();
        let path = dir.path().join("vaakora.sock");
        let first = bind(&path).unwrap();
        assert!(matches!(bind(&path), Err(BindError::InUse)));
        let mut client = UnixStream::connect(&path).unwrap();
        client.write_all(b"x").unwrap();
        // The refused bind's probe connection is queued first; ours follows it.
        let (_probe, _) = first.accept().unwrap();
        let (mut accepted, _) = first.accept().unwrap();
        let mut byte = [0u8; 1];
        accepted.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"x");
    }

    #[test]
    fn bind_never_deletes_a_regular_file() {
        let dir = private_dir();
        let path = dir.path().join("vaakora.sock");
        fs::write(&path, "keep").unwrap();
        assert!(matches!(bind(&path), Err(BindError::NotASocket)));
        assert_eq!(fs::read_to_string(&path).unwrap(), "keep");
    }

    #[test]
    fn bind_never_follows_a_symlink() {
        let dir = private_dir();
        let target = dir.path().join("target.txt");
        fs::write(&target, "keep").unwrap();
        let path = dir.path().join("vaakora.sock");
        symlink(&target, &path).unwrap();
        assert!(matches!(bind(&path), Err(BindError::NotASocket)));
        assert!(fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    }

    #[test]
    fn bind_refuses_a_directory_others_can_enter() {
        let dir = private_dir();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().join("vaakora.sock");
        assert!(matches!(bind(&path), Err(BindError::OpenDirectory)));
        assert!(fs::symlink_metadata(&path).is_err());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(bind(&path).is_ok());
    }

    #[test]
    fn peer_uid_is_own_uid() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&a).unwrap(), unsafe { libc::getuid() });
    }

    #[test]
    fn authorized_only_for_same_uid() {
        assert!(authorized(1000, 1000));
        assert!(!authorized(0, 1000));
        assert!(!authorized(1001, 1000));
    }
}
