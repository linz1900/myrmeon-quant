use super::*;
use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::process::ExitStatusExt;
use std::process::ChildStdin;
use std::sync::mpsc::{self, Receiver};

const ROLE: &str = "MYRMEON_TEST_PROC_TREE_ROLE";

fn fixture(role: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "proc::windows_tests::tree_process",
        "--nocapture",
    ])
    .env(ROLE, role);
    cmd
}

#[test]
fn tree_process() {
    match std::env::var(ROLE).as_deref() {
        Ok("root") => assert!(fixture("leaf").status().unwrap().success()),
        Ok("leaf") => {
            // Only the grandchild speaks on stderr. EOF on stdin also releases
            // an orphan if a test assertion unwinds before explicit cleanup.
            eprintln!("ready");
            for line in io::stdin().lock().lines() {
                assert_eq!(line.unwrap(), "ping");
                eprintln!("alive");
            }
        }
        _ => {}
    }
}

struct Tree {
    input: Option<ChildStdin>,
    root: ChildHandle,
    events: Receiver<Option<String>>,
}

impl Tree {
    fn start() -> Self {
        let mut child = fixture("root")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let stderr = child.stderr.take().unwrap();
        let (tx, events) = mpsc::channel();
        let tree = Self {
            input,
            root: ChildHandle {
                name: "test root".into(),
                pid: child.id(),
                child,
                log_path: None,
                tree_stop_failed: false,
            },
            events,
        };
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                if tx.send(Some(line.unwrap())).is_err() {
                    return;
                }
            }
            let _ = tx.send(None);
        });
        assert_eq!(tree.next_event().as_deref(), Some("ready"));
        assert!(!tree.root.tree_stop_failed());
        tree
    }

    fn next_event(&self) -> Option<String> {
        self.events.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    fn check_failed_stop(&mut self) {
        assert!(self.root.confirm_exit());
        assert!(self.root.tree_stop_failed());
        assert!(self.root.terminate_tree().is_err());
        writeln!(self.input.as_mut().unwrap(), "ping").unwrap();
        assert_eq!(self.next_event().as_deref(), Some("alive"));
        drop(self.input.take());
        assert_eq!(self.next_event(), None);
    }
}

#[test]
fn failed_tree_status_survives_root_cleanup() {
    let mut tree = Tree::start();
    let pid = tree.root.child.id();
    let result = tree.root.terminate_windows_tree(|target| {
        assert_eq!(target, pid);
        Ok(ExitStatus::from_raw(5))
    });
    assert!(matches!(result, Err(ProcError::TreeUnconfirmed(_))));
    tree.check_failed_stop();
}

#[test]
fn tree_command_io_error_survives_root_cleanup() {
    let mut tree = Tree::start();
    let result = tree
        .root
        .terminate_windows_tree(|_| Err(io::ErrorKind::PermissionDenied.into()));
    assert!(matches!(result, Err(ProcError::Io(e)) if e.kind() == io::ErrorKind::PermissionDenied));
    tree.check_failed_stop();
}

#[test]
fn tree_stop_closes_grandchild_pipe_before_input_is_released() {
    let mut tree = Tree::start();
    tree.root.terminate_tree().unwrap();
    assert!(tree.root.confirm_exit());
    assert!(!tree.root.tree_stop_failed());
    // The input writer stays open, so the leaf cannot exit cooperatively.
    assert_eq!(tree.next_event(), None);
}
