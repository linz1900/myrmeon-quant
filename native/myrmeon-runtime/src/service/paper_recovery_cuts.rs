//! Process-level fault injection for the disposable prepared PAPER fixture.
//! The normal Service binary has neither the entry point nor the wait sites.
use super::*;
use std::sync::OnceLock;
#[path = "paper_report_pressure.rs"]
pub(super) mod pressure;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Cut {
    Revoke,
    Expiry,
    Receipt,
    ResumeVerification,
    ResumeReceipt,
    ResumeTradeReceipt,
    ResumeFirst,
    SharedInflight,
}

static CUT: OnceLock<Cut> = OnceLock::new();

#[path = "paper_repeated.rs"]
pub(super) mod repeated;

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
#[path = "paper_sibling_pending.rs"]
mod sibling_pending;

#[test]
#[ignore = "requires a disposable prepared PAPER process harness"]
fn run_owner() {
    let name = std::fs::read_to_string("fixture-cut").unwrap();
    if name == "report-pressure" {
        return pressure::run_owner();
    }
    #[cfg(feature = "paper-fee-fixtures")]
    crate::recovery::paper_first_adapter::install();
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    assert!(
        !crate::recovery::paper_settlement::partial::first_marker()
            || crate::recovery::paper_settlement::partial::first_fee()
    );
    lifecycle::overlap::install(&name);
    repeated::install(&name);
    let cut = match name.as_str() {
        other if other.starts_with("shared-restored-3-overlap-") => Cut::SharedInflight,
        "revoke" => Cut::Revoke,
        "expiry" => Cut::Expiry,
        "receipt" => Cut::Receipt,
        "resume-revoke" | "resume-expiry" | "resume-approval" | "resume-owner" => {
            Cut::ResumeVerification
        }
        "resume-receipt" => Cut::ResumeReceipt,
        "resume-trade-receipt" => Cut::ResumeTradeReceipt,
        "resume-first" => Cut::ResumeFirst,
        "shared-inflight" | "shared-restored-2" | "shared-restored-3" => Cut::SharedInflight,
        #[cfg(feature = "paper-fee-fixtures")]
        "shared-restored-4" if Path::new("fixture-pair-watch").is_file() => Cut::SharedInflight,
        #[cfg(feature = "paper-fee-fixtures")]
        "shared-restored-4" | "shared-restored-5"
            if crate::recovery::paper_first_adapter::enabled() =>
        {
            Cut::SharedInflight
        }
        _ => panic!("unknown PAPER recovery cut"),
    };
    let resume = matches!(
        cut,
        Cut::ResumeVerification | Cut::ResumeReceipt | Cut::ResumeTradeReceipt | Cut::ResumeFirst
    );
    let config = if name == "shared-restored-4" {
        "service-4.json"
    } else if name == "shared-restored-5" {
        "service-5.json"
    } else if name == "shared-restored-2" {
        "service-2.json"
    } else if resume
        || name == "shared-restored-3"
        || name.starts_with("shared-restored-3-overlap-")
    {
        "service-3.json"
    } else {
        "service.json"
    };
    let path = Path::new(config).canonicalize().unwrap();
    let cfg = ServiceConfig::load(&path).unwrap();
    assert_eq!(cfg.mode, Mode::Paper);
    assert!(cfg.strategy_management.is_some());
    if resume || cut == Cut::SharedInflight {
        assert!(cfg.single_contract.is_none() && cfg.execution_authorizations.is_empty());
        let recovery = cfg.recovery.as_ref().unwrap();
        assert_eq!(recovery.bool_field("ordinary_paper_restart"), Ok(true));
        if resume {
            assert!(recovery.str_field("account_witness").is_ok());
        } else {
            assert_eq!(cfg.product, Product::Spot);
            assert_eq!(cfg.allocations.len(), 2);
            assert!(cfg.binance.is_none());
            if name != "shared-inflight" {
                assert!(recovery.str_field("account_witness").is_ok());
            }
        }
    } else {
        assert!(cfg.single_contract.is_some());
    }
    assert!(cfg
        .bind
        .parse::<std::net::SocketAddr>()
        .unwrap()
        .ip()
        .is_loopback());
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    sibling_pending::install(&name, &cfg);
    #[cfg(feature = "paper-fee-fixtures")]
    if name == "shared-inflight" && Path::new("fixture-pair-watch").is_file() {
        assert_eq!(cfg.fee_bps.raw(), 0);
        assert!(cfg.venue_addr.parse::<std::net::SocketAddr>().unwrap().ip().is_loopback());
        crate::gateway::paper_capacity::arm_pair();
    }
    #[cfg(feature = "paper-fee-fixtures")]
    if name.starts_with("shared-restored-3-overlap-") && cut == Cut::SharedInflight {
        crate::gateway::paper_capacity::arm();
    }
    #[cfg(feature = "paper-fee-fixtures")]
    if name.starts_with("shared-restored-3-overlap-") && Path::new("fixture-zero-write").is_file() {
        assert!(cut == Cut::SharedInflight && cfg.mode == Mode::Paper && cfg.binance.is_none());
        crate::gateway::PAPER_ZERO_FIRST.store(true, Ordering::Release);
    }
    CUT.set(cut).unwrap();
    crate::cpu_affinity::child_startup(crate::cpu_affinity::Role::Backend, &path).unwrap();
    run(&path).unwrap();
}

// Bound just the wire frame, retaining the original post-charge wallet
// in the ordinary outbox until the fixture kills this process.
#[cfg(feature = "paper-fee-fixtures")]
pub(super) fn first_fee_frame(rt: &Runtime, frame: Json, through: u64) -> Option<(Json, u64)> {
    if !crate::recovery::paper_first_adapter::enabled()
        || rt.journal.epoch() != 2
        || !Path::new("fixture-cut-after-fee").is_file()
    {
        return Some((frame, through));
    }
    let events = frame.get("events").unwrap().as_array().unwrap();
    let first = &events[0];
    let disposition =
        |e: &Json, d: &str| e.get("payload").unwrap().str_field("disposition") == Ok(d);
    if disposition(first, "ACCOUNT_DIFFERENCES") {
        assert_eq!(events.len(), 1);
        return None;
    }
    assert!(disposition(first, "PAPER_QUOTE_FEE_REPORTED_V1"));
    assert_eq!(events.len(), 2);
    assert!(disposition(&events[1], "ACCOUNT_DIFFERENCES"));
    let end = first.uint_field::<u64>("sequence").unwrap();
    assert_eq!(end + 1, through);
    let charge = first.clone();
    Some((frame.set("events", Json::array(vec![charge])), end))
}

// The uninterrupted reference changes neither the Worker nor its authority.
// The parent releases the statement only after observing t4 durably.
#[cfg(feature = "paper-fee-fixtures")]
pub(super) fn continuous_first_fee(runtime: &mut Runtime) -> Result<()> {
    use crate::recovery::paper_first_adapter;
    static POSTED: OnceLock<()> = OnceLock::new();
    if !paper_first_adapter::enabled()
        || POSTED.get().is_some()
        || !Path::new("fixture-post-first-fee").is_file()
    {
        return Ok(());
    }
    assert_eq!(std::fs::read("fixture-cut").unwrap(), b"shared-inflight");
    let core = runtime.core();
    assert_eq!(core.metrics().fills, 4);
    assert_eq!(core.metrics().open_orders, 0);
    assert!(core.has_unresolved_settlement());
    assert_eq!(core.seq(), runtime.journal.durable_prefix());
    assert_eq!(core.pending_event_count(), 0);
    let statement = jsonutil::load(Path::new("fixture-first-statement.json"))?;
    let mono = runtime.authority.now();
    let logical = runtime.visible_time(&mono, None);
    assert_eq!(
        paper_first_adapter::reconcile(runtime.core_mut(), &statement, &logical, &mono)?,
        1
    );
    let events = runtime.core().clone().drain_events();
    assert_eq!(events.len(), 2);
    let id = events[0].order_ref.unwrap();
    assert!(!runtime.core().has_unresolved_settlement());
    runtime.observe_scoped_responsibility(id);
    flush_core_events(runtime);
    POSTED.set(()).unwrap();
    Ok(())
}

// Read actual ledger cells after replay, even when no Worker can be launched.
pub(super) fn with_books(runtime: &Runtime, status: Json) -> Json {
    if CUT.get() != Some(&Cut::SharedInflight) {
        return status;
    }
    let mut books = Json::object();
    for (name, _, _) in &runtime.config.allocations {
        let strategy = StrategyId::new(name).unwrap();
        let book = runtime.core().ledger().strategy(&strategy).unwrap();
        let mut balances = Json::object();
        for asset in [&runtime.config.base, &runtime.config.quote] {
            let balance = book.assets.balance(&AssetId::new(asset).unwrap());
            balances = balances.set(
                asset,
                Json::object()
                    .set("free", Json::str(balance.free.to_canonical()))
                    .set("reserved", Json::str(balance.reserved.to_canonical()))
                    .set("due", Json::str(balance.settlement_due.to_canonical())),
            );
        }
        books = books.set(name, balances);
    }
    status.set("fixture_books", books)
}

fn publish(name: &str, facts: &Json) {
    jsonutil::save(&std::env::current_dir().unwrap().join(name), facts).unwrap();
}

fn wait_for_release() {
    wait_for_file("fixture-release");
}

fn wait_for_file(name: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !Path::new(name).exists() {
        assert!(Instant::now() < deadline, "PAPER fixture release timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

// Alter only the outbound snapshot. Leave the ledger, proposal revision and
// approvals untouched so the account check is the only missing condition.
pub(super) fn first_account(rt: &Runtime, view: Json) -> Json {
    if CUT.get() != Some(&Cut::ResumeFirst)
        || rt.restart_grants.is_empty()
        || !Path::new("fixture-account-change").exists()
    {
        return view;
    }
    assert_eq!(view.str_field("cash_free"), Ok("199"));
    let altered = view.clone().set("cash_free", Json::str("198"));
    if !Path::new("account-changed.json").exists() {
        publish(
            "account-changed.json",
            &Json::object()
                .set("original", view)
                .set("sent", altered.clone()),
        );
    }
    altered
}

// Keep the first cut, revision, account and original book ticket. Change
// only the proposal's trigger namespace and its derived decision digest.
pub(super) fn typed_first(proposal: &DecisionProposal) -> Option<DecisionProposal> {
    if CUT.get() != Some(&Cut::ResumeFirst) || !Path::new("fixture-typed-trigger").is_file() {
        return None;
    }
    let mut changed = proposal.clone();
    changed.trigger_key.schedule_digest = Digest::of(b"myrmeon-typed-source-schedule/1");
    changed.decision_key.trigger_digest = changed.trigger_key.digest();
    assert_eq!(
        proposal.decision_key.trigger_digest,
        proposal.trigger_key.digest()
    );
    assert_ne!(changed.trigger_key.digest(), proposal.trigger_key.digest());
    publish(
        "trigger-changed.json",
        &Json::object()
            .set("cut", Json::str(proposal.cut_ref.digest().hex()))
            .set("original", proposal.trigger_key.canonical())
            .set("changed", changed.trigger_key.canonical()),
    );
    Some(changed)
}

// Pause only this Worker socket before enqueue, preserving its FIFO. The
// owner can still dispatch a second Reader cut through the ordinary writer.
pub(super) fn proposal_ingress(sid: u64, message: &Json) -> Option<Json> {
    if CUT.get() != Some(&Cut::ResumeFirst) || !Path::new("fixture-two-inputs").is_file() {
        return None;
    }
    let proposal = protocol::proposal_from(message).unwrap();
    let evidence = Json::object()
        .set("owner_session", Json::int(sid as i64))
        .set("proposal", proposal.to_json());
    if !Path::new("first-ingress.json").exists() {
        publish("first-ingress.json", &evidence);
        wait_for_file("fixture-release-ingress");
        None
    } else {
        assert!(!Path::new("second-queued.json").exists());
        Some(evidence)
    }
}

pub(super) fn second_queued(evidence: &Json) {
    publish("second-queued.json", evidence);
}

// Hold the real terminal ACK on the test Journal transport thread. The
// Service event loop and the Worker stay live. Do not invent an ACK or
// advance the local durability watermark from the SQL observation.
#[cfg(feature = "paper-fee-fixtures")]
static ZERO_ACK: OnceLock<u64> = OnceLock::new();

#[cfg(feature = "paper-fee-fixtures")]
pub(super) fn hold_zero_ack(append: &Json, reply: &Json) {
    if CUT.get() != Some(&Cut::SharedInflight)
        || reply.str_field("type") != Ok(protocol::JOURNAL_ACK)
        || !Path::new("fixture-zero-ack").is_file()
    {
        return;
    }
    let Some(events) = append.get("events").and_then(Json::as_array) else { return };
    let Some(release) = events.iter().find(|row| {
        row.str_field("type") == Ok("RESERVATION_RELEASED")
            && row.get("payload").is_some_and(|v| v.str_field("reason") == Ok("PROVEN_NOT_SENT"))
    }) else { return };
    let sequence = release.uint_field::<u64>("sequence").unwrap();
    ZERO_ACK.set(sequence).unwrap();
    publish("zero-ack-held.json", release);
    wait_for_file("fixture-release-zero-ack");
}

#[cfg(feature = "paper-fee-fixtures")]
pub(super) fn observed_zero_ack(rt: &Runtime) {
    if let Some(&seq) = ZERO_ACK.get() {
        if rt.journal.durable_prefix() == seq && !Path::new("zero-ack-applied.json").exists() {
            publish("zero-ack-applied.json", &Json::object().set("through", Json::int(seq as i64)));
        }
    }
}

pub(super) fn observe_refusal(sid: u64, proposal: &DecisionProposal, code: &str) {
    #[cfg(feature = "paper-fee-fixtures")]
    if ZERO_ACK.get().is_some() && code == "RESUME_UNSENT_COMMIT_PENDING" {
        publish(
            "zero-ack-refusal.json",
            &Json::object()
                .set("owner_session", Json::int(sid as i64))
                .set("proposal", proposal.to_json())
                .set("code", Json::str(code)),
        );
    }
    if CUT.get() == Some(&Cut::ResumeFirst) && Path::new("fixture-two-inputs").is_file() {
        publish(
            "queued-refused.json",
            &Json::object()
                .set("owner_session", Json::int(sid as i64))
                .set("proposal", proposal.to_json())
                .set("code", Json::str(code)),
        );
    }
}

pub(super) fn deferred_observation(
    generation: u64,
    verified: u64,
    input: u64,
    accepted: u64,
    head: u64,
) {
    if CUT.get() == Some(&Cut::SharedInflight)
        && Path::new("fixture-deferred-observation").is_file()
    {
        publish(
            "deferred-observed.json",
            &Json::object()
                .set("generation", Json::int(generation as i64))
                .set("verified", Json::int(verified as i64))
                .set("input", Json::int(input as i64))
                .set("accepted", Json::int(accepted as i64))
                .set("head", Json::int(head as i64)),
        );
    }
}

pub(super) fn before_first(sid: u64, proposal: &DecisionProposal) {
    if CUT.get() == Some(&Cut::ResumeFirst)
        || CUT.get() == Some(&Cut::SharedInflight)
            && Path::new("fixture-observer-pending").is_file()
    {
        publish(
            "first-held.json",
            &Json::object()
                .set("owner_session", Json::int(sid as i64))
                .set("strategy", Json::str(proposal.strategy_instance.as_str()))
                .set("generation", Json::int(proposal.auth_generation as i64))
                .set("decision_key", Json::str(proposal.decision_key.as_string()))
                .set("payload_digest", Json::str(proposal.payload_digest().hex()))
                .set(
                    "sequence",
                    Json::int(proposal.cut_ref.apply_sequence as i64),
                ),
        );
        wait_for_release();
    }
}

fn partial_pair() -> bool {
    cfg!(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    )) && Path::new("fixture-partial").is_file()
        && Path::new("fixture-pair").is_file()
}

// Only the test owner can defer the first order's executions while
// forwarding both ACKs. Preserve the peer's actual reports in tape order.
pub(super) fn stage_pair(reports: Vec<VenueReport>) -> Vec<VenueReport> {
    if pressure::enabled() {
        return pressure::expand(reports);
    }
    use myrmeon_core::event::VenueReportKind::{Filled, PartiallyFilled};
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let reports = sibling_pending::capture(reports);
    repeated::capture_sibling(&reports);
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    if sibling_pending::reference_sale(&reports) {
        return reports;
    }
    if CUT.get() != Some(&Cut::SharedInflight)
        || !Path::new("fixture-pair").is_file()
        || !Path::new("fixture-arm").is_file()
    {
        return reports;
    }
    static HELD: std::sync::Mutex<Vec<VenueReport>> = std::sync::Mutex::new(Vec::new());
    let mut held = HELD.lock().unwrap();
    let mut ready = Vec::new();
    let partial = partial_pair();
    for report in reports {
        if report.kind != Filled && !(partial && report.kind == PartiallyFilled) {
            ready.push(report);
            continue;
        }
        assert!(!Path::new("fill-pair.json").exists());
        assert!(report.native_trade_id.is_some());
        assert!(held
            .iter()
            .all(|r| r.native_trade_id != report.native_trade_id));
        if partial && held.is_empty() {
            assert_eq!(report.kind, PartiallyFilled);
        } else {
            assert_eq!(report.kind, Filled);
        }
        if let Some(first) = held.first() {
            let same_order = partial && held.len() == 1;
            assert_eq!(first.client_order_id == report.client_order_id, same_order);
            assert_eq!(first.venue_order_id == report.venue_order_id, same_order);
        }
        held.push(report);
        if held.len() == if partial { 3 } else { 2 } {
            publish(
                "fill-pair.json",
                &Json::array(held.iter().map(VenueReport::to_json).collect()),
            );
            #[cfg(all(
                feature = "capital-controlled-fixtures",
                feature = "client-range-fixtures"
            ))]
            sibling_pending::interleave(&mut held);
            // Insert the t2 copy ahead of any still-unposted sibling.
            repeated::insert_copies(&mut held);
            ready.append(&mut held);
        }
    }
    ready
}

// The local simulator has already committed its tape. Hold only the report
// producer, leaving the owner free to service scoped STOP and Journal work.
pub(super) fn before_delivery(report: &VenueReport) {
    use myrmeon_core::event::VenueReportKind::{Filled, PartiallyFilled};
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    if sibling_pending::before_delivery(report) {
        return;
    }
    if CUT.get() != Some(&Cut::SharedInflight)
        || !Path::new("fixture-arm").is_file()
        || Path::new("fixture-pair").is_file() && Path::new("fixture-release").is_file()
    {
        return;
    }
    if partial_pair() {
        // Stop between both executions of the first IOC as well as
        // between orders. The owner remains free to publish its ledger.
        static FIRST_CLIENT: OnceLock<String> = OnceLock::new();
        if repeated::is_copy(report, FIRST_CLIENT.get().is_some()) {
            return;
        }
        match report.kind {
            PartiallyFilled => FIRST_CLIENT.set(report.client_order_id.clone()).unwrap(),
            Filled if FIRST_CLIENT.get() == Some(&report.client_order_id) => {
                assert!(Path::new("fixture-release-one").is_file());
                publish("partial-held.json", &report.to_json());
                wait_for_file("fixture-release-rest");
                return;
            }
            Filled => {}
            _ => return,
        }
    } else if report.kind != Filled {
        return;
    }
    let second = Path::new("fixture-release-one").is_file();
    let marker = if second {
        "second-fill-held.json"
    } else {
        "fill-held.json"
    };
    assert!(
        !Path::new(marker).exists() && (!second || Path::new("fill-pair.json").is_file()),
        "unexpected additional fill"
    );
    publish(
        marker,
        &Json::object()
            .set("client_order_id", Json::str(&report.client_order_id))
            .set("venue_order_id", Json::str(&report.venue_order_id))
            .set(
                "native_trade_id",
                Json::str(report.native_trade_id.as_deref().unwrap()),
            )
            .set("instrument", Json::str(report.instrument.as_str()))
            .set("qty", Json::str(report.qty.to_canonical()))
            .set("price", Json::str(report.price.to_canonical())),
    );
    let deadline = Instant::now() + Duration::from_secs(45);
    while !Path::new("fixture-release").is_file()
        && (second || !Path::new("fixture-release-one").is_file())
    {
        assert!(Instant::now() < deadline, "held fill release timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

fn hold_verification() -> bool {
    matches!(
        CUT.get(),
        Some(Cut::Revoke | Cut::Expiry | Cut::ResumeVerification)
    )
}

// Hold only the verifier thread. The owner still observes STOP or lease expiry.
pub(super) fn after_readback(
    job: &CheckpointVerificationJob,
    outcome: &std::result::Result<Json, String>,
) {
    // Hold only the selected live receipt's readback. Leave the supervisor
    // and proposal loop running with their previous verified watermark.
    #[cfg(feature = "paper-fee-fixtures")]
    if CUT.get() == Some(&Cut::SharedInflight)
        && job.expected.get("catch_up_state_digest").is_none()
        && !Path::new("fixture-release-pending").exists()
        && std::fs::read_to_string("fixture-pending-hold")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .is_some_and(|cursor| job.expected.uint_field::<u64>("accepted_cursor") == Ok(cursor))
    {
        let verified = outcome.as_ref().expect("valid live checkpoint before hold");
        publish(
            "pending-held.json",
            &verified
                .clone()
                .set("owner_session", Json::int(job.owner_session as i64)),
        );
        wait_for_file("fixture-release-pending");
    }
    if hold_verification() && job.expected.get("catch_up_state_digest").is_some() {
        if CUT.get() == Some(&Cut::ResumeVerification) {
            assert!(job.expected.get("paused_account").is_some());
        }
        let verified = outcome
            .as_ref()
            .expect("valid catch-up image before revocation");
        publish(
            "verified-held.json",
            &verified
                .clone()
                .set("owner_session", Json::int(job.owner_session as i64)),
        );
        wait_for_release();
    }
}

pub(super) fn resolved(supervisor: &DurableWorkerSupervisor, reply: &Json) {
    if hold_verification() {
        publish(
            "verification-result.json",
            &Json::object()
                .set(
                    "owner_session",
                    Json::int(supervisor.identity.owner_session as i64),
                )
                .set(
                    "verified_generation",
                    Json::int(supervisor.verified_generation as i64),
                )
                .set("reply", reply.clone()),
        );
    }
}

// This Worker input has entered both history and the suffix. No bytes from
// this frame reach the old Worker. The harness waits for Journal-backed
// placement and confirmed process death before allowing this writer to retire.
pub(super) fn interrupt_receipt(assigned: Option<(u64, u64)>, bytes: &[u8]) -> bool {
    // The ordinary writer has already synchronized the exact numbered bytes.
    // Keep this one refusal out of the socket until the fixture owner dies.
    #[cfg(feature = "paper-fee-fixtures")]
    if CUT.get() == Some(&Cut::SharedInflight)
        && ZERO_ACK.get().is_some()
        && assigned.is_some_and(|(_, cursor)| cursor == 8)
        && Path::new("fixture-postsync").is_file()
    {
        let (owner, cursor) = assigned.unwrap();
        let frame = Json::parse(std::str::from_utf8(bytes).unwrap()).unwrap();
        let receipt = protocol::receipt_from(&frame).unwrap();
        assert_eq!(frame.uint_field::<u64>("worker_input_cursor"), Ok(cursor));
        assert!(receipt.order_refs.is_empty());
        assert!(matches!(receipt.disposition, Disposition::Rejected { code }
            if code == "RESUME_UNSENT_COMMIT_PENDING"));
        publish(
            "postsync-held.json",
            &Json::object()
                .set("owner_session", Json::int(owner as i64))
                .set("digest", Json::str(Digest::of(bytes).hex()))
                .set("frame", frame),
        );
        wait_for_file("fixture-release-postsync");
        return true;
    }
    let order_count = match CUT.get() {
        Some(Cut::Receipt | Cut::ResumeTradeReceipt) => 1,
        Some(Cut::ResumeReceipt) => 0,
        Some(Cut::ResumeFirst) if Path::new("fixture-hold-rejection").is_file() => 0,
        _ => return false,
    };
    let Some((owner, cursor)) = assigned else {
        return false;
    };
    if Path::new("receipt-held.json").exists() {
        return false;
    }
    let frame = Json::parse(std::str::from_utf8(bytes).unwrap()).unwrap();
    if frame.str_field("type") != Ok(protocol::DECISION_RECEIPT) {
        return false;
    }
    let receipt = protocol::receipt_from(&frame).unwrap();
    let rejection = CUT.get() == Some(&Cut::ResumeFirst);
    let expected = if rejection {
        Disposition::Rejected {
            code: "TARGET_POSITION_CHANGED".into(),
        }
    } else {
        Disposition::Accepted
    };
    if receipt.disposition != expected || receipt.order_refs.len() != order_count {
        return false;
    }
    assert_eq!(
        frame.uint_field::<u64>("worker_input_cursor").unwrap(),
        cursor
    );
    publish(
        "receipt-held.json",
        &frame.set("owner_session", Json::int(owner as i64)),
    );
    if rejection {
        // The admission barrier has already been released. The fixture kills
        // the Service while this numbered refusal is still before socket I/O.
        wait_for_file("fixture-release-rejection");
    } else {
        wait_for_release();
    }
    publish("writer-retired.json", &Json::int(owner as i64));
    true
}
