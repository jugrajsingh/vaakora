//! The directory, private to this user, that holds the app's sockets.
//!
//! Linux has `$XDG_RUNTIME_DIR` (0700, owned by the user, cleared at logout).
//! macOS has no such variable; its nearest equivalent is the per-user temporary
//! directory the system creates with the same ownership and mode, which
//! `confstr(_CS_DARWIN_USER_TEMP_DIR)` names whatever `$TMPDIR` says.

#[cfg(not(target_os = "macos"))]
use std::ffi::OsString;
use std::path::PathBuf;

/// The per-user private directory, or `None` when the system names none.
pub fn runtime_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        darwin_user_temp_dir()
    }
    #[cfg(not(target_os = "macos"))]
    {
        from_xdg(std::env::var_os("XDG_RUNTIME_DIR"))
    }
}

/// `$XDG_RUNTIME_DIR`'s value as a path; an empty value counts as unset.
#[cfg(not(target_os = "macos"))]
fn from_xdg(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The path `confstr` wrote into `buf`: `written` counts the bytes of the
/// value including its terminating NUL, and 0 means there is no value.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn path_from_confstr(mut buf: Vec<u8>, written: usize) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    if written < 2 || written > buf.len() {
        return None;
    }
    buf.truncate(written - 1);
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

/// The per-user temporary directory (`/var/folders/../../T/`), read from the
/// system and not from the environment.
#[cfg(target_os = "macos")]
fn darwin_user_temp_dir() -> Option<PathBuf> {
    // SAFETY: a null buffer of length 0 only asks for the size needed.
    let size = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
    let written = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
        )
    };
    path_from_confstr(buf, written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn runtime_dir_reads_xdg_on_linux() {
        assert_eq!(
            from_xdg(Some(OsString::from("/run/user/1000"))),
            Some(PathBuf::from("/run/user/1000"))
        );
        assert_eq!(from_xdg(Some(OsString::new())), None);
        assert_eq!(from_xdg(None), None);
        assert_eq!(runtime_dir(), from_xdg(std::env::var_os("XDG_RUNTIME_DIR")));
    }

    #[cfg(unix)]
    #[test]
    fn confstr_value_loses_its_nul_and_no_value_is_none() {
        let value = b"/var/folders/zz/T/\0".to_vec();
        let written = value.len();
        assert_eq!(
            path_from_confstr(value.clone(), written),
            Some(PathBuf::from("/var/folders/zz/T/"))
        );
        // A buffer larger than the value keeps only the value.
        let mut padded = value.clone();
        padded.extend_from_slice(&[0; 8]);
        assert_eq!(
            path_from_confstr(padded, written),
            Some(PathBuf::from("/var/folders/zz/T/"))
        );
        assert_eq!(path_from_confstr(value.clone(), 0), None);
        // Only the NUL: an empty value is no directory.
        assert_eq!(path_from_confstr(vec![0], 1), None);
        // The value grew between the two calls and no longer fits.
        assert_eq!(path_from_confstr(value, written + 1), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_dir_is_private_and_absolute() {
        use std::os::unix::fs::MetadataExt;
        let dir = darwin_user_temp_dir().expect("the system names a per-user temporary directory");
        assert!(dir.is_absolute(), "{}", dir.display());
        let meta = std::fs::metadata(&dir).expect("the directory exists");
        assert!(meta.is_dir(), "{}", dir.display());
        assert_eq!(meta.mode() & 0o077, 0, "mode {:o}", meta.mode());
        // SAFETY: getuid has no preconditions and cannot fail.
        assert_eq!(meta.uid(), unsafe { libc::getuid() });
        assert_eq!(runtime_dir(), Some(dir));
    }
}
