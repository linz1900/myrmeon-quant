// This file tests file publication under the same exclusive lease used in production.
// Terminal coverage and replay are exercised by recovery::paper_terminal_tests.
use super::*;
use client_session::handoff::inspect;
use std::io::{Seek, Write};

struct Files {
    config: ServiceConfig,
    path: PathBuf,
    lease: std::fs::File,
    prior: Json,
    next: Json,
    epoch: Json,
    fence: Json,
    head: Json,
    restore: RestoreState,
    _dir: Scratch,
}

fn owner(epoch: i64, writer: &str) -> Json {
    Json::object().set("boot", Json::str("test-boot"))
        .set("stream_id", Json::str("domain:operator"))
        .set("epoch", Json::int(epoch)).set("writer", Json::str(writer))
}

fn raw(owner: &Json) -> String {
    String::from_utf8(owner.canonical_bytes()).unwrap()
}

fn replace(lease: &mut std::fs::File, owner: &Json) {
    lease.rewind().unwrap();
    lease.set_len(0).unwrap();
    lease.write_all(&owner.canonical_bytes()).unwrap();
    lease.sync_all().unwrap();
}

fn files() -> Files {
    let dir = Scratch(std::env::temp_dir().join(format!(
        "myrmeon-paper-handoff-{}-{}", std::process::id(), jsonutil::now_ns()
    )));
    std::fs::create_dir(&dir.0).unwrap();
    let mut config = service_config("operator", "synthetic", "BTCUSDT");
    config.status_file = dir.0.join("status.json");
    config.account_origin = Digest::of(b"sealed-opening");
    config.recovery = Some(Json::object()
        .set("ordinary_paper_restart", Json::Bool(true))
        .set("paper_client_range", Json::Bool(true)));
    let path = config.status_file.with_extension("epoch");
    let prior = owner(1, "old");
    let next = owner(2, "new");
    let scope = client_session::identity(&config).unwrap().pin();
    let pin = Json::object()
        .set("schema", Json::str("myrmeon-paper-client-session/2"))
        .set("session_id", Json::str(Digest::of_json(&prior).hex()))
        .set("start", Json::int(101)).set("end_exclusive", Json::int(201))
        .set("sequence", Json::int(4)).set("format", Json::str("DECIMAL"))
        .set("event_id", Json::str(Digest::of(b"range").hex()));
    let epoch = config.epoch_record(1).set(paper_namespace::FIELD, scope.clone())
        .set(client_session::FIELD, pin.clone());
    jsonutil::save_durable(&path, &epoch).unwrap();
    let mut lease = std::fs::OpenOptions::new().create_new(true).read(true).write(true)
        .open(config.status_file.with_extension("writer-lease")).unwrap();
    lease.try_lock().unwrap();
    replace(&mut lease, &prior);
    let digest = Digest::of(b"sealed-close").hex();
    let head = Json::object().set("stream_id", Json::str("domain:operator"))
        .set("last_epoch", Json::int(1)).set("durable_prefix", Json::int(8))
        .set("durable_digest", Json::str(&digest));
    let fence = config.epoch_record(2).set(paper_namespace::FIELD, scope)
        .set(client_session::FIELD, Json::object()
            .set("schema", Json::str("myrmeon-paper-client-fence/1"))
            .set("writer", Json::str(Digest::of_json(&next).hex()))
            .set("prior_epoch", Json::int(1)).set("prior_prefix", Json::int(8))
            .set("prior_digest", Json::str(&digest)).set("range", pin));
    let restore = RestoreState {
        epoch: 2, reconciled_in_memory: true, durable_prefix: 8, durable_digest: Some(digest),
        previous_writer: Some("old".into()), current_writer: Some("new".into()),
        diagnostics: Some(Json::object().set("local_paper_range_covered", Json::Bool(true))),
        ..Default::default()
    };
    Files { config, path, lease, prior, next, epoch, fence, head, restore, _dir: dir }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = self.lease.unlock();
        for ext in ["epoch", "writer-lease", "paper-handoff.json"] {
            let _ = std::fs::remove_file(self.config.status_file.with_extension(ext));
        }
    }
}

#[test]
fn b1_paper_handoff_recovers_only_the_original_sealed_transition() {
    let mut f = files();
    let start = inspect(&f.config, &f.head, 1, true, &raw(&f.prior), &f.next).unwrap().unwrap();
    let unproven = RestoreState { diagnostics: None, ..f.restore.clone() };
    assert!(start.prepare(&f.config, &mut f.lease, &unproven, &f.fence).is_err());
    assert!(!f.config.status_file.with_extension("paper-handoff.json").exists());
    assert!(start.prepare(&f.config, &mut f.lease, &f.restore, &f.fence).unwrap());
    // Interrupted before changing the lease. The valid old pair still stands.
    let fresh = owner(2, "retry");
    let still_old = inspect(&f.config, &f.head, 1, true, &raw(&f.prior), &fresh).unwrap().unwrap();
    assert_eq!(still_old.next, fresh);
    replace(&mut f.lease, &f.next);
    // The lease now contains the successor but the epoch still names the old owner.
    let again = inspect(&f.config, &f.head, 1, true, &raw(&f.next), &fresh).unwrap().unwrap();
    assert_eq!(again.prior, f.prior);
    assert_eq!(again.next, f.next);
    assert!(!again.prepare(&f.config, &mut f.lease, &f.restore, &f.fence).unwrap());
    assert_eq!(jsonutil::load(&f.path).unwrap(), f.epoch);
    jsonutil::save_durable(&f.path, &f.fence).unwrap();
    // The epoch was durable, but deletion of the intent had not completed.
    let third = inspect(&f.config, &f.head, 2, true, &raw(&f.next), &owner(3, "third")).unwrap().unwrap();
    assert_eq!(third.prior, f.next);
    again.complete(&f.config, &mut f.lease).unwrap();
    assert!(!f.config.status_file.with_extension("paper-handoff.json").exists());
    assert_eq!(jsonutil::load(&f.path).unwrap(), f.fence);
}

#[test]
fn b1_paper_handoff_refuses_torn_owner_or_changed_history() {
    let mut f = files();
    let next = raw(&f.next);
    let retry = owner(2, "retry");
    let refused = |lease: &str, head: &Json| inspect(&f.config, head, 1, true, lease, &retry).is_err();
    assert!(refused(&next, &f.head)); // missing intent
    let start = inspect(&f.config, &f.head, 1, true, &raw(&f.prior), &f.next).unwrap().unwrap();
    assert!(start.prepare(&f.config, &mut f.lease, &f.restore, &f.fence).unwrap());
    replace(&mut f.lease, &f.next);
    assert!(refused(&next[..next.len() - 1], &f.head));
    assert!(refused(&raw(&retry), &f.head));
    assert!(refused(&next, &f.head.clone().set("stream_id", Json::str("domain:other"))));
    assert!(refused(&next, &f.head.clone().set("durable_prefix", Json::int(9))));
    assert!(refused(&next, &f.head.clone().set("durable_digest", Json::str(Digest::of(b"other").hex()))));
    let path = f.config.status_file.with_extension("paper-handoff.json");
    let changed = jsonutil::load(&path).unwrap().set("next_digest", Json::str(Digest::ZERO.hex()));
    jsonutil::save_durable(&path, &changed).unwrap();
    assert!(refused(&next, &f.head));
    assert_eq!(jsonutil::load(&f.path).unwrap(), f.epoch);
    assert_eq!(jsonutil::load(&path).unwrap(), changed);
}
