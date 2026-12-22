// Round-3 G06/T06: evidence-bound external-gap disposition and delayed own-fill
// recognition on the isolated personal lane.  No sockets, credentials or real
// accounts are used; the account read is the scripted loopback snapshot.
#![cfg(feature = "capital-controlled-fixtures")]
use super::*;
use myrmeon_core::ids::LogicalOrderId;

const WALLET: &str = "0x00000000000000000000000000000000000000aa";

fn personal_sim(tag: &[u8]) -> Sim {
    let inventory = Some((Cash::parse("6").unwrap(), Cash::parse("6").unwrap()));
    let mut sim = Sim::fixture(false, inventory, true);
    sim.rt.config.allocations[0].0 = "desk-tickets".into();
    if let Some(row) = sim.rt.config.inventory.get_mut(0) {
        row.0 = "desk-tickets".into();
    }
    sim.rt.config.execution_authorizations.clear();
    sim.rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true))
            .set("refresh_ms", Json::int(5000))
            .set("valid_ms", Json::int(20000)),
    );
    sim.rt.config.recovery = Some(Json::object());
    sim.rt.config.capital_fixture = Some((Digest::of(tag), sim._scratch.0.clone()));
    sim.rt.config.opening_book = sim.rt.config.desktop_opening();
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&sim.rt.config)).unwrap();
    sim.rt.domains = domains;
    sim.rt.risk_domain = lanes.pop().unwrap();
    assert!(sim.rt.config.has_manual_book());
    sim.rt.gateway.authorize_strategy("desk-tickets");
    sim
}

fn inventory_scope(rt: &Runtime) -> String {
    format!(
        "account-inventory/{}/{}",
        rt.config.risk_domain, rt.config.base
    )
}

fn inventory_gaps(rt: &Runtime) -> Vec<Json> {
    let status = rt.protection.status(rt);
    status
        .get("inventory")
        .and_then(|inventory| inventory.get("gaps"))
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default()
}

fn inventory_rechecking(rt: &Runtime) -> Vec<String> {
    let status = rt.protection.status(rt);
    status
        .get("inventory")
        .and_then(|inventory| inventory.get("rechecking"))
        .and_then(Json::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(Json::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn own_sell_snapshot(
    rt: &Runtime,
    cash: Cash,
    held: Cash,
    wallet_cumulative: &str,
    verified_cumulative: &str,
) -> Snapshot {
    let mut snapshot = cut_snapshot(rt, cash, held);
    snapshot
        .pm_open_order(
            CLAIM,
            "sim-gtc",
            &wallet_claim_row("sim-gtc", "SELL", "6", wallet_cumulative, "0.5"),
        )
        .unwrap();
    snapshot.pm_own_verified.insert(
        (CLAIM.to_owned(), "sim-gtc".to_owned()),
        Some(Cash::parse(verified_cumulative).unwrap()),
    );
    snapshot
}

fn sell_order_and_report(sim: &mut Sim) -> (VenueReport, LogicalOrderId) {
    let ticket = manual_fixture_order(&mut sim.rt, 1, CLAIM, Side::Sell, "6");
    let logical_id = ticket.logical_order_id;
    let report = accept_order(&mut sim.rt, &ticket);
    flush_core_events(&mut sim.rt);
    sim.ack();
    (report, logical_id)
}

fn sale_evidence(asset: &str, gap_digest: &str, quantity: &str, block: u64) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-inventory-attribution/1"))
        .set("kind", Json::str("EXTERNAL_SALE"))
        .set("reference", Json::str("external-sale-fixture-001"))
        .set("asset", Json::str(asset))
        .set("quantity", Json::str(quantity))
        .set("wallet", Json::str(WALLET))
        .set("chain", Json::int(137))
        .set("block_number", Json::int(block as i64))
        .set("block_hash", Json::str(format!("0x{block:064x}")))
        .set("gap_digest", Json::str(gap_digest))
}

fn disposition_request(
    rt: &Runtime,
    asset: &str,
    gap_digest: &str,
    risk_sequence: u64,
    evidence: Json,
) -> Json {
    let evidence_digest = Digest::of_json(&evidence);
    Json::object()
        .set("operation", Json::str("RESOLVE_INVENTORY_GAP"))
        .set("request_id", Json::str("g06-gap-disposition-1"))
        .set("domain", Json::str(rt.config.risk_domain.as_str()))
        .set("account", Json::str(rt.config.account.as_str()))
        .set("asset", Json::str(asset))
        .set("gap_digest", Json::str(gap_digest))
        .set("expected_risk_sequence", Json::int(risk_sequence as i64))
        .set("evidence", evidence)
        .set("evidence_digest", Json::str(evidence_digest.hex()))
}

fn send_disposition(sim: &mut Sim, request: &Json, principal: &str, command: &str) -> Result<Json> {
    let msg = Json::object()
        .set("principal", Json::str(principal))
        .set("command_id", Json::str(command))
        .set("request", request.clone());
    personal::dispatch(&mut sim.rt, &msg)
}

fn with_removed(mut request: Json, key: &str) -> Json {
    if let Json::Object(map) = &mut request {
        map.remove(key);
    }
    request
}

/// G06: an external gap is only released by a permissioned, bound, ACKed
/// disposition plus a fresh clean observation.  No top-up, timeout, bare
/// confirmation or forged identity can erase it, and a replay is idempotent.
#[test]
fn g06_external_gap_disposition_is_evidence_bound_ack_barriered_and_idempotent() {
    let mut sim = personal_sim(b"g06-disposition");
    let base = AssetId::new(&sim.rt.config.base).unwrap();
    let owner = StrategyId::new("desk-tickets").unwrap();
    let scope = inventory_scope(&sim.rt);
    let companion = scope.replacen("account-inventory/", "account-inventory-resolved/", 1);
    let ledger_before = sim.rt.core().ledger().to_state_json();

    let read = CutRead::new(cut_snapshot(
        &sim.rt,
        Cash::parse("10000").unwrap(),
        Cash::parse("4").unwrap(),
    ));
    read.install(&mut sim.rt);
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(sim.rt.core().risk_record(&scope).is_none());
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt)
        .iter()
        .any(|a| a == base.as_str()));
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );

    // Second independent clean cut confirms the true external sale.
    pump_watch(&mut sim.rt, 5_400);
    let active = sim
        .rt
        .core()
        .risk_record(&scope)
        .expect("ACTIVE risk record");
    assert_eq!(
        active.get("value").unwrap().str_field("state"),
        Ok("ACTIVE")
    );
    assert!(sim.rt.journal.durable_prefix() < active.uint_field::<u64>("sequence").unwrap());
    sim.ack();
    pump_watch(&mut sim.rt, 250);
    let gaps = inventory_gaps(&sim.rt);
    assert_eq!(gaps.len(), 1);
    let gap = &gaps[0];
    assert_eq!(gap.str_field("blocked_by"), Ok("NO_ORIGINAL_SELL"));
    let gap_digest = gap.str_field("gap_digest").unwrap().to_owned();
    let risk_sequence = gap.uint_field::<u64>("risk_sequence").unwrap();
    assert_eq!(gap.bool_field("durable"), Ok(true));
    assert_eq!(
        gap.get("disposition").unwrap().bool_field("available"),
        Ok(true)
    );
    assert!(gap
        .get("missing_evidence")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("EXTERNAL_ATTRIBUTION_EVIDENCE")));
    for side in ["SELL", "BUY"] {
        assert_eq!(
            protection::inventory_terms_deny(&sim.rt, &inventory_terms(side)),
            Some("ACCOUNT_INVENTORY_GAP")
        );
    }
    // External activity changed only the observed balance: no strategy fill
    // or PnL was booked by the gap observation.
    assert_eq!(sim.rt.core().ledger().to_state_json(), ledger_before);
    assert_eq!(sim.rt.core().orders().count(), 0);

    let cut_block = read
        .height
        .load(std::sync::atomic::Ordering::Relaxed)
        .saturating_sub(1);
    let valid_evidence = sale_evidence(base.as_str(), &gap_digest, "2", cut_block);
    let valid_request = disposition_request(
        &sim.rt,
        base.as_str(),
        &gap_digest,
        risk_sequence,
        valid_evidence,
    );
    let before = sim.rt.core().seq();
    let mut rejected: Vec<(&str, Json, &str)> = Vec::new();
    rejected.push((
        "domain",
        valid_request
            .clone()
            .set("domain", Json::str("other-domain")),
        "private-operator",
    ));
    rejected.push((
        "account",
        valid_request
            .clone()
            .set("account", Json::str("other-account")),
        "private-operator",
    ));
    rejected.push((
        "asset",
        valid_request.clone().set("asset", Json::str("other-token")),
        "private-operator",
    ));
    rejected.push((
        "stale sequence",
        valid_request.clone().set(
            "expected_risk_sequence",
            Json::int(risk_sequence as i64 - 1),
        ),
        "private-operator",
    ));
    rejected.push((
        "wrong gap digest",
        valid_request
            .clone()
            .set("gap_digest", Json::str("00".repeat(32))),
        "private-operator",
    ));
    rejected.push((
        "missing evidence",
        with_removed(
            with_removed(valid_request.clone(), "evidence"),
            "evidence_digest",
        ),
        "private-operator",
    ));
    rejected.push((
        "wrong evidence digest",
        valid_request
            .clone()
            .set("evidence_digest", Json::str("00".repeat(32))),
        "private-operator",
    ));
    let wrong_quantity = sale_evidence(base.as_str(), &gap_digest, "1", cut_block);
    rejected.push((
        "wrong evidence quantity",
        disposition_request(
            &sim.rt,
            base.as_str(),
            &gap_digest,
            risk_sequence,
            wrong_quantity,
        ),
        "private-operator",
    ));
    let future_cut = sale_evidence(base.as_str(), &gap_digest, "2", cut_block + 1);
    rejected.push((
        "future evidence cut",
        disposition_request(
            &sim.rt,
            base.as_str(),
            &gap_digest,
            risk_sequence,
            future_cut,
        ),
        "private-operator",
    ));
    rejected.push((
        "wrong principal",
        valid_request.clone(),
        "not-private-operator",
    ));
    for (label, request, principal) in rejected {
        let outcome = send_disposition(&mut sim, &request, principal, &"c".repeat(32));
        assert!(outcome.is_err(), "{label} must be rejected: {outcome:?}");
        assert_eq!(sim.rt.core().seq(), before, "{label} wrote an event");
        assert!(sim.rt.core().risk_record(&companion).is_none(), "{label}");
        assert_eq!(inventory_gaps(&sim.rt).len(), 1, "{label} erased the gap");
        assert_eq!(
            protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
            Some("ACCOUNT_INVENTORY_GAP"),
            "{label}"
        );
    }

    // The bound, authorized disposition succeeds and appends exactly one
    // RESOLVED companion.  Before its Journal ACK the ACTIVE veto remains.
    let ok = send_disposition(
        &mut sim,
        &valid_request,
        "private-operator",
        &"a".repeat(32),
    )
    .expect("valid disposition");
    assert_eq!(ok.bool_field("replayed"), Ok(false));
    assert_eq!(ok.str_field("state"), Ok("RESOLVED"));
    assert_eq!(ok.bool_field("durable"), Ok(false));
    let expected_evidence_digest =
        Digest::of_json(&sale_evidence(base.as_str(), &gap_digest, "2", cut_block)).hex();
    assert_eq!(
        ok.str_field("evidence_digest"),
        Ok(expected_evidence_digest.as_str())
    );
    let resolved = sim
        .rt
        .core()
        .risk_record(&companion)
        .expect("RESOLVED companion");
    let resolution = resolved
        .get("value")
        .unwrap()
        .get("resolution")
        .unwrap()
        .clone();
    assert_eq!(resolution.str_field("kind"), Ok("EXTERNAL_ATTRIBUTION"));
    assert_eq!(
        resolution.uint_field::<u64>("expected_sequence").unwrap(),
        risk_sequence
    );
    assert!(sim.rt.journal.durable_prefix() < resolved.uint_field::<u64>("sequence").unwrap());
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_GAP")
    );
    assert_eq!(sim.rt.core().ledger().to_state_json(), ledger_before);
    assert_eq!(sim.rt.core().orders().count(), 0);

    // Duplicate request id is idempotent (even with a fresh control command
    // id) and changing its bound content under the same id conflicts.
    let sequence_after = sim.rt.core().seq();
    let replay = send_disposition(
        &mut sim,
        &valid_request,
        "private-operator",
        &"b".repeat(32),
    )
    .expect("idempotent replay");
    assert_eq!(replay.bool_field("replayed"), Ok(true));
    assert_eq!(sim.rt.core().seq(), sequence_after);
    let changed_evidence = sale_evidence(base.as_str(), &gap_digest, "2", cut_block)
        .set("reference", Json::str("different-reference"));
    let conflict = disposition_request(
        &sim.rt,
        base.as_str(),
        &gap_digest,
        risk_sequence,
        changed_evidence,
    );
    let outcome = send_disposition(&mut sim, &conflict, "private-operator", &"d".repeat(32));
    assert!(
        outcome.is_err(),
        "same request id with changed body must conflict"
    );
    assert_eq!(sim.rt.core().seq(), sequence_after);

    // Restart after ACTIVE but before the RESOLVED ACK: the unacknowledged
    // companion is not durable, so the durable ACTIVE gap is still restored.
    read.install(&mut sim.rt);
    assert_eq!(inventory_gaps(&sim.rt).len(), 1);
    assert!(inventory_rechecking(&sim.rt).is_empty());
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert_eq!(inventory_gaps(&sim.rt).len(), 1);
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_GAP")
    );

    // ACK makes the resolution durable.  The guard moves only to recheck, and
    // even a restart from that durable state is still blocked before any new
    // observation.
    sim.ack();
    // One tick installs the durable disposition. A second poll can already
    // observe a fresh cut and clear the recheck we are about to inspect.
    protection::tick(&mut sim.rt);
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt)
        .iter()
        .any(|a| a == base.as_str()));
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );
    read.install(&mut sim.rt);
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt)
        .iter()
        .any(|a| a == base.as_str()));
    assert!(protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")).is_some());

    // Only a fresh clean observation after that restart clears recheck.
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt).is_empty());
    for side in ["SELL", "BUY"] {
        assert_eq!(
            protection::inventory_terms_deny(&sim.rt, &inventory_terms(side)),
            None
        );
    }
    // The disposition is an ownership-attribution offset only: the ledger is
    // unchanged, no fill/PnL exists, and capacity is capped at the four venue
    // shares.  A six-share sell remains refused by capacity, not by a fake fill.
    assert_eq!(sim.rt.core().ledger().to_state_json(), ledger_before);
    assert_eq!(sim.rt.core().orders().count(), 0);
    assert_eq!(
        crate::account_watch::owned_claim_total(&sim.rt.core(), &base).unwrap(),
        Cash::parse("4").unwrap()
    );
    assert_eq!(
        crate::account_watch::inventory_external_offsets(&sim.rt.core())
            .unwrap()
            .get(&base)
            .copied(),
        Some(Cash::parse("2").unwrap())
    );
    assert_eq!(
        protection::resource_requirement_deny(&sim.rt, &owner, &base, Cash::parse("4").unwrap()),
        None
    );
    assert_eq!(
        protection::resource_requirement_deny(&sim.rt, &owner, &base, Cash::parse("6").unwrap()),
        Some("RESOURCE_BUDGET_INSUFFICIENT")
    );
    // The original ACTIVE record remains as the independent audit predecessor.
    assert_eq!(
        sim.rt
            .core()
            .risk_record(&scope)
            .unwrap()
            .get("value")
            .unwrap()
            .str_field("state"),
        Ok("ACTIVE")
    );
    assert_eq!(
        sim.rt
            .core()
            .risk_record(&companion)
            .unwrap()
            .get("value")
            .unwrap()
            .str_field("state"),
        Ok("RESOLVED")
    );
    let replay_after_release = send_disposition(
        &mut sim,
        &valid_request,
        "private-operator",
        &"e".repeat(32),
    )
    .expect("replay after release");
    assert_eq!(replay_after_release.bool_field("replayed"), Ok(true));
    sim.rt.gateway.shutdown();
}

/// G06 pUSD: an external reduction of the shared quote asset restricts only
/// actions that depend on that quote; an evidence-bound disposition releases it
/// through the same ACK + fresh-observation barrier without inventing a fill.
#[test]
fn g06_external_pusd_gap_restricts_only_quote_dependent_buys_and_releases() {
    let mut sim = personal_sim(b"g06-pusd-gap");
    let quote = AssetId::new(&sim.rt.config.quote).unwrap();
    let base = AssetId::new(&sim.rt.config.base).unwrap();
    let scope = format!(
        "account-inventory/{}/{}",
        sim.rt.config.risk_domain,
        quote.as_str()
    );
    let companion = scope.replacen("account-inventory/", "account-inventory-resolved/", 1);
    let ledger_before = sim.rt.core().ledger().to_state_json();
    let owned_pusd = crate::account_watch::owned_claim_total(&sim.rt.core(), &quote).unwrap();
    let observed_pusd = owned_pusd.checked_sub(Cash::parse("2").unwrap()).unwrap();
    let read = CutRead::new(cut_snapshot(
        &sim.rt,
        observed_pusd,
        Cash::parse("6").unwrap(),
    ));
    read.install(&mut sim.rt);
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(sim.rt.core().risk_record(&scope).is_none());
    // While pUSD is rechecking, a SELL that does not depend on the quote is
    // still usable; a BUY that needs pUSD is not.
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        None
    );
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("BUY")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );
    pump_watch(&mut sim.rt, 5_400);
    sim.ack();
    pump_watch(&mut sim.rt, 250);
    let gaps = inventory_gaps(&sim.rt);
    assert_eq!(gaps.len(), 1);
    let gap = &gaps[0];
    let gap_digest = gap.str_field("gap_digest").unwrap().to_owned();
    let risk_sequence = gap.uint_field::<u64>("risk_sequence").unwrap();
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        None
    );
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("BUY")),
        Some("ACCOUNT_INVENTORY_GAP")
    );
    // Evidence may cite the original finalized shortage cut rather than the
    // internal follow-up confirmation cut; both are bound to the same gap.
    let cut_block = gap
        .get("origin")
        .unwrap()
        .uint_field::<u64>("height")
        .unwrap();
    let evidence = sale_evidence(quote.as_str(), &gap_digest, "2", cut_block);
    let request = disposition_request(
        &sim.rt,
        quote.as_str(),
        &gap_digest,
        risk_sequence,
        evidence,
    );
    let ok = send_disposition(&mut sim, &request, "private-operator", &"f".repeat(32))
        .expect("pUSD disposition");
    assert_eq!(ok.bool_field("durable"), Ok(false));
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("BUY")),
        Some("ACCOUNT_INVENTORY_GAP")
    );
    sim.ack();
    // One tick installs the durable disposition. A second poll can already
    // observe a fresh cut and clear the recheck we are about to inspect.
    protection::tick(&mut sim.rt);
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt)
        .iter()
        .any(|a| a == quote.as_str()));
    read.install(&mut sim.rt);
    assert!(inventory_rechecking(&sim.rt)
        .iter()
        .any(|a| a == quote.as_str()));
    assert!(protection::inventory_terms_deny(&sim.rt, &inventory_terms("BUY")).is_some());
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt).is_empty());
    for side in ["SELL", "BUY"] {
        assert_eq!(
            protection::inventory_terms_deny(&sim.rt, &inventory_terms(side)),
            None
        );
    }
    assert_eq!(sim.rt.core().ledger().to_state_json(), ledger_before);
    assert_eq!(sim.rt.core().orders().count(), 0);
    assert_eq!(
        crate::account_watch::owned_claim_total(&sim.rt.core(), &quote).unwrap(),
        observed_pusd
    );
    assert_eq!(
        crate::account_watch::inventory_external_offsets(&sim.rt.core())
            .unwrap()
            .get(&quote)
            .copied(),
        Some(Cash::parse("2").unwrap())
    );
    assert!(sim.rt.core().risk_record(&companion).is_some());
    sim.rt.gateway.shutdown();
}

/// T06: an own sell that has filled 2 shares but whose OMS booking is delayed
/// must not confirm an external gap from two old / stale cumulative reads.
/// Once the late own fill is booked, the remaining four stay reserved and a
/// fresh clean read clears the pending recheck without any permanent gap.
#[test]
fn t06_delayed_own_fill_with_stale_cumulative_never_confirms_gap_and_books_once() {
    let mut sim = personal_sim(b"t06-delayed-own-fill");
    let base = AssetId::new(&sim.rt.config.base).unwrap();
    let owner = StrategyId::new("desk-tickets").unwrap();
    let quote = AssetId::new(&sim.rt.config.quote).unwrap();
    let scope = inventory_scope(&sim.rt);
    let companion = scope.replacen("account-inventory/", "account-inventory-resolved/", 1);
    let (accepted, logical_id) = sell_order_and_report(&mut sim);
    let order_before = sim.rt.core().order(&logical_id).unwrap().clone();
    assert_eq!(order_before.filled_qty, Cash::ZERO);
    let bal_before = sim
        .rt
        .core()
        .ledger()
        .strategy(&owner)
        .unwrap()
        .assets
        .balance(&base);
    assert_eq!(bal_before.reserved, Cash::parse("6").unwrap());

    // Wallet cumulative says 2, while the independent original-order query is
    // still stale at 0 and the OMS has booked neither: this is not clean.
    let first = own_sell_snapshot(
        &sim.rt,
        Cash::parse("10000").unwrap(),
        Cash::parse("4").unwrap(),
        "2",
        "0",
    );
    let read = CutRead::new(first);
    read.install(&mut sim.rt);
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(sim.rt.core().risk_record(&scope).is_none());
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("BUY")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );

    // A second old cut has the wallet cumulative stale at 0 and the order
    // query at 2.  The two disagree, so two old reads still cannot confirm a
    // durable external gap.
    read.publish(own_sell_snapshot(
        &sim.rt,
        Cash::parse("10000").unwrap(),
        Cash::parse("4").unwrap(),
        "0",
        "2",
    ));
    pump_watch(&mut sim.rt, 5_400);
    assert!(sim.rt.core().risk_record(&scope).is_none());
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );

    // The delayed own fill is booked once at the original cut's finalized
    // receipt block; the remaining four shares stay reserved.
    let native =
        "137:0x00000000000000000000000000000000000000000000000000000000000000bb:0".to_owned();
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::PartiallyFilled,
            qty: Qty::parse("2").unwrap(),
            gross_quote: Some(Cash::parse("1").unwrap()),
            native_trade_id: Some(native.clone()),
            ..accepted.clone()
        },
    );
    flush_core_events(&mut sim.rt);
    sim.ack();
    let order = sim.rt.core().order(&logical_id).unwrap();
    assert_eq!(order.filled_qty, Cash::parse("2").unwrap());
    assert_eq!(order.fills.len(), 1);
    let bal_after = sim
        .rt
        .core()
        .ledger()
        .strategy(&owner)
        .unwrap()
        .assets
        .balance(&base);
    assert_eq!(bal_after.reserved, Cash::parse("4").unwrap());
    assert_eq!(bal_after.total().unwrap(), Cash::parse("4").unwrap());

    let cash = sim.rt.core().ledger().total(&quote).unwrap();
    let mut after = own_sell_snapshot(&sim.rt, cash, Cash::parse("4").unwrap(), "2", "2");
    after.pm_fill_coverage.insert(
        native.clone(),
        crate::account_watch::FillCoverage {
            native_trade_id: native.clone(),
            tx_hash: "0x00000000000000000000000000000000000000000000000000000000000000bb".into(),
            log_index: 0,
            block_number: 100,
            block_hash: format!("0x{:064x}", 100),
            wallet: WALLET.into(),
            chain_id: 137,
            asset_id: "123".into(),
            order_hash: "sim-gtc".into(),
            side: Side::Sell,
            shares: Cash::parse("2").unwrap(),
            gross_quote: Cash::parse("1").unwrap(),
            fee: Cash::ZERO,
            fee_asset: "pUSD".into(),
        },
    );
    read.publish(after);
    pump_watch(&mut sim.rt, 5_400);
    assert!(sim.rt.core().risk_record(&scope).is_none());
    assert!(sim.rt.core().risk_record(&companion).is_none());
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt).is_empty());
    for side in ["SELL", "BUY"] {
        assert_eq!(
            protection::inventory_terms_deny(&sim.rt, &inventory_terms(side)),
            None
        );
    }
    assert_eq!(sim.rt.core().order(&logical_id).unwrap().fills.len(), 1);
    assert_eq!(
        sim.rt.core().order(&logical_id).unwrap().filled_qty,
        Cash::parse("2").unwrap()
    );
    assert_eq!(
        sim.rt
            .core()
            .ledger()
            .strategy(&owner)
            .unwrap()
            .assets
            .balance(&base)
            .reserved,
        Cash::parse("4").unwrap()
    );
    sim.rt.gateway.shutdown();
}

/// G06 restart boundary: ACTIVE is in memory but not yet acknowledged by the
/// Journal.  Rebuilding from the durable prefix must not restore that incident
/// as an unlock; a fresh first read is only a pending/recheck observation.
#[test]
fn g06_restart_after_active_before_ack_requires_fresh_confirmation() {
    let mut sim = personal_sim(b"g06-restart-before-ack");
    let base = AssetId::new(&sim.rt.config.base).unwrap();
    let scope = inventory_scope(&sim.rt);
    let read = CutRead::new(cut_snapshot(
        &sim.rt,
        Cash::parse("10000").unwrap(),
        Cash::parse("4").unwrap(),
    ));
    read.install(&mut sim.rt);
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    pump_watch(&mut sim.rt, 5_400);
    let active = sim
        .rt
        .core()
        .risk_record(&scope)
        .expect("ACTIVE risk record");
    assert_eq!(
        active.get("value").unwrap().str_field("state"),
        Ok("ACTIVE")
    );
    assert!(sim.rt.journal.durable_prefix() < active.uint_field::<u64>("sequence").unwrap());

    // Crash before the Journal ACK.  Only the durable prefix is restored.
    read.install(&mut sim.rt);
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt).is_empty());
    assert!(protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")).is_some());

    // The first fresh observation is pending/recheck, never matched.
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt)
        .iter()
        .any(|a| a == base.as_str()));
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );
    sim.rt.gateway.shutdown();
}

/// G06 restart boundary: the first pending observation has not produced any
/// durable ACTIVE record yet.  A restart must not turn that pending/recheck
/// memory state into an unlock; a fresh read has to restart the confirmation.
#[test]
fn g06_restart_before_active_requires_fresh_confirmation() {
    let mut sim = personal_sim(b"g06-restart-before-active");
    let base = AssetId::new(&sim.rt.config.base).unwrap();
    let scope = inventory_scope(&sim.rt);
    let read = CutRead::new(cut_snapshot(
        &sim.rt,
        Cash::parse("10000").unwrap(),
        Cash::parse("4").unwrap(),
    ));
    read.install(&mut sim.rt);
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(sim.rt.core().risk_record(&scope).is_none());
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt)
        .iter()
        .any(|a| a == base.as_str()));

    // Pending/recheck was only in memory and no ACTIVE risk record exists.
    read.install(&mut sim.rt);
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt).is_empty());
    assert!(protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")).is_some());

    // A fresh observation is pending again, not matched; no unlock occurred.
    protection::tick(&mut sim.rt);
    pump_watch(&mut sim.rt, 400);
    assert!(sim.rt.core().risk_record(&scope).is_none());
    assert!(inventory_gaps(&sim.rt).is_empty());
    assert!(inventory_rechecking(&sim.rt)
        .iter()
        .any(|a| a == base.as_str()));
    assert_eq!(
        protection::inventory_terms_deny(&sim.rt, &inventory_terms("SELL")),
        Some("ACCOUNT_INVENTORY_RECHECK")
    );
    sim.rt.gateway.shutdown();
}
