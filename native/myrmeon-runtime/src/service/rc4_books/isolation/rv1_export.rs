//! Export distinct peer responses and precommitted recovery inputs. No
//! replacement receives the original journal, Core image or authorizations.
use super::*;
use std::path::Path;

const RETAINED: &str = "myrmeon-rv1-retained/1";
const IDS: [i64; 6] = [701, 702, 703, 705, 706, 707];

// The parent may kill this process as soon as the ready record is visible.
// No recovery Core, history script or derived settlement exists at this point.
pub(super) fn hold_writer(sim: &Sim, at: i64, funding_pin: Digest, pins: &[Origin]) -> ! {
    assert_eq!(pins.len(), IDS.len());
    let funding = jsonutil::load(&sim._scratch.0.join("before-orders.json")).unwrap();
    assert_eq!(Digest::of_json(&funding), funding_pin);
    let origins = pins
        .iter()
        .zip(IDS)
        .map(|((pin, file, alias), id)| {
            let body = jsonutil::load(file).unwrap();
            assert_eq!(Digest::of_json(&body), *pin);
            let ack = VenueReport::from_json(body.get("ack").unwrap()).unwrap();
            assert_eq!(ack.venue_order_id, id.to_string());
            assert_eq!(&ack.client_order_id, alias);
            body
        })
        .collect();
    let retained = Json::object()
        .set("schema", Json::str(RETAINED))
        .set("at", Json::int(at))
        .set("funding", funding)
        .set("origins", Json::array(origins));
    jsonutil::save_durable(Path::new("retained.json"), &retained).unwrap();
    let ready = Json::object()
        .set("pid", Json::int(i64::from(std::process::id())))
        .set("pin", Json::str(Digest::of_json(&retained).hex()))
        .set("placements", Json::int(6))
        .set("uid", Json::int(7819));
    jsonutil::save_durable(Path::new("original-ready.json"), &ready).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(120));
    panic!("RV1 original writer was not interrupted");
}

// The existing recovery checks reread the individual receipts from disk.
// Remove only these fixture files before Sim drops its scratch directory.
struct Copies(std::path::PathBuf);
impl Drop for Copies {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("before-orders.json"));
        for id in IDS {
            let _ = std::fs::remove_file(self.0.join(format!("origin-{id}.json")));
        }
    }
}

fn compile(
    persist: impl FnMut(&Sim, &EconomicCore, &EconomicCore, &mut EconomicCore, &[DomainEvent]),
) {
    let retained =
        jsonutil::load(Path::new("retained.json")).expect("RV1 original commitment mismatch");
    assert_eq!(
        std::env::var("MYRMEON_RV1_ORIGINAL_PIN").as_deref(),
        Ok(Digest::of_json(&retained).hex().as_str()),
        "RV1 original commitment mismatch"
    );
    assert_eq!(retained.str_field("schema"), Ok(RETAINED));
    let at = retained.int_field("at").unwrap();
    let funding = retained.get("funding").unwrap();
    let origins = retained.get("origins").unwrap().as_array().unwrap();
    assert_eq!(origins.len(), IDS.len());
    let mut sim = fixture();
    // Recreate the static settlement asset list without activating any book.
    sim.rt.config.spot_instruments.insert(
        "ETHUSDT".into(),
        ("ETH".into(), std::collections::BTreeSet::from(["C".into()])),
    );
    let copies = Copies(sim._scratch.0.clone());
    jsonutil::save_durable(&copies.0.join("before-orders.json"), funding).unwrap();
    let mut pins = Vec::new();
    for (origin, id) in origins.iter().zip(IDS) {
        let ack = VenueReport::from_json(origin.get("ack").unwrap()).unwrap();
        assert_eq!(ack.venue_order_id, id.to_string());
        let file = copies.0.join(format!("origin-{id}.json"));
        jsonutil::save_durable(&file, origin).unwrap();
        pins.push((Digest::of_json(origin), file, ack.client_order_id));
    }
    recover(&mut sim, at, Digest::of_json(funding), &pins, persist);
}

#[test]
#[ignore = "requires a new isolated RV1 service directory"]
fn rv1_export_archive() {
    assert_eq!(std::env::var("MYRMEON_RV1_EXPORT").as_deref(), Ok("1"));
    for name in ["archive.json", "recovery-input.json", "archive.sha256"] {
        assert!(!Path::new(name).try_exists().unwrap());
    }
    let mut inputs = Vec::new();
    let mut peer = Vec::new();
    let mut opening = None;
    let lane = std::env::current_dir().unwrap();
    let root = lane.parent().unwrap();
    let writer = match std::env::var("MYRMEON_RV1_STAGE").as_deref() {
        Ok("writer") => true,
        Ok("compiler") => false,
        _ => panic!("MYRMEON_RV1_STAGE must be writer or compiler"),
    };
    assert_eq!(
        lane.file_name().unwrap(),
        if writer { "original" } else { "lane" }
    );
    assert!(root
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("rv1-spot-"));
    assert_eq!(
        std::path::PathBuf::from(std::env::var_os("MYRMEON_OPERATOR_ROOT").unwrap()),
        root.join("isolated")
    );
    assert!(root.join("isolated").is_dir());
    if writer {
        assert_eq!(
            std::env::temp_dir().canonicalize().unwrap(),
            lane.canonicalize().unwrap()
        );
        for name in ["retained.json", "original-ready.json"] {
            assert!(!Path::new(name).try_exists().unwrap());
        }
        run_case(true, true, |_, _, _, _, _| {
            panic!("writer entered recovery")
        });
        unreachable!("the original writer must be interrupted");
    }
    compile(|_, _, _, core, events| {
        if events.is_empty() {
            return;
        }
        let [event] = events else {
            panic!("one event per cut")
        };
        let seq = event.sequence;
        assert_eq!(seq as usize, inputs.len() + 1);
        let payload = &event.payload;
        let scan = payload.get("scan").unwrap();
        let wallet = scan.get("wallet").unwrap().clone();
        let opens = scan.get("pages").unwrap().as_array().unwrap()[0]
            .get("orders")
            .unwrap()
            .clone();
        let evidence = payload.get("historical_spot_evidence");
        let history = evidence.and_then(|e| e.get("history"));
        if let Some(doc) = evidence
            .and_then(|e| e.get("settled_spot_buys"))
            .and_then(|e| e.get("funding"))
        {
            assert_eq!(opening.get_or_insert_with(|| doc.clone()), doc);
        }
        let (action, keys) = match seq {
            1 => ("QUARANTINE", vec![]),
            6 => ("RETIRE", vec![702]),
            7 => ("SETTLE", vec![701]),
            9 => ("SETTLE", vec![703]),
            12 => ("SETTLE", vec![705]),
            18 => ("SETTLE", vec![707, 706]),
            _ => ("DISCOVER", vec![]),
        };
        let selection = keys
            .into_iter()
            .map(|id| {
                Json::object()
                    .set("symbol", Json::str("BTCUSDT"))
                    .set("orderId", Json::int(id))
            })
            .collect();
        inputs.push(
            Json::object()
                .set("action", Json::str(action))
                .set("sequence", Json::int(seq as i64))
                .set("orders", Json::array(selection))
                .set(
                    "ledger",
                    Json::str(Digest::of_json(&core.ledger().to_state_json()).hex()),
                )
                .set("wallet", Json::str(Digest::of_json(&wallet).hex()))
                .set("opens", Json::str(Digest::of_json(&opens).hex()))
                .set(
                    "history",
                    history
                        .and_then(|h| h.get("pin"))
                        .cloned()
                        .unwrap_or(Json::Null),
                )
                .set(
                    "origins",
                    evidence
                        .and_then(|e| e.get("origins"))
                        .cloned()
                        .unwrap_or(Json::array(vec![])),
                ),
        );
        peer.push(
            Json::object()
                .set("wallet", wallet)
                .set("opens", opens)
                .set(
                    "statement",
                    history
                        .and_then(|h| h.get("body"))
                        .cloned()
                        .unwrap_or(Json::Null),
                ),
        );
    });
    assert_eq!(inputs.len(), 18);
    let funding = opening.unwrap();
    let script = Json::object()
        .set("funding", funding.get("body").unwrap().clone())
        .set("cuts", Json::array(peer));
    let archive = Json::object()
        .set("schema", Json::str("myrmeon-controlled-spot-archive/1"))
        .set("funding", funding)
        .set("cuts", Json::array(inputs));
    jsonutil::save_durable(Path::new("archive.json"), &script).unwrap();
    jsonutil::save_durable(Path::new("recovery-input.json"), &archive).unwrap();
    std::fs::write("archive.sha256", Digest::of_json(&archive).hex()).unwrap();
    println!("RV1 compiled retained placements=6 account=synthetic uid=7819");
}

#[test]
#[ignore = "requires a guarded synthetic recovery lane"]
fn rv1_run_service() {
    assert_eq!(std::env::var("MYRMEON_RV1_SERVICE").as_deref(), Ok("1"));
    let path = Path::new("service.json");
    let svc = jsonutil::load(path).unwrap();
    assert_eq!(svc.str_field("mode"), Ok("LIVE_CONTROLLED"));
    assert_eq!(
        svc.get("venue").unwrap().str_field("adapter"),
        Ok("BINANCE_NATIVE_LOOPBACK")
    );
    assert!(svc.get("execution_domains").is_none());
    assert!(svc
        .get("recovery")
        .unwrap()
        .str_field("controlled_spot_archive_sha256")
        .is_ok());
    crate::service::run(path).unwrap();
}
