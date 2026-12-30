// The guarded harness creates a new cluster and deletes its entire directory
// after the test. Never infer a server, credentials or port from local defaults.
fn disposable_lane() -> (PathBuf, Json) {
    let root = PathBuf::from(std::env::var_os("MYRMEON_R1_TEST_ROOT").unwrap());
    assert!(root.is_absolute() && root.join("cluster/PG_VERSION").is_file());
    assert_eq!(
        root.canonicalize().unwrap(),
        std::env::temp_dir().canonicalize().unwrap()
    );
    let doc = jsonutil::load(&root.join("test.json")).unwrap();
    let pg = doc.get("pg").unwrap();
    assert_eq!(pg.str_field("host"), Ok("127.0.0.1"));
    assert_eq!(pg.str_field("database"), Ok("interval_test"));
    assert_eq!(pg.str_field("user"), Ok("fixture"));
    assert!(!pg.str_field("password").unwrap().is_empty());
    let port = u16::try_from(pg.int_field("port").unwrap()).unwrap();
    assert_ne!(port, 0);
    assert_eq!(
        std::env::var("MYRMEON_TEST_PG_PORT").unwrap(),
        port.to_string()
    );
    for key in ["host", "database", "user", "password"] {
        let supplied =
            std::env::var(format!("MYRMEON_TEST_PG_{}", key.to_ascii_uppercase())).unwrap();
        assert!(
            pg.str_field(key) == Ok(supplied.as_str()),
            "unexpected fixture {key}"
        );
    }
    (root.join(LANE), pg.clone())
}

fn journal_config(lane: &Path, pg: Json) -> Json {
    Json::object()
        .set("bind", Json::str("127.0.0.1:0"))
        .set("token", Json::str(TOKEN))
        .set(
            "boot_file",
            Json::str(lane.join("boot.txt").to_str().unwrap()),
        )
        .set(
            "state_dir",
            Json::str(lane.join("journal-state").to_str().unwrap()),
        )
        .set(
            "ready_file",
            Json::str(lane.join("journal-ready.json").to_str().unwrap()),
        )
        .set("pg", pg)
}

// journal::run listens indefinitely. Keep its lifetime separate from the test
// runner so the last read can prove that no writer process is needed.
struct Journal(Child);

impl Drop for Journal {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_journal(lane: &Path) -> (Journal, SocketAddr) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--ignored", "--nocapture", "--test-threads=1", CHILD_TEST])
        .env(CHILD, "1")
        .stdin(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut process = Journal(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "Journal exited before READY"
        );
        if let Ok(ready) = jsonutil::load(&lane.join("journal-ready.json")) {
            assert_eq!(ready.str_field("status"), Ok("READY"));
            assert_eq!(ready.int_field("pid"), Ok(process.0.id() as i64));
            let addr: SocketAddr = ready.str_field("bind").unwrap().parse().unwrap();
            assert!(addr.ip().is_loopback());
            return (process, addr);
        }
        assert!(Instant::now() < deadline, "Journal did not become ready");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn run_journal_child(file: &Path, config: &Json) {
    if std::env::var(CHILD).as_deref() == Ok("1") {
        assert!(jsonutil::load(file).unwrap() == *config);
        // The parent holds the pipe open. A killed test runner must not leave
        // a detached Journal process listening on the fixture address.
        std::thread::spawn(|| {
            use std::io::Read;
            let _ = std::io::stdin().read(&mut [0]);
            std::process::exit(0);
        });
        journal::run(file).unwrap();
        unreachable!("controlled Journal listener stopped unexpectedly");
    }
}
