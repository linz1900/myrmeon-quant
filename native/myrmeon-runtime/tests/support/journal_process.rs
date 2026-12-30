//! Shared independent Journal process, scoped to a test-owned directory.
use super::unique_tag;
use myrmeon_core::json::Json;
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::ipc::{handshake_client, set_timeouts, PeerRole};
use myrmeon_platform::pg::PgConfig;
use myrmeon_runtime::{jsonutil, protocol};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub(super) struct JournalProcess {
    pub(super) child: Child,
    config_path: PathBuf,
    ready_path: PathBuf,
    token: String,
    boot: String,
    addr: String,
    stderr_path: PathBuf,
}

impl JournalProcess {
    pub(super) fn start(dir: &Path, pg: &PgConfig) -> JournalProcess {
        Self::start_with_prefix(dir, pg, false)
    }

    pub(super) fn start_with_prefix(
        dir: &Path,
        pg: &PgConfig,
        rolling_prefix: bool,
    ) -> JournalProcess {
        std::fs::create_dir_all(dir).expect("journal dir");
        let token = format!("jr2-token-{}", unique_tag("token"));
        let boot_file = dir.join("boot-namespace.txt");
        let boot = boot_namespace(&boot_file).expect("boot namespace");
        let ready_path = dir.join("journal-ready.json");
        let config_path = dir.join("journal.json");
        let pg_json = Json::object()
            .set("host", Json::str(pg.host.clone()))
            .set("port", Json::int(pg.port as i64))
            .set("user", Json::str(pg.user.clone()))
            .set("password", Json::str(pg.password.clone()))
            .set("database", Json::str(pg.database.clone()));
        let config = Json::object()
            .set("bind", Json::str("127.0.0.1:0"))
            .set("token", Json::str(token.clone()))
            .set(
                "boot_file",
                Json::str(boot_file.to_string_lossy().to_string()),
            )
            .set(
                "state_dir",
                Json::str(dir.join("journal-state").to_string_lossy().to_string()),
            )
            .set(
                "ready_file",
                Json::str(ready_path.to_string_lossy().to_string()),
            )
            .set("max_received", Json::int(10_000))
            .set("rolling_prefix", Json::Bool(rolling_prefix))
            .set(
                "identity_index",
                Json::object().set("enabled", Json::Bool(rolling_prefix)),
            )
            .set("pg", pg_json);
        jsonutil::save(&config_path, &config).expect("journal config");
        let stderr_path = dir.join("journal-stderr.log");
        let ready = Json::object()
            .set("dir", Json::str(dir.to_string_lossy().to_string()))
            .set(
                "config",
                Json::str(config_path.to_string_lossy().to_string()),
            )
            .set("token", Json::str(token.clone()))
            .set("boot", Json::str(boot.clone()))
            .set("ready", Json::str(ready_path.to_string_lossy().to_string()))
            .set(
                "stderr",
                Json::str(stderr_path.to_string_lossy().to_string()),
            );
        let mut journal = JournalProcess {
            child: Self::spawn(&ready),
            config_path,
            ready_path,
            token,
            boot,
            addr: String::new(),
            stderr_path,
        };
        journal.wait_ready();
        journal
    }

    fn spawn(ready: &Json) -> Child {
        let config_path = PathBuf::from(ready.str_field("config").expect("config path"));
        let stderr_path = PathBuf::from(ready.str_field("stderr").expect("stderr path"));
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(stderr_path)
            .expect("journal stderr log");
        Command::new(env!("CARGO_BIN_EXE_myrmeon-journal"))
            .arg("--config")
            .arg(&config_path)
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("spawn myrmeon-journal")
    }

    fn wait_ready(&mut self) {
        let ready_path = self.ready_path.clone();
        for _ in 0..500 {
            if let Ok(value) = jsonutil::load(&ready_path) {
                if value.str_field("status").unwrap_or("") == "READY" {
                    self.addr = value.str_field("bind").expect("journal bind").to_string();
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "journal did not become READY; stderr: {}",
            std::fs::read_to_string(&self.stderr_path).unwrap_or_default()
        );
    }

    pub(super) fn connect(&self) -> (TcpStream, Json) {
        Self::connect_to(&self.addr, &self.token, &self.boot)
    }

    pub(super) fn connect_to(addr: &str, token: &str, boot: &str) -> (TcpStream, Json) {
        let addr = addr
            .parse::<std::net::SocketAddr>()
            .expect("numeric Journal address");
        assert!(addr.ip().is_loopback());
        let mut stream = TcpStream::connect(addr).expect("connect journal");
        set_timeouts(&stream, 10_000, 10_000).expect("journal socket timeouts");
        let welcome = handshake_client(
            &mut stream,
            PeerRole::Journal,
            token,
            boot,
            "jr2-test-service",
        )
        .expect("journal handshake");
        assert_eq!(welcome.str_field("type").unwrap(), protocol::WELCOME);
        assert!(
            welcome.str_field("session").unwrap_or("").len() > 0,
            "journal WELCOME must carry the session id"
        );
        (stream, welcome)
    }

    /// Kill the Journal process and start a new incarnation over the SAME PostgreSQL and
    /// state directory. The new process must read the absolute durable prefix back from PG.
    pub(super) fn restart(&mut self) {
        self.kill();
        let _ = std::fs::remove_file(&self.ready_path);
        let ready = Json::object()
            .set(
                "config",
                Json::str(self.config_path.to_string_lossy().to_string()),
            )
            .set(
                "stderr",
                Json::str(self.stderr_path.to_string_lossy().to_string()),
            );
        self.child = Self::spawn(&ready);
        self.wait_ready();
    }

    pub(super) fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for JournalProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
