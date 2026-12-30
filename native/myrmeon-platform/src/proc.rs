//! Process supervision: spawn without a shell, confirm OS exit, terminate the tree.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum ProcError {
    Io(std::io::Error),
    StillRunning(String),
    TreeUnconfirmed(String),
}

impl std::fmt::Display for ProcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProcError::Io(e) => write!(f, "process io: {e}"),
            ProcError::StillRunning(name) => write!(f, "process still running: {name}"),
            ProcError::TreeUnconfirmed(reason) => write!(f, "tree stop unconfirmed: {reason}"),
        }
    }
}

impl std::error::Error for ProcError {}

impl From<std::io::Error> for ProcError {
    fn from(value: std::io::Error) -> Self {
        ProcError::Io(value)
    }
}

pub type Result<T> = std::result::Result<T, ProcError>;

/// Claim one machine-wide name for the lifetime of this non-inheritable
/// handle. A contender never waits or takes ownership of a prior object.
#[cfg(windows)]
pub fn claim_covered_paper_pool(
    key: myrmeon_core::Digest,
) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(attributes: *const std::ffi::c_void, owner: i32, name: *const u16)
            -> RawHandle;
        fn GetLastError() -> u32;
    }

    let name: Vec<u16> = format!(r"Global\Myrmeon.CoveredPaper.{}", key.hex())
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: the terminated UTF-16 buffer lives through the call. Null
    // attributes disable inheritance. Sample the creation status immediately.
    let (raw, status) = unsafe {
        let raw = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        (raw, GetLastError())
    };
    if raw.is_null() {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: a successful call returns a new closeable handle even when
    // the name already exists. Drop the contender's handle on refusal.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    const ERROR_ALREADY_EXISTS: u32 = 183;
    if status == ERROR_ALREADY_EXISTS {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    Ok(handle)
}

pub struct ChildHandle {
    pub name: String,
    pub child: Child,
    pub pid: u32,
    log_path: Option<PathBuf>,
    tree_stop_failed: bool,
}

impl ChildHandle {
    /// Spawn a native binary directly with an explicit environment and log redirect.
    pub fn spawn(
        name: impl Into<String>,
        program: &Path,
        args: &[String],
        envs: &[(String, String)],
        cwd: Option<&Path>,
        log_path: Option<&Path>,
    ) -> Result<ChildHandle> {
        let mut command = Command::new(program);
        command.args(args);
        for (key, value) in envs {
            command.env(key, value);
        }
        if let Some(dir) = cwd {
            command.current_dir(dir);
        }
        match log_path {
            Some(path) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let stdout = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)?;
                let stderr = stdout.try_clone()?;
                command.stdout(Stdio::from(stdout));
                command.stderr(Stdio::from(stderr));
            }
            None => {
                command.stdout(Stdio::null());
                command.stderr(Stdio::null());
            }
        }
        command.stdin(Stdio::null());
        let child = command.spawn()?;
        let pid = child.id();
        Ok(ChildHandle {
            name: name.into(),
            child,
            pid,
            log_path: log_path.map(|p| p.to_path_buf()),
            tree_stop_failed: false,
        })
    }

    pub fn log_path(&self) -> Option<&Path> {
        self.log_path.as_deref()
    }

    /// A failed Windows tree stop remains unconfirmed even after the root exits.
    pub fn tree_stop_failed(&self) -> bool {
        self.tree_stop_failed
    }

    /// Request termination and confirm root exit. On Windows a running root also
    /// requires taskkill success. A natural root exit says nothing about descendants.
    pub fn terminate_tree(&mut self) -> Result<()> {
        #[cfg(windows)]
        {
            self.terminate_windows_tree(|pid| {
                Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
            })
        }
        #[cfg(not(windows))]
        {
            let _ = Command::new("kill")
                .args(["-TERM", &self.pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            self.finish_root_stop()
        }
    }

    #[cfg(windows)]
    fn terminate_windows_tree(
        &mut self,
        stop: impl FnOnce(u32) -> std::io::Result<ExitStatus>,
    ) -> Result<()> {
        let result = match self.child.try_wait() {
            Err(error) => Err(ProcError::Io(error)),
            // Never request a PID-based stop for an observed exit.
            Ok(Some(_)) => Ok(()),
            Ok(None) => {
                let status = stop(self.child.id());
                // Still clean up our own child if taskkill failed to run or
                // reported partial failure. Root cleanup cannot prove a tree stop.
                let root = self.finish_root_stop();
                match status {
                    Ok(status) if status.success() => root,
                    Ok(status) => Err(ProcError::TreeUnconfirmed(format!(
                        "{}: taskkill returned {status}",
                        self.name
                    ))),
                    Err(error) => Err(ProcError::Io(error)),
                }
            }
        };
        if result.is_err() {
            self.tree_stop_failed = true;
        } else if self.tree_stop_failed {
            return Err(ProcError::TreeUnconfirmed(self.name.clone()));
        }
        result
    }

    fn finish_root_stop(&mut self) -> Result<()> {
        let _ = self.child.kill();
        self.wait_timeout(Duration::from_secs(5));
        if self.confirm_exit() {
            Ok(())
        } else {
            Err(ProcError::StillRunning(self.name.clone()))
        }
    }

    pub fn wait_timeout(&mut self, timeout: Duration) -> Option<ExitStatus> {
        let start = Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {
                    if start.elapsed() >= timeout {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return None,
            }
        }
    }

    pub fn confirm_exit(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

impl Drop for ChildHandle {
    fn drop(&mut self) {
        if !self.confirm_exit() {
            let _ = self.terminate_tree();
        }
    }
}

/// Run a short command to completion and capture its exit status (no shell).
pub fn run(program: &Path, args: &[&str]) -> Result<ExitStatus> {
    Ok(Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?)
}

#[cfg(all(test, windows))]
mod windows_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn spawn_and_confirm_exit() {
        let handle = ChildHandle::spawn(
            "cmd",
            Path::new("C:\\Windows\\System32\\cmd.exe"),
            &["/C".into(), "exit".into(), "7".into()],
            &[],
            None,
            None,
        );
        let mut handle = handle.unwrap();
        let status = handle.wait_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(status.code(), Some(7));
        assert!(handle.confirm_exit());
        handle
            .terminate_windows_tree(|_| panic!("targeted an exited child"))
            .unwrap();
        assert!(!handle.tree_stop_failed());
    }

    #[test]
    #[cfg(windows)]
    fn terminate_tree_kills_long_child() {
        let mut handle = ChildHandle::spawn(
            "ping",
            Path::new("C:\\Windows\\System32\\PING.EXE"),
            &["-n".into(), "60".into(), "127.0.0.1".into()],
            &[],
            None,
            None,
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!handle.confirm_exit());
        handle.terminate_tree().unwrap();
        assert!(handle.confirm_exit());
    }
}
