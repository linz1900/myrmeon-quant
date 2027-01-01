//! task-10 requirement 1-4 and 7: real multi-risk-domain execution lanes.
//!
//! One trusted service hosts several independent economic owners, each with its own
//! DomainLedger/sequence/Journal stream. Same real account cannot be split into several
//! ledgers with API-key aliases; independent accounts and independent perpetual margin
//! domains really are independent. Cross-domain behavior has zero coordination when no
//! Parent rule is configured and uses one serial shared owner when rules exist.

use myrmeon_core::coordination::{BehaviorRule, GroupId, RuleKind};
use myrmeon_core::core::{cut_ref, descriptor_for, proposal_for, EconomicCoreConfig};
use myrmeon_core::error::EconError;
use myrmeon_core::event::{
    Action, DecisionProposal, Disposition, VenueReport, VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId,
    Mode, Product, RiskDomainId, ScopeId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::multidomain::{journal_stream_id, CrossDomainRule, DomainRoute, MultiDomain};
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, MonoTime, TimelineId};
use std::collections::BTreeSet;

fn cash(text: &str) -> Cash {
    Cash::parse(text).unwrap()
}

fn asset(name: &str) -> AssetId {
    AssetId::new(name).unwrap()
}

fn strategy(name: &str) -> StrategyId {
    StrategyId::new(name).unwrap()
}

fn risk_domain(name: &str) -> RiskDomainId {
    RiskDomainId::new(name).unwrap()
}

fn config(
    domain_id: &str,
    risk: &str,
    venue: &str,
    account: &str,
    instrument: &str,
    product: Product,
    client_namespace: &str,
) -> EconomicCoreConfig {
    let base = if instrument == "ETHUSDT" { "ETH" } else { "BTC" };
    let descriptor = descriptor_for(
        domain_id,
        risk,
        Mode::Paper,
        venue,
        account,
        instrument,
        product,
        &[base, "USDT"],
    )
    .unwrap();
    EconomicCoreConfig {
        descriptor,
        base: asset(base),
        quote: asset("USDT"),
        fee_bps: Bps(10),
        limits: RiskLimits {
            max_order_notional: cash("100000"),
            min_order_notional: cash("1"),
            max_in_flight_notional: cash("200000"),
            max_open_orders: 16,
            max_position_notional: Cash::ZERO,
            max_account_position_notional: Cash::ZERO,
            price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
        },
        capital: CapitalAuthorization::fixed(cash("100000")),
        client_namespace: client_namespace.into(),
        logical_run: LogicalRunId::new("run-md").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: "risk/1".into(),
    }
}

fn spot(
    domain_id: &str,
    risk: &str,
    account: &str,
    instrument: &str,
    namespace: &str,
) -> EconomicCoreConfig {
    config(
        domain_id,
        risk,
        "sim",
        account,
        instrument,
        Product::Spot,
        namespace,
    )
}

fn perp(
    domain_id: &str,
    risk: &str,
    account: &str,
    instrument: &str,
    namespace: &str,
) -> EconomicCoreConfig {
    config(
        domain_id,
        risk,
        "sim",
        account,
        instrument,
        Product::Perpetual,
        namespace,
    )
}

struct Timeline {
    id: TimelineId,
    logical: LogicalTime,
    mono: MonoTime,
}

fn timeline() -> Timeline {
    let id = TimelineId::new("tl-md").unwrap();
    let clock = AuthorityClockHandle::new("boot-md");
    Timeline {
        logical: LogicalTime::new(id.clone(), 1000),
        mono: clock.now(),
        id,
    }
}

#[allow(clippy::too_many_arguments)]
fn proposal(
    md_clock: &Timeline,
    strategy_name: &str,
    instrument: &str,
    product: Product,
    side: Side,
    price: &str,
    qty: &str,
    occurrence: &str,
    decision_slot: u32,
    predecessor_revision: u64,
) -> DecisionProposal {
    let strategy = strategy(strategy_name);
    let trigger = TriggerKey {
        mode: Mode::Paper,
        logical_run: LogicalRunId::new("run-md").unwrap(),
        scope: ScopeId::new(format!("sim-{instrument}")).unwrap(),
        schedule_digest: Digest::of(b"schedule"),
        channel: ChannelId::new("trade").unwrap(),
        canonical_occurrence_key: occurrence.into(),
    };
    let key = DecisionKey {
        strategy_id: strategy.clone(),
        strategy_version: "1".into(),
        trigger_digest: trigger.digest(),
        predecessor_revision,
        decision_slot: DecisionSlot(decision_slot),
    };
    let cut = cut_ref(
        &format!("sim-{instrument}"),
        decision_slot as u64 + 1,
        &md_clock.id,
    )
    .unwrap();
    proposal_for(
        key,
        trigger,
        cut,
        strategy,
        LogicalRunId::new("run-md").unwrap(),
        1,
        predecessor_revision,
        vec![Action::PlaceIoc {
            venue: VenueId::new("sim").unwrap(),
            instrument: InstrumentId::new(instrument).unwrap(),
            product,
            side,
            price: Price::parse(price).unwrap(),
            qty: Qty::parse(qty).unwrap(),
        }],
    )
}

fn fund(md: &mut MultiDomain, domain: &RiskDomainId) {
    let base = md.core(domain).unwrap().config().base.clone();
    md.install_balance(domain, &asset("USDT"), cash("50000"))
        .unwrap();
    md.install_balance(domain, &base, cash("10")).unwrap();
    if md.core(domain).unwrap().is_perp() {
        md.allocate(domain, &strategy("s1"), &asset("USDT"), cash("5000")).unwrap();
        return;
    }
    let s1 = strategy("s1");
    let s2 = strategy("s2");
    md.allocate(domain, &s1, &asset("USDT"), cash("5000"))
        .unwrap();
    md.allocate(domain, &s2, &asset("USDT"), cash("5000"))
        .unwrap();
    md.allocate_inventory(domain, &s1, &base, cash("2"), cash("200"))
        .unwrap();
    md.allocate_inventory(domain, &s2, &base, cash("2"), cash("220"))
        .unwrap();
}

fn cancel_report(client_order_id: &str, signal: &str) -> VenueReport {
    VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-a").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        venue_order_id: format!("v-{signal}"),
        client_order_id: client_order_id.to_string(),
        native_trade_id: None,
        kind: VenueReportKind::Canceled,
        qty: Qty::ZERO,
        price: Price::parse("100").unwrap(),
        fee: Cash::ZERO,
        fee_asset: asset("USDT"),
        time: LogicalTime::new(TimelineId::new("tl-md").unwrap(), 2000),
        provenance: "sim".into(),
    }
}

#[test]
fn same_real_account_is_one_authoritative_ledger() {
    let clock = timeline();
    let mut md = MultiDomain::new("svc-md", clock.id.clone()).unwrap();
    let spot_a = md
        .install_lane(spot("dom-spot-a", "risk-spot-a", "acct-a", "BTCUSDT", "acct-a.spot"))
        .unwrap();
    // "Isolation" via a different risk-domain id, domain id and client namespace for the
    // same real venue/account/product is refused: one authoritative ledger only.
    let alias = spot("dom-alias", "risk-alias", "acct-a", "BTCUSDT", "acct-a.alias");
    match md.install_lane(alias) {
        Err(EconError::Unsupported(reason)) => {
            assert!(
                reason.contains("one real account"),
                "unexpected rejection detail: {reason}"
            );
        }
        other => panic!("API-key alias isolation must be rejected, got {other:?}"),
    }
    // A different instrument on the same real spot account also shares that one ledger and
    // is therefore refused by this single-descriptor core (no second ledger, no fake split).
    assert!(md
        .install_lane(spot("dom-eth", "risk-eth", "acct-a", "ETHUSDT", "acct-a.eth"))
        .is_err());
    // A perpetual margin domain for the same real account is genuinely independent.
    let perp_a = md
        .install_lane(perp(
            "dom-perp-a",
            "risk-perp-a",
            "acct-a",
            "BTCUSDT-PERP",
            "acct-a.perp",
        ))
        .unwrap();
    // A different real account is genuinely independent.
    let spot_b = md
        .install_lane(spot("dom-spot-b", "risk-spot-b", "acct-b", "BTCUSDT", "acct-b.spot"))
        .unwrap();
    assert_eq!(md.domains().count(), 3);
    assert_ne!(spot_a, perp_a);
    assert_ne!(spot_a, spot_b);
    for domain in [&spot_a, &perp_a, &spot_b] {
        let route: &DomainRoute = md.route_of(domain).unwrap();
        assert_eq!(route.venue.as_str(), "sim");
    }
    assert_eq!(
        md.route_of(&spot_a).unwrap().account.as_str(),
        md.route_of(&perp_a).unwrap().account.as_str()
    );
    assert_ne!(
        md.route_of(&spot_a).unwrap().product,
        md.route_of(&perp_a).unwrap().product
    );

    // Two strategies share the one authoritative spot ledger with per-strategy sub-ledgers.
    fund(&mut md, &spot_a);
    let buy = proposal(
        &clock,
        "s2",
        "BTCUSDT",
        Product::Spot,
        Side::Buy,
        "100",
        "2",
        "trade:acct-a:1",
        0,
        0,
    );
    let admission = md.admit(&spot_a, &buy, &clock.logical, &clock.mono, None).unwrap();
    assert!(admission.installed && admission.should_submit);
    assert_eq!(admission.receipt.order_refs.len(), 1);
    // s1 holds its own inventory and cannot sell s2's purchased base.
    let s1 = strategy("s1");
    let s2 = strategy("s2");
    let book_s2 = md
        .core(&spot_a)
        .unwrap()
        .ledger()
        .strategy(&s2)
        .unwrap()
        .clone();
    let book_s1 = md
        .core(&spot_a)
        .unwrap()
        .ledger()
        .strategy(&s1)
        .unwrap()
        .clone();
    assert_eq!(book_s2.assets.balance(&asset("USDT")).reserved, cash("200.2"));
    assert_eq!(book_s1.assets.balance(&asset("USDT")).reserved, Cash::ZERO);
    let over_sell = proposal(
        &clock,
        "s1",
        "BTCUSDT",
        Product::Spot,
        Side::Sell,
        "100",
        "3",
        "trade:acct-a:2",
        1,
        0,
    );
    let receipt = md.admit(&spot_a, &over_sell, &clock.logical, &clock.mono, None).unwrap();
    assert!(matches!(
        receipt.receipt.disposition,
        Disposition::Rejected { ref code } if code == "INSUFFICIENT_INVENTORY"
    ));
    // The perp margin domain shares the real account but never the spot ledger.
    assert!(md.core(&perp_a).unwrap().ledger().strategies().next().is_none());
}

#[test]
fn lanes_have_independent_ledgers_sequences_and_journal_streams() {
    let clock = timeline();
    let mut md = MultiDomain::new("svc-md", clock.id.clone()).unwrap();
    let a = md
        .install_lane(spot("dom-a", "risk-a", "acct-a", "BTCUSDT", "acct-a"))
        .unwrap();
    let b = md
        .install_lane(spot("dom-b", "risk-b", "acct-b", "BTCUSDT", "acct-b"))
        .unwrap();
    let p = md
        .install_lane(perp("dom-p", "risk-p", "acct-c", "BTCUSDT-PERP", "acct-c"))
        .unwrap();
    for domain in [&a, &b, &p] {
        fund(&mut md, domain);
    }
    let proposal_a = proposal(&clock, "s1", "BTCUSDT", Product::Spot, Side::Buy, "100", "1", "trade:a:1", 0, 0);
    let proposal_b = proposal(&clock, "s1", "BTCUSDT", Product::Spot, Side::Buy, "100", "2", "trade:b:1", 0, 0);
    let proposal_p = proposal(&clock, "s1", "BTCUSDT-PERP", Product::Perpetual, Side::Buy, "100", "1", "trade:p:1", 0, 0);
    md.admit(&a, &proposal_a, &clock.logical, &clock.mono, None)
        .unwrap();
    md.admit(&b, &proposal_b, &clock.logical, &clock.mono, None)
        .unwrap();
    md.admit(&p, &proposal_p, &clock.logical, &clock.mono, None)
        .unwrap();
    // Every lane has its own sequence; no global sequence exists.
    let seq_a = md.lane(&a).unwrap().seq();
    let seq_b = md.lane(&b).unwrap().seq();
    let seq_p = md.lane(&p).unwrap().seq();
    assert!(seq_a > 0 && seq_b > 0 && seq_p > 0);
    assert_eq!(seq_a, seq_b);
    assert_eq!(seq_a, seq_p);
    // Ledgers are independent: each has its own reservation total.
    for domain in [&a, &b, &p] {
        assert_eq!(
            md.core(domain)
                .unwrap()
                .ledger()
                .allocated_reserved(&asset("USDT"))
                .unwrap(),
            md.core(domain)
                .unwrap()
                .ledger()
                .strategy(&strategy("s1"))
                .unwrap()
                .assets
                .balance(&asset("USDT"))
                .reserved
        );
    }
    let batches = md.drain_events();
    assert_eq!(batches.len(), 3);
    let mut seen_domains = BTreeSet::new();
    for batch in &batches {
        assert_eq!(
            batch.journal_stream_id,
            journal_stream_id(&batch.risk_domain)
        );
        assert!(batch
            .events
            .iter()
            .all(|event| event.domain_id == batch.risk_domain));
        // Per-lane sequences are contiguous starting at 1.
        let mut expected = 1;
        for event in &batch.events {
            assert_eq!(event.sequence, expected);
            expected += 1;
        }
        seen_domains.insert(batch.risk_domain.clone());
    }
    assert_eq!(seen_domains, [a.clone(), b.clone(), p.clone()].into_iter().collect());
    assert!(md.drain_events().is_empty());
}

#[test]
fn no_configured_rule_means_zero_coordination() {
    let clock = timeline();
    let mut md = MultiDomain::new("svc-md", clock.id.clone()).unwrap();
    let a = md
        .install_lane(spot("dom-a", "risk-a", "acct-a", "BTCUSDT", "acct-a"))
        .unwrap();
    let p = md
        .install_lane(perp("dom-p", "risk-p", "acct-a", "BTCUSDT-PERP", "acct-a-perp"))
        .unwrap();
    fund(&mut md, &a);
    fund(&mut md, &p);
    md.admit(
        &a,
        &proposal(&clock, "s1", "BTCUSDT", Product::Spot, Side::Buy, "100", "1", "trade:a:1", 0, 0),
        &clock.logical,
        &clock.mono,
        None,
    )
    .unwrap();
    md.admit(
        &p,
        &proposal(&clock, "s1", "BTCUSDT-PERP", Product::Perpetual, Side::Buy, "100", "1", "trade:p:1", 0, 0),
        &clock.logical,
        &clock.mono,
        None,
    )
    .unwrap();
    let report = md.coordination_report();
    assert!(!report.configured);
    assert_eq!(report.rules, 0);
    assert_eq!(report.checks, 0);
    assert_eq!(report.turns, 0);
    assert_eq!(report.occupied_groups, 0);
    assert_eq!(report.wait_ns_total, 0);
    assert!(report.engineering_codes().is_empty());
    let metrics = md.metrics();
    assert_eq!(metrics.routed_decisions, 2);
    assert_eq!(metrics.zero_coordination_decisions, 2);
    assert_eq!(metrics.cross_domain_turns, 0);
    assert_eq!(metrics.coordination_checks, 0);
    assert_eq!(metrics.engineering_retries, 0);
}

fn cross_domain_rule(
    domains: &[&RiskDomainId],
    members: &[&str],
) -> CrossDomainRule {
    CrossDomainRule {
        rule: BehaviorRule {
            release_when_settled:false,
            id: "parent-hedge-exclusive".into(),
            version: 1,
            kind: RuleKind::InFlightExclusive,
            group: GroupId::new("hedge-group").unwrap(),
            scope: ScopeId::new("parent-hedge").unwrap(),
            members: members
                .iter()
                .map(|member| strategy(member))
                .collect::<BTreeSet<_>>(),
            assets: vec![asset("BTC")],
            opportunity: None,
        },
        domains: domains.iter().map(|domain| (*domain).clone()).collect(),
    }
}

#[test]
fn unsent_proof_preserves_cash_fee_and_shared_occupancy_until_verified() {
    use myrmeon_core::core::{local_not_sent_writer_id, LocalNotSentReason};
    use myrmeon_core::event::{SpotFeePolicy, TransportFact, TransportKind};
    use myrmeon_core::ids::SendAttemptId;
    use myrmeon_core::oms::OrderState;

    let clock = timeline();
    let mut md = MultiDomain::new("svc-md", clock.id.clone()).unwrap();
    let mut config = spot("dom-a", "risk-a", "acct-a", "BTCUSDT", "acct-a");
    let fee = asset("BNB");
    config.descriptor.spot_fees = SpotFeePolicy::Third { asset: fee.clone(), max_per_order: cash("0.5") };
    config.descriptor.settlement_assets.push(fee.clone());
    let a = md.install_lane(config).unwrap();
    let p = md.install_lane(perp("dom-p", "risk-p", "acct-a", "BTCUSDT-PERP", "acct-a-perp")).unwrap();
    fund(&mut md, &a);
    md.install_balance(&a, &fee, cash("2")).unwrap();
    md.allocate(&a, &strategy("s1"), &fee, cash("1")).unwrap();
    md.install_cross_domain_rules(vec![cross_domain_rule(&[&a, &p], &["s1", "s2"])]).unwrap();
    let admission = md.admit(
        &a,
        &proposal(&clock, "s1", "BTCUSDT", Product::Spot, Side::Buy, "100", "1", "trade:a:1", 0, 0),
        &clock.logical, &clock.mono, None,
    ).unwrap();
    let order = &admission.receipt.order_refs[0];
    let id = order.logical_order_id;
    let fact = TransportFact {
        writer_id: "sim-gateway".into(), writer_sequence: 1,
        attempt_id: SendAttemptId::derive(id, order.auth_generation, 0),
        logical_order_id: id, kind: TransportKind::ProvenNotSent,
        wire_digest: Digest::of(b"transport-zero-prefix"), clock: clock.mono.clone(), causal_ref: None,
    };
    let reserve = |md: &MultiDomain, asset: &AssetId| {
        md.core(&a).unwrap().ledger().strategy(&strategy("s1")).unwrap().assets.balance(asset).reserved
    };
    // A later grant cannot change which attempt belongs to the installed order.
    let renewed = order.auth_generation + 1;
    md.set_auth_generation(&a, renewed).unwrap();
    let seq = md.core(&a).unwrap().seq();
    let before = md.to_state_json();
    let wrong = SendAttemptId::derive(id, order.auth_generation, 1);
    for bad in [
        TransportFact { attempt_id: wrong, ..fact.clone() },
        TransportFact { attempt_id: SendAttemptId::derive(id, renewed, 0), ..fact.clone() },
        TransportFact { attempt_id: wrong, kind: TransportKind::WriteFailed, ..fact.clone() },
        TransportFact { attempt_id: wrong, kind: TransportKind::StopClosed, ..fact.clone() },
        TransportFact { wire_digest: Digest::ZERO, ..fact.clone() },
        TransportFact { causal_ref: Some(Digest::of(b"other")), ..fact.clone() },
        TransportFact { writer_id: local_not_sent_writer_id(&id),
            wire_digest: LocalNotSentReason::WriterQueueFull.wire_digest(),
            causal_ref: Some(Digest::of(b"untrusted")), ..fact.clone() },
    ] {
        assert!(md.route_transport_fact(&bad, &clock.logical, &clock.mono).is_err());
        assert_eq!(md.core(&a).unwrap().seq(), seq);
        assert_eq!(md.core(&a).unwrap().order(&id).unwrap().state, OrderState::Installed);
        assert_eq!(reserve(&md, &asset("USDT")), cash("100"));
        assert_eq!(reserve(&md, &fee), cash("0.5"));
        assert_eq!(md.coordination_report().occupied_groups, 1);
        assert_eq!(md.to_state_json(), before);
    }

    md.route_transport_fact(&fact, &clock.logical, &clock.mono).unwrap();
    assert_eq!(md.core(&a).unwrap().seq(), seq + 2);
    assert_eq!(reserve(&md, &asset("USDT")), Cash::ZERO);
    assert_eq!(reserve(&md, &fee), Cash::ZERO);
    assert_eq!(md.coordination_report().occupied_groups, 0);
    let after = md.to_state_json();
    md.route_transport_fact(&fact, &clock.logical, &clock.mono).unwrap();
    for invalid in [
        TransportFact { writer_sequence: 2, ..fact.clone() },
        TransportFact { wire_digest: Digest::of(b"changed"), ..fact.clone() },
    ] {
        assert!(md.route_transport_fact(&invalid, &clock.logical, &clock.mono).is_err());
    }
    assert_eq!(md.to_state_json(), after);
}

#[test]
fn parent_rule_uses_one_serial_shared_owner_keeping_ledgers_separate() {
    let clock = timeline();
    let mut md = MultiDomain::new("svc-md", clock.id.clone()).unwrap();
    let a = md
        .install_lane(spot("dom-a", "risk-a", "acct-a", "BTCUSDT", "acct-a"))
        .unwrap();
    let p = md
        .install_lane(perp("dom-p", "risk-p", "acct-a", "BTCUSDT-PERP", "acct-a-perp"))
        .unwrap();
    fund(&mut md, &a);
    md.install_balance(&p, &asset("USDT"), cash("50000")).unwrap();
    md.allocate(&p, &strategy("s2"), &asset("USDT"), cash("5000")).unwrap();
    md.install_cross_domain_rules(vec![cross_domain_rule(&[&a, &p], &["s1", "s2"])])
        .unwrap();
    assert_eq!(md.cross_domain_rules().len(), 1);
    // s1 occupies the shared in-flight group in the spot lane.
    let a_admission = md
        .admit(
            &a,
            &proposal(&clock, "s1", "BTCUSDT", Product::Spot, Side::Buy, "100", "1", "trade:a:1", 0, 0),
            &clock.logical,
            &clock.mono,
            None,
        )
        .unwrap();
    assert!(a_admission.installed && a_admission.should_submit);
    let report = md.coordination_report();
    assert!(report.configured);
    assert_eq!(report.turns, 1);
    assert!(report.checks >= 1);
    assert_eq!(report.occupied_groups, 1);
    // s2 is rejected in the *other* lane by the serial shared owner: a business disposition
    // with no reservation installed there.
    let p_seq_before = md.lane(&p).unwrap().seq();
    let b_rejection = md
        .admit(
            &p,
            &proposal(&clock, "s2", "BTCUSDT-PERP", Product::Perpetual, Side::Buy, "100", "1", "trade:p:1", 0, 0),
            &clock.logical,
            &clock.mono,
            None,
        )
        .unwrap();
    assert!(matches!(
        b_rejection.receipt.disposition,
        Disposition::Rejected { ref code } if code == "BEHAVIOR_CONFLICT"
    ));
    assert!(!b_rejection.installed && !b_rejection.should_submit);
    assert!(md.lane(&p).unwrap().seq() > p_seq_before);
    assert_eq!(
        md.core(&p)
            .unwrap()
            .ledger()
            .strategy(&strategy("s2"))
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        Cash::ZERO
    );
    // The shared owner never reports engineering contention as a business rejection.
    let report = md.coordination_report();
    assert!(report.engineering_codes().is_empty());
    assert_eq!(report.rejection_codes.get("BEHAVIOR_CONFLICT"), Some(&1));
    assert_eq!(report.conflicts, 1);
    assert_eq!(report.turns, 1);
    // Release the spot order; the perp lane then admits the independent intent.
    let client_id = a_admission.receipt.order_refs[0]
        .client_order_id
        .as_str()
        .to_string();
    md.apply_report(&a, &cancel_report(&client_id, "a1"), &clock.logical, &clock.mono)
        .unwrap();
    assert!(!md.core(&a).unwrap().order_by_client_id(&client_id).unwrap().is_open());
    let b_admission = md
        .admit(
            &p,
            &proposal(&clock, "s2", "BTCUSDT-PERP", Product::Perpetual, Side::Buy, "100", "1", "trade:p:2", 1, 0),
            &clock.logical,
            &clock.mono,
            None,
        )
        .unwrap();
    assert!(b_admission.installed && b_admission.should_submit);
    // Separate ledgers: the perp lane reserves its own quote cash, the spot lane's cancel
    // released its spot reservation back into the spot strategy sub-ledger.
    assert_eq!(
        md.core(&p)
            .unwrap()
            .ledger()
            .strategy(&strategy("s2"))
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        b_admission.receipt.order_refs[0].reserved_cash
    );
    assert_eq!(
        md.core(&a)
            .unwrap()
            .ledger()
            .strategy(&strategy("s1"))
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        Cash::ZERO
    );
    assert_eq!(md.coordination_report().turns, 2);
}

#[test]
fn rule_spanning_an_unhosted_domain_is_rejected_as_cross_service() {
    let clock = timeline();
    let mut md = MultiDomain::new("svc-md", clock.id.clone()).unwrap();
    let a = md
        .install_lane(spot("dom-a", "risk-a", "acct-a", "BTCUSDT", "acct-a"))
        .unwrap();
    let remote = risk_domain("risk-remote-service");
    let rule = cross_domain_rule(&[&a, &remote], &["s1", "s2"]);
    match md.install_cross_domain_rules(vec![rule]) {
        Err(EconError::Unsupported(reason)) => {
            assert_eq!(reason, "cross-service coordination");
        }
        other => panic!("cross-service coordination must be rejected explicitly: {other:?}"),
    }
    assert!(md.cross_domain_rules().is_empty());
    assert_eq!(md.coordination_report().rules, 0);
}

#[test]
fn cross_domain_decision_actions_are_rejected_not_transacted() {
    let clock = timeline();
    let mut md = MultiDomain::new("svc-md", clock.id.clone()).unwrap();
    let a = md
        .install_lane(spot("dom-a", "risk-a", "acct-a", "BTCUSDT", "acct-a"))
        .unwrap();
    let b = md
        .install_lane(spot("dom-b", "risk-b", "acct-b", "ETHUSDT", "acct-b"))
        .unwrap();
    fund(&mut md, &a);
    fund(&mut md, &b);
    // One decision cannot install responsibility in two real ledgers: there is no
    // distributed transaction and no solver, so this is rejected explicitly.
    let mut multi = proposal(
        &clock,
        "s1",
        "BTCUSDT",
        Product::Spot,
        Side::Buy,
        "100",
        "1",
        "trade:multi:1",
        0,
        0,
    );
    multi.actions.push(Action::PlaceIoc {
        venue: VenueId::new("sim").unwrap(),
        instrument: InstrumentId::new("ETHUSDT").unwrap(),
        product: Product::Spot,
        side: Side::Buy,
        price: Price::parse("100").unwrap(),
        qty: Qty::parse("1").unwrap(),
    });
    match md.auto_domain(&multi) {
        Err(EconError::Unsupported(reason)) => {
            assert!(
                reason.contains("cross-domain decision actions"),
                "unexpected detail: {reason}"
            );
        }
        other => panic!("cross-domain decision must be rejected: {other:?}"),
    }
    let seq_a = md.lane(&a).unwrap().seq();
    let seq_b = md.lane(&b).unwrap().seq();
    assert!(md
        .admit(&a, &multi, &clock.logical, &clock.mono, None)
        .is_err());
    assert_eq!(md.lane(&a).unwrap().seq(), seq_a);
    assert_eq!(md.lane(&b).unwrap().seq(), seq_b);
    assert!(md.core(&a).unwrap().orders().next().is_none());
    assert!(md.core(&b).unwrap().orders().next().is_none());
}

#[test]
fn deadline_lateness_is_measured_and_reported_separately() {
    let clock = timeline();
    let mut md = MultiDomain::new("svc-md", clock.id.clone()).unwrap();
    let a = md
        .install_lane(spot("dom-a", "risk-a", "acct-a", "BTCUSDT", "acct-a"))
        .unwrap();
    fund(&mut md, &a);
    let mut late = proposal(
        &clock,
        "s1",
        "BTCUSDT",
        Product::Spot,
        Side::Buy,
        "100",
        "1",
        "trade:late:1",
        0,
        0,
    );
    // The original cut deadline already expired; the lateness is reported as a metric,
    // never disguised as an engineering contention/business conflict.
    late.cut_ref.original_deadline_ns = clock.logical.ticks_ns - 1;
    let admission = md.admit(&a, &late, &clock.logical, &clock.mono, None).unwrap();
    assert!(admission.installed);
    let report = md.coordination_report();
    assert_eq!(report.admission_deadline_late_ns_total, 1);
    assert_eq!(report.admission_deadline_late_ns_max, 1);
    assert_eq!(report.engineering_retries, 0);
    assert!(report.engineering_codes().is_empty());
}

#[test]
fn conflicting_lane_envelope_never_installs_an_economic_owner() {
    let timeline = timeline().id;
    let mut original = MultiDomain::new("source", timeline.clone()).unwrap();
    let id = original.install_lane(spot("desk", "risk", "wallet", "BTCUSDT", "a")).unwrap();
    let saved = original.lane(&id).unwrap().to_state_json();
    let mut restored = MultiDomain::new("replacement", timeline).unwrap();
    let before = restored.to_state_json();
    for (field, wrong) in [
        ("account", "other"), ("mode", "BACKTEST"), ("venue", "another"), ("product", "PERP"),
        ("wallet", "other"), ("schema", "future"),
    ] {
        let route = saved.get("route").unwrap().clone().set(field, myrmeon_core::Json::str(wrong));
        let bad = saved.clone().set("route", route);
        assert!(restored.restore_lane(&bad).is_err());
        assert_eq!(restored.to_state_json(), before);
    }
    let bad = saved.clone().set("risk_domain", myrmeon_core::Json::str("other"));
    assert!(restored.restore_lane(&bad).is_err());
    assert_eq!(restored.to_state_json(), before);
    assert_eq!(restored.restore_lane(&saved).unwrap(), id);
    assert_eq!(restored.lane(&id).unwrap().to_state_json(), saved);
}

#[test]
fn snapshot_restores_lanes_identity_guard_and_shared_occupancy() {
    let clock = timeline();
    let mut md = MultiDomain::new("svc-md", clock.id.clone()).unwrap();
    let a = md
        .install_lane(spot("dom-a", "risk-a", "acct-a", "BTCUSDT", "acct-a"))
        .unwrap();
    let p = md
        .install_lane(perp("dom-p", "risk-p", "acct-a", "BTCUSDT-PERP", "acct-a-perp"))
        .unwrap();
    fund(&mut md, &a);
    md.install_balance(&p, &asset("USDT"), cash("50000")).unwrap();
    md.allocate(&p, &strategy("s2"), &asset("USDT"), cash("5000")).unwrap();
    md.install_cross_domain_rules(vec![cross_domain_rule(&[&a, &p], &["s1", "s2"])])
        .unwrap();
    let first = proposal(&clock, "s1", "BTCUSDT", Product::Spot, Side::Buy, "100", "1", "trade:a:1", 0, 0);
    let admission = md.admit(&a, &first, &clock.logical, &clock.mono, None).unwrap();
    let original_refs = admission.receipt.order_refs.clone();
    let snapshot = md.to_state_json();
    let mut restored = MultiDomain::from_state_json(&snapshot).unwrap();
    assert_eq!(restored.domains().count(), 2);
    assert_eq!(restored.cross_domain_rules().len(), 1);
    assert_eq!(
        restored.lane(&a).unwrap().seq(),
        md.lane(&a).unwrap().seq()
    );
    assert_eq!(
        restored.lane(&p).unwrap().seq(),
        md.lane(&p).unwrap().seq()
    );
    // Exact repeat after restart stays the original decision: no new order, no reserve.
    let repeat = restored
        .admit(&a, &first, &clock.logical, &clock.mono, None)
        .unwrap();
    assert!(repeat.duplicate && !repeat.installed && !repeat.should_submit);
    assert_eq!(repeat.receipt.order_refs, original_refs);
    assert_eq!(restored.lane(&a).unwrap().seq(), md.lane(&a).unwrap().seq());
    // The restored consumed-trigger sidecar still blocks a re-hashed decision for the same
    // real trigger occurrence (a new predecessor must not derive a new order).
    let mut rehashed = proposal(&clock, "s1", "BTCUSDT", Product::Spot, Side::Buy, "100", "1", "trade:a:1", 0, 7);
    rehashed.predecessor_revision = 7;
    let blocked = restored
        .admit(&a, &rehashed, &clock.logical, &clock.mono, None)
        .unwrap();
    assert!(!blocked.installed && !blocked.should_submit);
    assert_eq!(blocked.receipt.order_refs, original_refs);
    assert_eq!(
        restored.core(&a).unwrap().metrics().open_orders,
        md.core(&a).unwrap().metrics().open_orders
    );
    // Shared occupancy survived: the other strategy is still excluded in the other lane.
    let rejected = restored
        .admit(
            &p,
            &proposal(&clock, "s2", "BTCUSDT-PERP", Product::Perpetual, Side::Buy, "100", "1", "trade:p:1", 0, 0),
            &clock.logical,
            &clock.mono,
            None,
        )
        .unwrap();
    assert!(matches!(
        rejected.receipt.disposition,
        Disposition::Rejected { ref code } if code == "BEHAVIOR_CONFLICT"
    ));
    // A second real occurrence is genuinely distinct and accepted.
    let second = restored
        .admit(
            &a,
            &proposal(&clock, "s1", "BTCUSDT", Product::Spot, Side::Buy, "100", "1", "trade:a:2", 1, 0),
            &clock.logical,
            &clock.mono,
            None,
        )
        .unwrap();
    assert!(second.installed);
    assert_ne!(
        second.receipt.order_refs[0].logical_order_id,
        original_refs[0].logical_order_id
    );
}
