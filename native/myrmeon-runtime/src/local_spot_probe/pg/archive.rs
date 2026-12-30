//! Exercise T4 evidence loss against a second empty loopback cluster.
//! The only retained object comes from the simulator parent before it kills
//! the strategy process. It carries no Worker state or recovery checkpoint.
use super::*;
use crate::local_depth::simulation::history::restore_response;

pub(super) const CAPTURE: &str = "MYRMEON_LOCAL_CAPTURE";
pub(super) const ARCHIVE: &str = "MYRMEON_LOCAL_ARCHIVE_PIN";

pub(super) fn placement(
    core: &EconomicCore,
    terms: &SpotTerms,
    order: &ApprovedOrderRef,
    out: &[VenueReport],
) -> Json {
    Json::object()
        .set("through", Json::int(core.seq() as i64))
        .set("order", order.to_json())
        .set(
            "pin",
            Json::str(commitment(core, terms, order, out).unwrap().hex()),
        )
        .set(
            "reports",
            Json::array(out.iter().map(VenueReport::to_json).collect()),
        )
}

pub(super) fn retain(
    lane: &Path,
    cfg: &RecoveryConfig,
    mode: Mode,
    opening: &Json,
    terms: &SpotTerms,
    placements: Vec<Json>,
    writer: &mut Journal,
) {
    let epochs = read_back(cfg);
    assert_eq!(epochs.len(), 1);
    assert_eq!(epochs[0].durable_prefix, 12);
    let data = Json::object()
        .set("schema", Json::str("local-placement-history/1"))
        .set("opening", opening.clone())
        .set("mode", Json::str(mode.as_str()))
        .set("terms", Json::str(terms.digest().hex()))
        .set("events", encoded(&epochs[0].events))
        .set("placements", Json::array(placements));
    let data = if fresh::enabled() {
        data.set("schema", Json::str("local-placement-history/2"))
            .set("continuation", fresh::contract())
    } else {
        data
    };
    let digest = Digest::of_json(&data);
    // Use the harness pipe. Never put the unacknowledged response in the
    // strategy writer's file tree before the independent observer receives it.
    eprintln!("T4_RETAIN {} {}", digest.hex(), data.canonical_string());
    let reply = wait_for(lane.parent().unwrap(), "custody-received", || {
        writer.0.try_wait().unwrap().is_none()
    });
    assert_eq!(reply, Json::str(digest.hex()));
    std::fs::remove_file(lane.parent().unwrap().join("custody-received")).unwrap();
    assert!(writer.0.try_wait().unwrap().is_none());
}

struct Verified {
    venue: SimVenueState,
    core: EconomicCore,
    order: ApprovedOrderRef,
    pin: Digest,
    response: Json,
}

fn verify(
    retained: Option<Digest>,
    history: &Json,
    opening: &EconomicCore,
    terms: &SpotTerms,
    mut venue: SimVenueState,
) -> Result<Verified, Origin> {
    let retained = retained.ok_or(Origin::External)?;
    let invalid = |_| Origin::Disputed;
    let get = |obj: &Json, k: &str| obj.get(k).cloned().ok_or(Origin::Disputed);
    let schema = if fresh::enabled() {
        if get(history, "continuation")? != fresh::contract() {
            return Err(Origin::Disputed);
        }
        "local-placement-history/2"
    } else {
        "local-placement-history/1"
    };
    if Digest::of_json(history) != retained
        || history.str_field("schema").map_err(invalid)? != schema
        || get(history, "opening")? != opening.to_state_json()
        || opening.seq() != 0
        || history.str_field("terms").map_err(invalid)? != terms.digest().hex()
        || history.str_field("mode").map_err(invalid)? != opening.config().descriptor.mode.as_str()
    {
        return Err(Origin::Disputed);
    }
    let events = get(history, "events")?
        .as_array()
        .ok_or(Origin::Disputed)?
        .iter()
        .map(DomainEvent::from_json)
        .collect::<myrmeon_core::Result<Vec<_>>>()
        .map_err(invalid)?;
    if events.len() != 12
        || encoded(&events) != get(history, "events")?
        || events.iter().enumerate().any(|(i, e)| {
            e.sequence != i as u64 + 1
                || e.stream_epoch != 1
                || e.logical_time != LogicalTime::new(opening.timeline().clone(), 12)
        })
    {
        return Err(Origin::Disputed);
    }
    let placements = get(history, "placements")?;
    let [first, second] = placements.as_array().ok_or(Origin::Disputed)?.as_slice() else {
        return Err(Origin::Disputed);
    };
    let mut core = opening.clone();
    for (p, through) in [(first, 5usize), (second, 12)] {
        let start = core.seq() as usize;
        if p.uint_field::<usize>("through").map_err(invalid)? != through {
            return Err(Origin::Disputed);
        }
        core = core
            .replay_owned_batch(&events[start..through])
            .map_err(invalid)?;
        let order = ApprovedOrderRef::from_json(&get(p, "order")?).map_err(invalid)?;
        let pin = Digest::parse_hex(p.str_field("pin").map_err(invalid)?).map_err(invalid)?;
        let response = get(p, "reports")?;
        let rows = response
            .as_array()
            .ok_or(Origin::Disputed)?
            .iter()
            .map(VenueReport::from_json)
            .collect::<myrmeon_core::Result<Vec<_>>>()
            .map_err(invalid)?;
        let Some(tail) = rows.get(1..) else {
            return Err(Origin::External);
        };
        let status = classify(Some(pin), &core, terms, &order, &rows, tail);
        if status != Origin::Matched {
            return Err(status);
        }
        if placement(&core, terms, &order, &rows) != *p {
            return Err(Origin::Disputed);
        }
        let at = LogicalTime::new(opening.timeline().clone(), 12);
        restore_response(&mut venue, &order, &rows, &at).map_err(invalid)?;
        if through == 12 {
            if core.orders().count() != 2 || venue.seen_client_orders.len() != 2 {
                return Err(Origin::Disputed);
            }
            return Ok(Verified {
                venue,
                core,
                order,
                pin,
                response,
            });
        }
        // A's witnessed rows must reproduce the committed settlement before B.
        let mut audit = core.clone();
        for row in &rows {
            audit
                .apply_report(row, &at, &MonoTime::new("local", 12))
                .map_err(invalid)?;
        }
        if audit.drain_events() != events[5..8] {
            return Err(Origin::Disputed);
        }
    }
    Err(Origin::Disputed)
}

pub(super) fn replace(
    lane: &Path,
    cfg: &RecoveryConfig,
    initial: &EconomicCore,
    terms: &SpotTerms,
    venue: SimVenueState,
    socket: &mut TcpStream,
    retained: Digest,
    history: Json,
) -> (SimVenueState, Digest, Json) {
    assert!(read_back(cfg).is_empty());
    for file in [
        "request-a",
        "request-b",
        "capture",
        "venue-b",
        "reply-a",
        "unclaimed",
    ] {
        assert!(!lane.join(file).exists());
    }
    let check = |pin, raw: &Json| verify(pin, raw, initial, terms, venue.clone());
    assert!(matches!(check(None, &history), Err(Origin::External)));
    assert!(matches!(
        check(Some(Digest::ZERO), &history),
        Err(Origin::Disputed)
    ));
    if fresh::enabled() {
        let changed = history.clone().set(
            "continuation",
            fresh::contract().set("program", Json::str(Digest::ZERO.hex())),
        );
        assert!(matches!(
            check(Some(Digest::of_json(&changed)), &changed),
            Err(Origin::Disputed)
        ));
        eprintln!("T4_CONTRACT changed_program=refused");
    }
    let changed = history.clone().set("events", Json::array(vec![]));
    assert!(matches!(
        check(Some(retained), &changed),
        Err(Origin::Disputed)
    ));
    let rows = history.get("placements").unwrap().as_array().unwrap();
    let mut forged = rows.clone();
    let mut tail = forged[1]
        .get("reports")
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    tail[1] = tail[1].clone().set("fee", Json::str("0.01"));
    forged[1] = forged[1].clone().set("reports", Json::array(tail));
    let changed = history.clone().set("placements", Json::array(forged));
    assert!(matches!(
        check(Some(Digest::of_json(&changed)), &changed),
        Err(Origin::Disputed)
    ));
    assert!(read_back(cfg).is_empty());
    let Verified {
        venue,
        core,
        order,
        pin,
        response,
    } = check(Some(retained), &history).unwrap();
    let unclaimed = Json::array(response.as_array().unwrap()[1..].to_vec());
    assert_eq!(append(socket, 1, 0, &history), 12);
    assert_eq!(
        encoded(&read_back(cfg)[0].events),
        *history.get("events").unwrap()
    );
    let checkpoint = core.compact_recovery_image().unwrap();
    assert_eq!(
        restored(cfg, &initial.to_state_json(), &checkpoint)
            .recovery_image()
            .unwrap(),
        core.recovery_image().unwrap()
    );
    publish(
        lane,
        "request-b",
        Json::object()
            .set("order", order.to_json())
            .set("checkpoint", checkpoint),
    );
    publish(lane, "unclaimed", unclaimed);
    eprintln!("T4_EMPTY prior=0 external=1 disputed=3 copied_checkpoints=0 verified_prefix=12");
    (venue, pin, response)
}

pub(super) fn projection(cfg: &RecoveryConfig, opening: &Json, checkpoint: &Json) -> Digest {
    let all = read_back(cfg)
        .into_iter()
        .flat_map(|epoch| epoch.events)
        .collect::<Vec<_>>();
    let projection = Json::object().set("events", encoded(&all)).set(
        "image",
        restored(cfg, opening, checkpoint).recovery_image().unwrap(),
    );
    Digest::of_json(&projection)
}

pub(super) fn final_state(cfg: &RecoveryConfig, opening: &Json, checkpoint: &Json) {
    eprintln!("T4_LEDGER {}", projection(cfg, opening, checkpoint).hex());
}
