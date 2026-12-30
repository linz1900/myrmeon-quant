//! Original controlled writer. Only a native placement response installed
//! by this owner can supply an origin. Queries and monitors have no such role.
use super::*;

const UID: i64 = 7819;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "controlled Spot placement evidence unavailable",
    }
}

pub(super) fn enabled(config: &ServiceConfig) -> bool {
    config
        .recovery
        .as_ref()
        .and_then(|r| r.get("controlled_spot_receipts"))
        .is_some()
}

pub(super) fn validate(config: &ServiceConfig) -> Result<()> {
    if !enabled(config) {
        return Ok(());
    }
    if config
        .recovery
        .as_ref()
        .and_then(|r| r.get("controlled_spot_receipts"))
        .and_then(Json::as_bool)
        != Some(true)
        || !config.has_manual_book()
        || config.capital_fixture.is_none()
        || config.account != "synthetic"
        || config.venue_name != "binance"
        || config.mode != Mode::LiveControlled
        || config.product != Product::Spot
        || config.archive_only()
        || config.allow_auto_recovery
        || config.live_credential_ref().is_none()
        || config.binance.is_none()
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn start(
    config: &ServiceConfig,
    epoch: u64,
    venue: &crate::binance::BinanceTransport,
) -> Result<()> {
    if !enabled(config) {
        return Ok(());
    }
    if epoch != 1 {
        return Err(invalid());
    }
    venue.require_controlled_writer(UID)?;
    // The writer lease is already held. Never reuse a directory left by
    // another run, even if the original local epoch file has disappeared.
    let dir = config.status_file.with_extension("placements");
    std::fs::create_dir(&dir).map_err(|_| invalid())?;
    std::fs::create_dir(dir.join("capital")).map_err(|_| invalid())
}

fn publish(path: &Path, record: &Json) -> Result<()> {
    if path.try_exists().map_err(|_| invalid())? {
        return if jsonutil::load(path)? == *record {
            Ok(())
        } else {
            Err(invalid())
        };
    }
    // Publish the complete, flushed inode without replacing an existing
    // receipt. An interrupted staging file is never an authority source.
    let staging = path.with_extension("pending");
    jsonutil::save_durable(&staging, record)?;
    std::fs::hard_link(&staging, path).map_err(|_| invalid())?;
    jsonutil::remove_durable(&staging)?;
    Ok(())
}

fn record(schema: &str, body: Json) -> Json {
    Json::object()
        .set("schema", Json::str(schema))
        .set("pin", Json::str(Digest::of_json(&body).hex()))
        .set("body", body)
}

// Only the Journal owner can reach this callback after matching the
// outstanding command to its durable event. Capture before worker launch.
pub(super) fn capital_acknowledged(
    rt: &mut Runtime,
    event: &myrmeon_core::event::DomainEvent,
    receipt: &myrmeon_core::capital::CapitalReceipt,
) {
    if !enabled(&rt.config) {
        return;
    }
    let write = || -> Result<Digest> {
        if event.sequence != receipt.sequence
            || event.event_id != receipt.event_id
            || event.stream_epoch != receipt.epoch
            || event.stream_epoch != 1
        {
            return Err(invalid());
        }
        let body = Json::object()
            .set("schema", Json::str("myrmeon-spot-capital-link/1"))
            .set(
                "previous",
                Json::str(rt.spot_capital_head.ok_or_else(invalid)?.hex()),
            )
            .set("event", event.to_json())
            .set("receipt", receipt.to_json());
        let pin = Digest::of_json(&body);
        let path = rt
            .config
            .status_file
            .with_extension("placements")
            .join("capital")
            .join(format!("{:020}.json", event.sequence));
        let link = Json::object()
            .set("pin", Json::str(pin.hex()))
            .set("body", body);
        publish(&path, &link)?;
        check_opening(&path, Some(Digest::of_json(&link)))?;
        Ok(pin)
    };
    // A failed write breaks the chain permanently for this writer. The
    // original durable receipt is still returned to the requester.
    rt.spot_capital_head = write().ok();
    if rt.spot_capital_head.is_none() {
        freeze(
            rt,
            "SPOT_CAPITAL_ARCHIVE_FAILED",
            Json::object().set("event_id", Json::str(event.event_id.hex())),
        );
    }
}

fn anchored(rt: &Runtime, body: Json) -> Result<Json> {
    let head = rt
        .spot_capital_head
        .filter(|p| *p != Digest::ZERO)
        .ok_or_else(invalid)?;
    Ok(body.set("capital_head", Json::str(head.hex())))
}

// Take the pre-reservation value in memory. Only a successful admission
// can publish it, before any handoff. A rejected request seals nothing.
pub(super) fn candidate(rt: &Runtime) -> Option<Result<Json>> {
    (enabled(&rt.config) && rt.spot_opening_pin.is_none() && rt.core().orders().next().is_none())
        .then(|| rt.core().controlled_spot_funding(UID))
}

fn check_opening(path: &Path, pin: Option<Digest>) -> Result<()> {
    let pin = pin.ok_or_else(invalid)?;
    if Digest::of_json(&jsonutil::load(path)?) != pin {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn seal(
    rt: &mut Runtime,
    opening: Option<Result<Json>>,
    orders: &[myrmeon_core::event::ApprovedOrderRef],
) {
    if !enabled(&rt.config) {
        return;
    }
    let path = rt
        .config
        .status_file
        .with_extension("placements")
        .join("opening.json");
    let saved = match opening {
        Some(value) => value.and_then(|body| {
            let opening = record("myrmeon-spot-opening-record/1", anchored(rt, body)?);
            publish(&path, &opening)?;
            rt.spot_opening_pin = Some(Digest::of_json(&opening));
            check_opening(&path, rt.spot_opening_pin)
        }),
        None => check_opening(&path, rt.spot_opening_pin),
    };
    // The ACK can arrive after another contract was activated. Hold the
    // pre-send head and the revision of ORDER_INSTALLED for this logical ID.
    let saved = saved.and_then(|()| {
        let head = rt
            .spot_capital_head
            .filter(|v| *v != Digest::ZERO)
            .ok_or_else(invalid)?;
        for order in orders {
            let revision = order.economic_revision;
            let prior = rt
                .spot_admissions
                .entry(order.logical_order_id.0)
                .or_insert((head, revision));
            if *prior != (head, revision) {
                return Err(invalid());
            }
        }
        Ok(())
    });
    if saved.is_err() {
        freeze(rt, "SPOT_OPENING_ARCHIVE_FAILED", Json::object());
    }
}

fn freeze(rt: &mut Runtime, reason: &'static str, evidence: Json) {
    rt.gateway.stop();
    rt.stopped = true;
    rt.send_control = "UNKNOWN_CONTROL";
    let row = rt
        .faults
        .observe("GATEWAY", "VENUE_REPORT", "BLOCKED", reason)
        .set("evidence", evidence);
    write_fault(rt, row);
}

fn retain(rt: &Runtime, report: &VenueReport) -> Result<()> {
    check_opening(
        &rt.config
            .status_file
            .with_extension("placements")
            .join("opening.json"),
        rt.spot_opening_pin,
    )?;
    let mut body = rt.core().controlled_spot_origin(UID, report)?;
    let id = Digest::parse_hex(body.str_field("logical_order")?)?;
    let (head, revision) = rt.spot_admissions.get(&id).ok_or_else(invalid)?;
    let owner = body.get("owner").ok_or_else(invalid)?.clone();
    if owner.str_field("kind")? == "STRATEGY" {
        let proposal = rt.core().controlled_spot_decision(&body)?;
        body = body.set("owner", owner.set("proposal", proposal));
    }
    body = body.set("capital_head", Json::str(head.hex())).set(
        "admission_revision",
        Json::int(i64::try_from(*revision).map_err(|_| invalid())?),
    );
    let path = rt
        .config
        .status_file
        .with_extension("placements")
        .join(format!("{}.json", id.hex()));
    publish(&path, &record("myrmeon-spot-placement-record/1", body))
}

pub(super) fn observed(rt: &mut Runtime, report: &VenueReport) {
    if report.provenance != myrmeon_core::oms::CONTROLLED_SPOT_PLACEMENT || !enabled(&rt.config) {
        return;
    }
    if retain(rt, report).is_err() {
        // A failed local write cannot roll back a real acceptance. Keep the
        // installed report and let the normal Journal path drain it.
        freeze(
            rt,
            "SPOT_PLACEMENT_ARCHIVE_FAILED",
            Json::object().set("report_digest", Json::str(report.report_digest().hex())),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rv1_receipt_publication_never_replaces_a_conflicting_body() {
        let dir = std::env::temp_dir().join(format!(
            "rv1-receipt-{}-{}",
            std::process::id(),
            jsonutil::now_ns()
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("order.json");
        let original = record("test", Json::str("A"));
        publish(&path, &original).unwrap();
        publish(&path, &original).unwrap();
        assert!(publish(&path, &record("test", Json::str("B"))).is_err());
        assert_eq!(jsonutil::load(&path).unwrap(), original);
        let pin = Some(Digest::of_json(&original));
        check_opening(&path, pin).unwrap();
        assert!(check_opening(&path, None).is_err());
        jsonutil::save_durable(&path, &record("test", Json::str("B"))).unwrap();
        assert!(check_opening(&path, pin).is_err());
        assert!(!path.with_extension("pending").exists());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
