use log::warn;
use std::io;
use std::process::{Child, Command};
#[cfg(unix)]
use std::process::{ChildStdin, Stdio};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};
const STOP_GRACE: Duration = Duration::from_secs(2);
struct SpawnJob {
    cmd: Command,
    reply: mpsc::Sender<io::Result<Child>>,
}

static SPAWNER: OnceLock<Mutex<mpsc::Sender<SpawnJob>>> = OnceLock::new();

/// Spawns from a persistent thread; Linux parent-death signals track the spawning thread.
pub fn spawn_from_supervisor(cmd: Command) -> io::Result<Child> {
    let sender = SPAWNER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SpawnJob>();
        let started = std::thread::Builder::new()
            .name("handy-process-spawner".into())
            .spawn(move || {
                for mut job in rx {
                    let _ = job.reply.send(job.cmd.spawn());
                }
            });
        if let Err(e) = started {
            warn!("process-supervisor: cannot start the spawner thread: {e}");
        }
        Mutex::new(tx)
    });
    let (reply_tx, reply_rx) = mpsc::channel();
    sender
        .lock()
        .map_err(|_| io::Error::other("spawner lock poisoned"))?
        .send(SpawnJob {
            cmd,
            reply: reply_tx,
        })
        .map_err(|_| io::Error::other("spawner thread is gone"))?;
    reply_rx
        .recv()
        .map_err(|_| io::Error::other("spawner thread is gone"))?
}

/// SIGKILL the child if Handy dies without running its exit hook.
#[cfg(target_os = "linux")]
pub fn set_parent_death_signal(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: before exec, this calls only prctl/getppid and constructs non-allocating OS errors.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

/// SIGTERM, up to 2 s grace, then SIGKILL; always reaps.
pub fn stop_child(child: &mut Child) {
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }
    #[cfg(unix)]
    {
        // SAFETY: this unreaped child owns its PID, preventing PID reuse before kill(2).
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + STOP_GRACE;
        for _ in 0..(STOP_GRACE.as_millis() / 50) {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                _ => break,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Runs under `/bin/sh -c` with the target PID as `$1` and the expected
/// process name as `$2`. `cat` returns when every write end of stdin is
/// closed, which the kernel does when the app dies. `ps -o comm=` prints the
/// executable's name on Linux and the path the process was started with on
/// macOS, so the target is killed only when that output ends with the
/// expected name; this keeps a recycled PID from being killed.
#[cfg(unix)]
const ORPHAN_WATCHER_SCRIPT: &str = r#"cat >/dev/null
case "$(ps -o comm= -p "$1")" in
*"$2") kill -KILL "$1" ;;
esac"#;

/// Where the watcher script finds `cat` and `ps` on Linux and macOS.
#[cfg(unix)]
const ORPHAN_WATCHER_PATH: &str = "/usr/bin:/bin";

/// A helper process that SIGKILLs `target_pid` when the app dies without
/// stopping it, for systems with no parent-death signal. Dropping the watcher
/// kills and reaps the helper and leaves the target alone.
#[cfg(unix)]
pub struct OrphanWatcher {
    child: Child,
    /// The only write end of the helper's stdin; close-on-exec, so no other
    /// child of the app holds it open.
    stdin: Option<ChildStdin>,
}

#[cfg(unix)]
impl OrphanWatcher {
    pub fn spawn(target_pid: u32, expected_name: &str) -> io::Result<OrphanWatcher> {
        Self::spawn_with_path(target_pid, expected_name, ORPHAN_WATCHER_PATH)
    }

    fn spawn_with_path(target_pid: u32, expected_name: &str, path: &str) -> io::Result<Self> {
        if expected_name.is_empty() {
            // An empty suffix matches every process name.
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "orphan watcher needs a process name",
            ));
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(ORPHAN_WATCHER_SCRIPT)
            .arg("sh")
            .arg(target_pid.to_string())
            .arg(expected_name)
            .env_clear()
            .env("PATH", path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // The supervisor thread creates the pipe, so where pipes are not born
        // close-on-exec no other supervised spawn can inherit its write end.
        let mut child = spawn_from_supervisor(cmd)?;
        let stdin = child.stdin.take();
        Ok(Self { child, stdin })
    }
}

#[cfg(unix)]
impl Drop for OrphanWatcher {
    fn drop(&mut self) {
        // Kill the helper while its stdin is still open: closing the pipe
        // first would make it kill the target.
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.stdin = None;
    }
}

/// True when no process has this PID: `kill(pid, 0)` fails with `ESRCH`.
/// On Linux a child that exited but was not reaped still has its PID, so
/// this is false for it.
#[cfg(all(test, unix))]
pub(crate) fn process_gone(pid: u32) -> bool {
    // SAFETY: signal 0 sends nothing; kill(2) only checks that the PID exists.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn process_gone_is_true_for_a_reaped_child() {
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(process_gone(pid));
    }

    #[test]
    fn process_gone_is_false_for_a_live_process() {
        assert!(!process_gone(std::process::id()));
    }

    /// Runs the watcher against the system `ps`, or against a stand-in that
    /// reads `/proc/<pid>/comm` when the machine has no `ps` (the dev image).
    struct WatcherPath {
        path: String,
        _stub: Option<tempfile::TempDir>,
    }

    impl WatcherPath {
        fn new() -> Self {
            let has_ps = ORPHAN_WATCHER_PATH
                .split(':')
                .any(|dir| std::path::Path::new(dir).join("ps").exists());
            if has_ps {
                return Self {
                    path: ORPHAN_WATCHER_PATH.into(),
                    _stub: None,
                };
            }
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let ps = dir.path().join("ps");
            std::fs::write(
                &ps,
                "#!/bin/sh\n[ \"$1 $2 $3\" = \"-o comm= -p\" ] || exit 2\ncat \"/proc/$4/comm\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&ps, std::fs::Permissions::from_mode(0o755)).unwrap();
            Self {
                path: format!("{}:{ORPHAN_WATCHER_PATH}", dir.path().display()),
                _stub: Some(dir),
            }
        }

        fn watch(&self, target: &Child, expected_name: &str) -> OrphanWatcher {
            OrphanWatcher::spawn_with_path(target.id(), expected_name, &self.path).unwrap()
        }
    }

    /// Kills and reaps a test process when the test ends or panics.
    struct Reaped(Child);

    impl Drop for Reaped {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn sleeper() -> Reaped {
        Reaped(Command::new("sleep").arg("60").spawn().unwrap())
    }

    /// Polls every 10 ms until the child has exited or `limit` passes.
    fn wait_for_exit(child: &mut Child, limit: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Guards the SIGTERM step of `stop_child`.
    #[test]
    fn stop_child_sends_sigterm_before_sigkill() {
        use std::io::BufRead;
        let mut child = Reaped(
            Command::new("/bin/sh")
                .arg("-c")
                .arg("trap 'exit 7' TERM; echo ready; while :; do sleep 0.05; done")
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut ready = String::new();
        io::BufReader::new(child.0.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        stop_child(&mut child.0);
        assert_eq!(child.0.wait().unwrap().code(), Some(7));
    }

    /// Guards the watcher's kill, and the pipe's write end staying out of
    /// children spawned after the watcher.
    #[test]
    fn watcher_kills_target_when_pipe_closes() {
        use std::os::unix::process::ExitStatusExt;
        let path = WatcherPath::new();
        let mut target = sleeper();
        let mut watcher = path.watch(&target.0, "sleep");
        let _bystander = sleeper();
        watcher.stdin = None;
        let status = wait_for_exit(&mut target.0, Duration::from_secs(5));
        assert_eq!(
            status.and_then(|status| status.signal()),
            Some(libc::SIGKILL)
        );
        assert!(process_gone(target.0.id()));
    }

    /// Guards the name check matching the end of a path: macOS `ps` prints
    /// the path a process was started with, Linux `ps` its bare name.
    #[test]
    fn watcher_matches_a_target_started_by_absolute_path() {
        let path = WatcherPath::new();
        let sleep = ["/bin/sleep", "/usr/bin/sleep"]
            .into_iter()
            .find(|candidate| std::path::Path::new(candidate).exists())
            .unwrap();
        let mut target = Reaped(Command::new(sleep).arg("60").spawn().unwrap());
        let mut watcher = path.watch(&target.0, "sleep");
        watcher.stdin = None;
        assert!(wait_for_exit(&mut target.0, Duration::from_secs(5)).is_some());
        assert!(process_gone(target.0.id()));
    }

    /// Guards the name check in the watcher script.
    #[test]
    fn watcher_leaves_a_renamed_pid_alone() {
        let path = WatcherPath::new();
        let mut target = sleeper();
        let mut watcher = path.watch(&target.0, "not-sleep");
        watcher.stdin = None;
        let exited = wait_for_exit(&mut watcher.child, Duration::from_secs(5));
        assert!(exited.is_some_and(|status| status.success()));
        assert!(target.0.try_wait().unwrap().is_none());
        assert!(!process_gone(target.0.id()));
    }

    /// Guards `Drop` killing the helper before it closes the pipe.
    #[test]
    fn dropping_the_watcher_leaves_the_target_running() {
        let path = WatcherPath::new();
        let mut target = sleeper();
        drop(path.watch(&target.0, "sleep"));
        // A helper that outlived the drop would kill the target within this window.
        assert!(wait_for_exit(&mut target.0, Duration::from_millis(300)).is_none());
    }

    #[test]
    fn watcher_refuses_an_empty_name() {
        let target = sleeper();
        let error = OrphanWatcher::spawn(target.0.id(), "").err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    const WATCHER_PARENT_PATH: &str = "VAAKORA_TEST_WATCHER_PARENT_PATH";

    /// Not a test: the process `watcher_survives_the_parent_being_killed`
    /// kills. It starts a target that shares its stdout and a watcher for the
    /// target, prints the target's PID, then waits to be killed.
    #[test]
    #[ignore = "helper process for watcher_survives_the_parent_being_killed"]
    #[expect(
        clippy::zombie_processes,
        reason = "this process is killed, never returns, and must leave its target running"
    )]
    fn watcher_parent_process() {
        use std::io::Write;
        let Some(path) = std::env::var_os(WATCHER_PARENT_PATH) else {
            return;
        };
        let target = Command::new("sleep").arg("60").spawn().unwrap();
        let _watcher =
            OrphanWatcher::spawn_with_path(target.id(), "sleep", path.to_str().unwrap()).unwrap();
        println!("target-pid={}", target.id());
        io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }

    /// Guards the watcher outliving a parent that never ran its exit code.
    #[test]
    fn watcher_survives_the_parent_being_killed() {
        use std::io::{BufRead, Read};
        let path = WatcherPath::new();
        let mut parent = Reaped(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "process_supervisor::tests::watcher_parent_process",
                    "--ignored",
                    "--nocapture",
                ])
                .env(WATCHER_PARENT_PATH, &path.path)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut output = io::BufReader::new(parent.0.stdout.take().unwrap());
        let target_pid: libc::pid_t = loop {
            let mut line = String::new();
            assert_ne!(output.read_line(&mut line).unwrap(), 0, "no target PID");
            if let Some(pid) = line.trim().strip_prefix("target-pid=") {
                break pid.parse().unwrap();
            }
        };
        parent.0.kill().unwrap();
        parent.0.wait().unwrap();
        // The target is no child of this test, so its PID cannot be waited on.
        // It holds the last write end of the parent's stdout: end of file
        // means it is dead.
        let (closed_tx, closed_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut rest = Vec::new();
            let _ = closed_tx.send(output.read_to_end(&mut rest));
        });
        let closed = closed_rx.recv_timeout(Duration::from_secs(5));
        if closed.is_err() {
            // SAFETY: the target still holds the pipe, so it still owns this PID.
            unsafe {
                libc::kill(target_pid, libc::SIGKILL);
            }
        }
        assert!(closed.is_ok(), "the target outlived its killed parent");
    }
}
