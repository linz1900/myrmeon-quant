//! Synthetic metadata and empty image placeholders. Never launch a program.
use super::*;
use crate::supervisor::SupervisorConfig;
use serde_json::{json, Value};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "myrmeon-writer-handoff-{}", myrmeon_platform::ipc::new_session_token()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn slot(&self, generation: Option<char>) -> (PathBuf, Value) {
        let mut name = String::from("2.4.0");
        let mut entry = json!({"version": "2.4.0", "tag": "default"});
        if let Some(digit) = generation {
            let id = digit.to_string().repeat(32);
            name.push_str(&format!("-g{id}"));
            entry["slot_id"] = json!(id);
        }
        let dir = format!("versions/{name}");
        let root = self.0.join(&dir);
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        for image in ["myrmeon-supervisor.exe", "myrmeon-trading-service.exe", "myrmeon-journal.exe"] {
            fs::write(bin.join(image), b"synthetic").unwrap();
        }
        entry["dir"] = json!(dir);
        entry["install_manifest"] = json!(format!("{dir}/install-manifest.json"));
        let mut manifest = entry.clone();
        manifest["schema"] = json!("myrmeon-install-manifest/1");
        manifest["prefix"] = json!(self.0);
        let bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(root.join("install-manifest.json"), &bytes).unwrap();
        entry["install_manifest_sha256"] = json!(myrmeon_core::Digest::of(&bytes).hex());
        (bin, entry)
    }

    fn select(&self, row: &Value) {
        let mut pointer = row.clone();
        pointer["schema"] = json!("myrmeon-install-current/1");
        fs::write(self.0.join("current.json"), format!("\u{feff}{pointer}")).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn installed_writer_keeps_selection_until_the_last_owner_exits() {
    let f = Fixture::new();
    let (old, a) = f.slot(Some('a'));
    let (next, b) = f.slot(Some('b'));
    let service = old.join("myrmeon-trading-service.exe");
    let pointer = f.0.join("current.json");
    let marker = f.0.join("selection.pending.json");
    let backup = f.0.join("previous.json");
    f.select(&a);
    let first = pin_for(&service).unwrap().unwrap();
    let second = pin_for(&old.join("myrmeon-journal.exe")).unwrap().unwrap();
    fs::write(&marker, b"pending").unwrap();
    assert!(pin_for(&service).is_err());
    assert!(pin_for(&next.join("myrmeon-supervisor.exe")).is_err());
    assert!(fs::rename(&pointer, &backup).is_err());
    drop(first);
    assert!(fs::rename(&pointer, &backup).is_err());
    drop(second);
    fs::rename(&pointer, &backup).unwrap();
    f.select(&b);
    assert!(pin_for(&next.join("myrmeon-supervisor.exe")).is_err());
    fs::remove_file(&marker).unwrap();
    assert!(pin_for(&service).is_err());
    assert!(pin_for(&next.join("myrmeon-supervisor.exe")).unwrap().is_some());
}

#[test]
fn installed_writer_distinguishes_standalone_from_a_displaced_slot() {
    let f = Fixture::new();
    let (bin, entry) = f.slot(None);
    f.select(&entry);
    let name = "myrmeon-trading-service.exe";
    assert!(pin_for(&bin.join(name)).unwrap().is_some());
    let moved = f.0.join("moved");
    fs::rename(bin.parent().unwrap(), &moved).unwrap();
    assert!(pin_for(&moved.join("bin").join(name)).is_err());
    let independent = f.0.join("staging").join("plain").join("bin");
    fs::create_dir_all(&independent).unwrap();
    fs::write(independent.join(name), b"synthetic").unwrap();
    assert!(pin_for(&independent.join(name)).unwrap().is_none());
}

#[test]
fn installed_writer_rebinds_only_a_known_single_slot_paper_plan_in_memory() {
    let f = Fixture::new();
    let (old, a) = f.slot(None);
    let (current, b) = f.slot(Some('b'));
    f.select(&b);
    let history = f.0.join("history.json");
    let mut rows = json!({"schema":"myrmeon-install-history/1", "prefix":f.0, "entries":[a, b]});
    fs::write(&history, rows.to_string()).unwrap();
    let selected = pin_for(&current.join("myrmeon-supervisor.exe")).unwrap().unwrap();
    let lane = f.0.join("lane");
    fs::create_dir(&lane).unwrap();
    let path = lane.join("supervisor.json");
    let mut config = json!({
        "work_dir":lane, "boot_file":lane.join("boot"), "product_lane":true,
        "mode":"PAPER", "scope":"sim-BTC", "control_addr":"127.0.0.1:1",
        "token":"local", "control_token":"test", "scenario":[],
        "report_path":lane.join("supervisor-report.json"), "components":{}
    });
    for role in ["journal", "service"] {
        config["components"][role] = json!({
            "program":old.join(Selection::image(role).unwrap()),
            "config":lane.join(format!("{role}.json")), "log":lane.join(format!("{role}.log"))
        });
    }
    fs::write(lane.join("service.json"), json!({
        "mode":"PAPER", "bind":"127.0.0.1:1", "boot_file":lane.join("boot"),
        "token":"local", "control_token":"test", "domain":{"venue":"sim","instrument":"BTC"}
    }).to_string()).unwrap();
    let original = config.to_string();
    fs::write(&path, &original).unwrap();
    let plan = SupervisorConfig::load(&path).unwrap();
    let mut bound = plan.clone();
    selected.bind(&path, &mut bound).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    for (role, spec) in &bound.components {
        assert_eq!(spec.program, selected.bin.join(Selection::image(role).unwrap()));
        assert_eq!(spec.config, plan.components[role].config);
    }
    let mut mixed = plan.clone();
    mixed.components.get_mut("journal").unwrap().program = bound.components["journal"].program.clone();
    assert!(selected.bind(&path, &mut mixed).is_none());
    let mut wrong = plan.clone();
    wrong.mode = myrmeon_core::ids::Mode::Live;
    assert!(selected.bind(&path, &mut wrong).is_none());
    let mut wrong = plan.clone();
    wrong.control_token.push('x');
    assert!(selected.bind(&path, &mut wrong).is_none());
    rows["entries"][0]["install_manifest_sha256"] = json!("0".repeat(64));
    fs::write(&history, rows.to_string()).unwrap();
    let mut changed = plan;
    assert!(selected.bind(&path, &mut changed).is_none());
}
