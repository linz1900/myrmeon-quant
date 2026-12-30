//! R1 I05: real multi-risk-domain routing, independent progress and serial shared owner.
//!
//! These tests drive the service-facing `MultiDomain` API the Trading Service will use:
//!
//! * trusted atomic installation of N real domains (real venue/account/product routing
//!   keys, per-domain authorizations, balances/allocations, rules, perp margin params),
//! * authenticated routing (`AuthenticatedSession` -> domain) that never trusts a
//!   Worker-declared domain and rejects wrong scope/account/strategy/generation,
//! * per-domain sequence/stream/epoch/ledger/capital/auth with independent progress,
//! * report / transport-fact / event-drain routing per stream,
//! * zero coordination without Parent rules and one serial shared owner with separate
//!   ledgers when cross-domain rules exist,
//! * crash/rebuild via the additive multi-domain snapshot, including an UNKNOWN delivery
//!   obligation held across the rebuild.

use myrmeon_core::coordination::{BehaviorRule, GroupId, RuleKind};
use myrmeon_core::core::{
    cut_ref, descriptor_for, proposal_for, AmbiguousDeliveryReason, EconomicCoreConfig,
    LocalNotSentReason,
};
use myrmeon_core::event::{
    Action, ApprovedOrderRef, DecisionProposal, Disposition, TransportFact,
    TransportKind, VenueReport, VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId,
    Mode, Product, RiskDomainId, ScopeId, SendAttemptId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::multidomain::{
    AuthenticatedSession, CrossDomainRule, MultiDomain, StrategyDomainAuthorization,
    TrustedDomainConfig,
};
use myrmeon_core::perp::PerpMarginParams;
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, TimelineId};

const QUOTE: &str = "USDT";
const BASE: &str = "BTC";
const INSTRUMENT: &str = "BTCUSDT";
const PERP_INSTRUMENT: &str = "BTCUSDT-PERP";

fn cash(text: &str) -> Cash {
    Cash::parse(text).unwrap()
}

fn asset(name: &str) -> AssetId {
    AssetId::new(name).unwrap()
}

fn strategy(name: &str) -> StrategyId {
    StrategyId::new(name).unwrap()
}

fn domain_config(
    domain_id: &str,
    risk_domain: &str,
    account: &str,
    instrument: &str,
    product: Product,
) -> EconomicCoreConfig {
    let descriptor = descriptor_for(
        domain_id,
        risk_domain,
        Mode::Paper,
        "sim",
        account,
        instrument,
        product,
        &[BASE, QUOTE],
    )
    .unwrap();
    EconomicCoreConfig {
        descriptor,
        base: asset(BASE),
        quote: asset(QUOTE),
        fee_bps: Bps(10),
        limits: RiskLimits {
            max_order_notional: cash("100000"),
            min_order_notional: cash("1"),
            max_in_flight_notional: cash("200000"),
            max_open_orders: 64,
            max_position_notional: Cash::ZERO,
            max_account_position_notional: Cash::ZERO,
            price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
        },
        capital: CapitalAuthorization::fixed(cash("100000")),
        client_namespace: format!("{risk_domain}.run"),
        logical_run: LogicalRunId::new("r1-i05-run").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 60_000_000_000,
        risk_contract_version: "risk/1".into(),
    }
}

struct Fixture {
    multi: MultiDomain,
    timeline: TimelineId,
    clock: AuthorityClockHandle,
    /// Same real account spot domain shared by strategies A and B.
    domain_ab: RiskDomainId,
    /// Independent spot account C.
    domain_c: RiskDomainId,
    /// Independent perpetual margin domain D.
    domain_d: RiskDomainId,
    a: StrategyId,
    b: StrategyId,
    c: StrategyId,
    d: StrategyId,
    next_slot: u32,
}

impl Fixture {
    fn new() -> Fixture {
        let timeline = TimelineId::new("tl-r1-i05").unwrap();
        let mut multi = MultiDomain::new("myrmeon-trading-service-r1-i05", timeline.clone()).unwrap();
        let a = strategy("strategy-a");
        let b = strategy("strategy-b");
        let c = strategy("strategy-c");
        let d = strategy("strategy-d");
        let ab = TrustedDomainConfig::new(domain_config(
            "dom-ab",
            "risk-ab",
            "acct-shared",
            INSTRUMENT,
            Product::Spot,
        ))
        .with_authorization(StrategyDomainAuthorization::full(a.clone()))
        .with_authorization(StrategyDomainAuthorization::full(b.clone()))
        .with_balance(asset(QUOTE), cash("10000"))
        .with_balance(asset(BASE), cash("5"))
        .with_allocation(a.clone(), asset(QUOTE), cash("60"))
        .with_allocation(b.clone(), asset(QUOTE), cash("5000"))
        .with_inventory(a.clone(), asset(BASE), cash("1"), cash("100"))
        .with_inventory(b.clone(), asset(BASE), cash("1"), cash("100"));
        let spot_c = TrustedDomainConfig::new(domain_config(
            "dom-c",
            "risk-c",
            "acct-c",
            INSTRUMENT,
            Product::Spot,
        ))
        .with_authorization(StrategyDomainAuthorization::full(c.clone()))
        .with_balance(asset(QUOTE), cash("5000"))
        .with_balance(asset(BASE), cash("2"))
        .with_allocation(c.clone(), asset(QUOTE), cash("3000"))
        .with_allocation(c.clone(), asset(BASE), cash("1"));
        let perp_d = TrustedDomainConfig::new(domain_config(
            "dom-d",
            "risk-d",
            "acct-d",
            PERP_INSTRUMENT,
            Product::Perpetual,
        ))
        .with_authorization(StrategyDomainAuthorization::full(d.clone()))
        .with_balance(asset(QUOTE), cash("8000"))
        .with_allocation(d.clone(), asset(QUOTE), cash("4000"))
        .with_perp_params(PerpMarginParams::new(Bps(1_000), Bps(500)).unwrap());
        let domains = multi
            .install_trusted_domains(vec![ab, spot_c, perp_d], Vec::new())
            .unwrap();
        assert_eq!(domains.len(), 3);
        let clock = AuthorityClockHandle::new("boot-r1-i05");
        Fixture {
            multi,
            timeline,
            clock,
            domain_ab: domains[0].clone(),
            domain_c: domains[1].clone(),
            domain_d: domains[2].clone(),
            a,
            b,
            c,
            d,
            next_slot: 0,
        }
    }

    fn logical(&self) -> LogicalTime {
        LogicalTime::new(self.timeline.clone(), 1_000)
    }

    fn session(&self, strategy: &StrategyId, account: &str) -> AuthenticatedSession {
        AuthenticatedSession::new(
            strategy.clone(),
            format!("sess-{}", strategy.as_str()),
            AccountId::new(account).unwrap(),
            1,
        )
        .unwrap()
    }

    fn proposal_for(
        &mut self,
        strategy: StrategyId,
        instrument: &str,
        product: Product,
        side: Side,
        price: &str,
        qty: &str,
        auth_generation: u64,
    ) -> DecisionProposal {
        let slot = self.next_slot;
        self.next_slot += 1;
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new(
                self.multi
                    .lane(&self.domain_ab)
                    .expect("lane")
                    .core()
                    .config()
                    .logical_run
                    .as_str(),
            )
            .unwrap(),
            scope: ScopeId::new(format!("sim-{instrument}")).unwrap(),
            schedule_digest: Digest::of(b"r1-i05-schedule"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        let decision_key = DecisionKey {
            strategy_id: strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        let cut = cut_ref(&format!("sim-{instrument}"), slot as u64 + 1, &self.timeline).unwrap();
        proposal_for(
            decision_key,
            trigger,
            cut,
            strategy.clone(),
            LogicalRunId::new("r1-i05-run").unwrap(),
            auth_generation,
            0,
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

    fn admit_spot(
        &mut self,
        domain: &RiskDomainId,
        strategy: &StrategyId,
        price: &str,
        qty: &str,
    ) -> myrmeon_core::event::DecisionReceipt {
        let proposal = self.proposal_for(
            strategy.clone(),
            INSTRUMENT,
            Product::Spot,
            Side::Buy,
            price,
            qty,
            1,
        );
        self.multi
            .admit(domain, &proposal, &self.logical(), &self.clock.now(), Some(Price::parse(price).unwrap()))
            .map(|admission| admission.receipt)
            .unwrap()
    }

    fn adopt(&mut self, domain: &RiskDomainId, strategy: &StrategyId) -> ApprovedOrderRef {
        let receipt = self.admit_spot(domain, strategy, "100", "0.1");
        assert_eq!(receipt.disposition, Disposition::Accepted);
        receipt.order_refs[0].clone()
    }

    fn cancel_report(&self, order: &ApprovedOrderRef, account: &str, instrument: &str) -> VenueReport {
        VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("sim").unwrap(),
            account: AccountId::new(account).unwrap(),
            instrument: InstrumentId::new(instrument).unwrap(),
            venue_order_id: format!("v-{}", order.client_order_id.as_str()),
            client_order_id: order.client_order_id.as_str().to_string(),
            native_trade_id: None,
            kind: VenueReportKind::Canceled,
            qty: Qty::ZERO,
            price: Price::parse("100").unwrap(),
            fee: Cash::ZERO,
            fee_asset: asset(QUOTE),
            time: self.logical(),
            provenance: "sim".into(),
        }
    }
}

fn parent_rule(domains: &[RiskDomainId], members: &[StrategyId]) -> CrossDomainRule {
    CrossDomainRule {
        rule: BehaviorRule {
            release_when_settled:false,
            id: "parent-btc-in-flight".into(),
            version: 1,
            kind: RuleKind::InFlightExclusive,
            group: GroupId::new("parent-btc").unwrap(),
            scope: ScopeId::new(format!("sim-{INSTRUMENT}")).unwrap(),
            members: members.iter().cloned().collect(),
            assets: vec![asset(BASE)],
            opportunity: None,
        },
        domains: domains.iter().cloned().collect(),
    }
}

// ---------------------------------------------------------------------------------------
// 1. Trusted installation is real, unique per real-account route and atomic.
// ---------------------------------------------------------------------------------------

#[test]
fn trusted_install_sets_up_real_routes_and_is_atomic() {
    let fixture = Fixture::new();
    assert_eq!(fixture.multi.domains().count(), 3);
    let progress = fixture.multi.lane_progress();
    assert_eq!(progress.len(), 3);
    assert_eq!(
        progress[&fixture.domain_ab].journal_stream_id,
        format!("domain:{}", fixture.domain_ab)
    );
    assert_eq!(progress[&fixture.domain_ab].route.account.as_str(), "acct-shared");
    assert_eq!(progress[&fixture.domain_c].route.account.as_str(), "acct-c");
    assert_eq!(progress[&fixture.domain_d].route.product, Product::Perpetual);
    assert_eq!(
        fixture
            .multi
            .authorized_strategies(&fixture.domain_ab),
        vec![fixture.a.clone(), fixture.b.clone()]
    );
    // Opening balances/allocations were installed through the real ledger path.
    let ab_balance = fixture
        .multi
        .lane(&fixture.domain_ab)
        .unwrap()
        .core()
        .ledger()
        .strategy(&fixture.a)
        .unwrap()
        .assets
        .balance(&asset(QUOTE));
    assert_eq!(ab_balance.free.to_canonical(), "60");

    // A second domain for the same real venue/account/product route is refused: one real
    // account has exactly one authoritative ledger (an API-key/risk-domain alias is not
    // isolation).
    let duplicate = TrustedDomainConfig::new(domain_config(
        "dom-ab-alias",
        "risk-ab-alias",
        "acct-shared",
        INSTRUMENT,
        Product::Spot,
    ));
    let mut multi = fixture.multi;
    let error = multi
        .install_trusted_domains(vec![duplicate], Vec::new())
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "unsupported: two economic domains for one real account ledger"
    );
    assert_eq!(multi.domains().count(), 3, "atomic: no partial domain installed");

    // A batch whose second domain is invalid installs nothing at all.
    let good = TrustedDomainConfig::new(domain_config(
        "dom-e",
        "risk-e",
        "acct-e",
        INSTRUMENT,
        Product::Spot,
    ));
    let bad = TrustedDomainConfig::new(domain_config(
        "dom-d-alias",
        "risk-d-alias",
        "acct-d",
        PERP_INSTRUMENT,
        Product::Perpetual,
    ));
    let error = multi
        .install_trusted_domains(vec![good, bad], Vec::new())
        .unwrap_err();
    assert!(error.to_string().contains("one real account ledger"));
    assert_eq!(multi.domains().count(), 3, "atomic batch: no partial install");
}

// ---------------------------------------------------------------------------------------
// 2. Authenticated routing: wrong strategy/account/venue/product/generation rejected;
//    a Worker-declared domain is never accepted (no domain-api call without auth scope).
// ---------------------------------------------------------------------------------------

#[test]
fn authenticated_routing_rejects_wrong_worker_claims() {
    let mut fixture = Fixture::new();
    let session_a = fixture.session(&fixture.a.clone(), "acct-shared");
    let session_c = fixture.session(&fixture.c.clone(), "acct-c");
    let session_d = fixture.session(&fixture.d.clone(), "acct-d");

    let proposal_a = fixture.proposal_for(fixture.a.clone(), INSTRUMENT, Product::Spot, Side::Buy, "100", "0.1", 1);
    assert_eq!(
        fixture.multi.route_authenticated(&session_a, &proposal_a).unwrap(),
        fixture.domain_ab
    );
    let proposal_c = fixture.proposal_for(fixture.c.clone(), INSTRUMENT, Product::Spot, Side::Buy, "100", "0.1", 1);
    assert_eq!(
        fixture.multi.route_authenticated(&session_c, &proposal_c).unwrap(),
        fixture.domain_c
    );
    let proposal_d = fixture.proposal_for(
        fixture.d.clone(),
        PERP_INSTRUMENT,
        Product::Perpetual,
        Side::Buy,
        "100",
        "0.1",
        1,
    );
    assert_eq!(
        fixture.multi.route_authenticated(&session_d, &proposal_d).unwrap(),
        fixture.domain_d
    );

    // Authenticated strategy identity mismatch (a Worker cannot speak for another strategy).
    assert!(fixture
        .multi
        .route_authenticated(&session_a, &proposal_c)
        .is_err());
    // Real account mismatch: strategy A is only authorized in the acct-shared domain.
    let wrong_account = AuthenticatedSession::new(
        fixture.a.clone(),
        "sess-forged",
        AccountId::new("acct-c").unwrap(),
        1,
    )
    .unwrap();
    assert!(fixture
        .multi
        .route_authenticated(&wrong_account, &proposal_a)
        .is_err());
    // Venue/scope mismatch: the proposal's own actions must belong to the authorized lane.
    let mut wrong_instrument = proposal_a.clone();
    wrong_instrument.actions = vec![Action::PlaceIoc {
        venue: VenueId::new("sim").unwrap(),
        instrument: InstrumentId::new(PERP_INSTRUMENT).unwrap(),
        product: Product::Spot,
        side: Side::Buy,
        price: Price::parse("100").unwrap(),
        qty: Qty::parse("0.1").unwrap(),
    }];
    assert!(fixture
        .multi
        .route_authenticated(&session_a, &wrong_instrument)
        .is_err());
    let mut wrong_venue = proposal_a.clone();
    wrong_venue.actions = vec![Action::PlaceIoc {
        venue: VenueId::new("elsewhere").unwrap(),
        instrument: InstrumentId::new(INSTRUMENT).unwrap(),
        product: Product::Spot,
        side: Side::Buy,
        price: Price::parse("100").unwrap(),
        qty: Qty::parse("0.1").unwrap(),
    }];
    assert!(fixture
        .multi
        .route_authenticated(&session_a, &wrong_venue)
        .is_err());
    // Stale authorization generation is rejected on both session and proposal sides.
    let stale_session = AuthenticatedSession::new(
        fixture.a.clone(),
        "sess-stale",
        AccountId::new("acct-shared").unwrap(),
        2,
    )
    .unwrap();
    assert!(fixture
        .multi
        .route_authenticated(&stale_session, &proposal_a)
        .is_err());
    let mut stale_proposal = proposal_a.clone();
    stale_proposal.auth_generation = 2;
    assert!(fixture
        .multi
        .route_authenticated(&session_a, &stale_proposal)
        .is_err());

    // Admit-goes-through-authenticated-routing: no caller-declared domain.
    let receipt = fixture
        .multi
        .admit_authenticated(
            &session_c,
            &proposal_c,
            &fixture.logical(),
            &fixture.clock.now(),
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    assert_eq!(receipt.risk_domain, fixture.domain_c);
    assert_eq!(receipt.admission.disposition(), &Disposition::Accepted);
    assert_eq!(
        fixture.multi.metrics().authenticated_routed_decisions,
        1
    );
}

#[test]
fn ambiguous_authenticated_route_is_rejected_not_guessed() {
    // Two independent domains on the same real account (different products) both authorize
    // strategy A. A decision with no domain-bearing action cannot pick one, and the API
    // must say so instead of using a Worker hint.
    let timeline = TimelineId::new("tl-r1-i05-ambiguous").unwrap();
    let mut multi = MultiDomain::new("myrmeon-trading-service-r1-i05-amb", timeline).unwrap();
    let a = strategy("strategy-a");
    let spot = TrustedDomainConfig::new(domain_config(
        "dom-spot",
        "risk-spot",
        "acct-shared",
        INSTRUMENT,
        Product::Spot,
    ))
    .with_authorization(StrategyDomainAuthorization::full(a.clone()))
    .with_balance(asset(QUOTE), cash("1000"))
    .with_allocation(a.clone(), asset(QUOTE), cash("1000"));
    let perp = TrustedDomainConfig::new(domain_config(
        "dom-perp",
        "risk-perp",
        "acct-shared",
        PERP_INSTRUMENT,
        Product::Perpetual,
    ))
    .with_authorization(StrategyDomainAuthorization::full(a.clone()))
    .with_balance(asset(QUOTE), cash("1000"))
    .with_allocation(a.clone(), asset(QUOTE), cash("1000"))
    .with_perp_params(PerpMarginParams::new(Bps(1_000), Bps(500)).unwrap());
    multi
        .install_trusted_domains(vec![spot, perp], Vec::new())
        .unwrap();
    let session = AuthenticatedSession::new(
        a.clone(),
        "sess-a",
        AccountId::new("acct-shared").unwrap(),
        1,
    )
    .unwrap();
    let trigger = TriggerKey {
        mode: Mode::Paper,
        logical_run: LogicalRunId::new("r1-i05-run").unwrap(),
        scope: ScopeId::new("sim-BTCUSDT").unwrap(),
        schedule_digest: Digest::of(b"sched"),
        channel: ChannelId::new("trade").unwrap(),
        canonical_occurrence_key: "trade:0".into(),
    };
    let decision_key = DecisionKey {
        strategy_id: a.clone(),
        strategy_version: "1".into(),
        trigger_digest: trigger.digest(),
        predecessor_revision: 0,
        decision_slot: DecisionSlot(0),
    };
    let no_action = proposal_for(
        decision_key,
        trigger,
        cut_ref("sim-BTCUSDT", 1, &TimelineId::new("tl-r1-i05-ambiguous").unwrap()).unwrap(),
        a,
        LogicalRunId::new("r1-i05-run").unwrap(),
        1,
        0,
        vec![Action::NoOrder],
    );
    let error = multi.route_authenticated(&session, &no_action).unwrap_err();
    assert!(
        error.to_string().contains("ambiguous"),
        "expected an explicit ambiguity rejection, got {error}"
    );
}

// ---------------------------------------------------------------------------------------
// 3. Same-account A/B + independent Spot C + independent Perp D: separate ledgers and
//    independent per-domain progress; reports/facts/events route to the owning stream.
// ---------------------------------------------------------------------------------------

#[test]
fn same_account_ab_and_independent_spot_perp_domains_progress_independently() {
    let mut fixture = Fixture::new();
    let logical = fixture.logical();
    // A and B drive the same real account ledger; both are legal independent orders.
    let a_order = fixture.adopt(&fixture.domain_ab.clone(), &fixture.a.clone());
    let b_order = fixture.adopt(&fixture.domain_ab.clone(), &fixture.b.clone());
    assert!(a_order.client_order_id.as_str() != b_order.client_order_id.as_str());
    // C is an independent real account; D an independent perpetual margin domain.
    let c_order = fixture.adopt(&fixture.domain_c.clone(), &fixture.c.clone());
    let d_proposal = fixture.proposal_for(
        fixture.d.clone(),
        PERP_INSTRUMENT,
        Product::Perpetual,
        Side::Buy,
        "100",
        "1",
        1,
    );
    let session_d = fixture.session(&fixture.d.clone(), "acct-d");
    let d_admission = fixture
        .multi
        .admit_authenticated_perp(
            &session_d,
            &d_proposal,
            &logical,
            &fixture.clock.now(),
            Some(Price::parse("100").unwrap()),
            &[],
        )
        .unwrap();
    assert_eq!(d_admission.risk_domain, fixture.domain_d);
    let d_order = d_admission.admission.receipt.order_refs[0].clone();

    // Independent sequences: each lane advanced only by its own turns.
    let progress = fixture.multi.lane_progress();
    assert!(progress[&fixture.domain_ab].seq > 0);
    assert!(progress[&fixture.domain_c].seq > 0);
    assert!(progress[&fixture.domain_d].seq > 0);
    assert_ne!(
        progress[&fixture.domain_ab].seq, progress[&fixture.domain_c].seq,
        "there is no global economic sequence"
    );
    let c_seq_before = progress[&fixture.domain_c].seq;
    let ab_revision_before = progress[&fixture.domain_ab].financial_revision;

    // A failed slow/faulty turn in D must not hold or advance C's economic turn.
    let bad_fact = TransportFact {
        writer_id: "gw-d".into(),
        writer_sequence: 0,
        attempt_id: SendAttemptId::derive(d_order.logical_order_id, 1, 0),
        logical_order_id: d_order.logical_order_id,
        kind: TransportKind::WriterStarted,
        wire_digest: Digest::of(b"writer-start"),
        clock: fixture.clock.now(),
        causal_ref: None,
    };
    // Prime D with a real writer-start then inject a sequence regression (faulty turn).
    let start = TransportFact {
        writer_sequence: 1,
        ..bad_fact.clone()
    };
    assert_eq!(
        fixture
            .multi
            .route_transport_fact(&start, &logical, &fixture.clock.now())
            .unwrap(),
        fixture.domain_d
    );
    assert!(fixture
        .multi
        .route_transport_fact(&bad_fact, &logical, &fixture.clock.now())
        .is_err());
    let progress_after_fault = fixture.multi.lane_progress();
    assert_eq!(progress_after_fault[&fixture.domain_c].seq, c_seq_before);
    assert_eq!(
        progress_after_fault[&fixture.domain_ab].financial_revision,
        ab_revision_before
    );
    // C keeps making economic progress after D's faulty turn.
    let c_second = fixture.admit_spot(&fixture.domain_c.clone(), &fixture.c.clone(), "100", "0.2");
    assert_eq!(c_second.disposition, Disposition::Accepted);
    assert!(
        fixture
            .multi
            .lane_progress()
            .get(&fixture.domain_c)
            .unwrap()
            .seq
            > c_seq_before
    );

    // Report routing: the owning lane is resolved from the order identity, and an explicit
    // wrong-domain apply is refused.
    let report_a = fixture.cancel_report(&a_order, "acct-shared", INSTRUMENT);
    assert_eq!(
        fixture.multi.domain_for_report(&report_a).unwrap(),
        fixture.domain_ab
    );
    assert!(fixture
        .multi
        .apply_report(&fixture.domain_d.clone(), &report_a, &logical, &fixture.clock.now())
        .is_err());
    assert_eq!(
        fixture
            .multi
            .route_report(&report_a, &logical, &fixture.clock.now())
            .unwrap(),
        fixture.domain_ab
    );
    assert_eq!(
        fixture
            .multi
            .domain_for_client_order(a_order.client_order_id.as_str())
            .unwrap(),
        &fixture.domain_ab
    );
    assert_eq!(
        fixture
            .multi
            .domain_for_client_order(c_order.client_order_id.as_str())
            .unwrap(),
        &fixture.domain_c
    );

    // Event drain keeps one durable stream per domain and never merges them.
    let batches = fixture.multi.drain_events();
    assert!(batches.len() >= 3);
    for batch in &batches {
        assert_eq!(
            batch.journal_stream_id,
            format!("domain:{}", batch.risk_domain)
        );
        assert!(batch.events.iter().all(|event| event.domain_id == batch.risk_domain));
    }
}

#[test]
fn a_exhaustion_does_not_use_b_funds_and_unknown_obligation_is_lane_scoped() {
    let mut fixture = Fixture::new();
    // A has 60 USDT; each 20-notional order reserves 20.02 (notional + fee), so two fit and
    // the third must be limited by A's own authorization only.
    let first = fixture.admit_spot(&fixture.domain_ab.clone(), &fixture.a.clone(), "100", "0.2");
    assert_eq!(first.disposition, Disposition::Accepted);
    let second = fixture.admit_spot(&fixture.domain_ab.clone(), &fixture.a.clone(), "100", "0.2");
    assert_eq!(second.disposition, Disposition::Accepted);
    let third = fixture.admit_spot(&fixture.domain_ab.clone(), &fixture.a.clone(), "100", "0.2");
    assert!(
        matches!(third.disposition, Disposition::Rejected { .. } | Disposition::Conflict { .. }),
        "A must be limited by its own authorization, got {:?}",
        third.disposition
    );
    // B still has its own authorization on the same real account and can trade.
    let b = fixture.admit_spot(&fixture.domain_ab.clone(), &fixture.b.clone(), "100", "0.3");
    assert_eq!(b.disposition, Disposition::Accepted);
    // A's consumed obligation is visible only in A's strategy book.
    let a_free = fixture
        .multi
        .lane(&fixture.domain_ab)
        .unwrap()
        .core()
        .ledger()
        .strategy(&fixture.a)
        .unwrap()
        .assets
        .balance(&asset(QUOTE));
    let b_free = fixture
        .multi
        .lane(&fixture.domain_ab)
        .unwrap()
        .core()
        .ledger()
        .strategy(&fixture.b)
        .unwrap()
        .assets
        .balance(&asset(QUOTE));
    assert!(a_free.free < cash("20"), "A's authorization is exhausted");
    assert!(b_free.free.is_positive());

    // An ambiguous delivery obligation is held inside its owning lane only.
    let a_order = first.order_refs[0].clone();
    let held = fixture
        .multi
        .hold_unknown_obligation(
            &fixture.domain_ab.clone(),
            &a_order.logical_order_id,
            AmbiguousDeliveryReason::OutcomeFactMissing,
            &Json::object().set("detail", Json::str("writer fact missing")),
            &fixture.logical(),
            &fixture.clock.now(),
        )
        .unwrap();
    assert!(held.reservation_held);
    let ambiguous = fixture.multi.unsubmitted_orders(&fixture.domain_ab).unwrap();
    assert!(
        ambiguous
            .iter()
            .any(|view| view.order_id == a_order.logical_order_id),
        "the held order must stay in the restart-ambiguous set"
    );
    assert!(
        fixture
            .multi
            .unsubmitted_orders(&fixture.domain_c)
            .unwrap()
            .is_empty()
    );
    // Resolution with a trusted locally-not-sent proof releases exactly that lane.
    let receipt = fixture
        .multi
        .install_local_not_sent(
            &fixture.domain_ab.clone(),
            &a_order.logical_order_id,
            LocalNotSentReason::WriterQueueFull,
            &Json::object().set("detail", Json::str("queue full")),
            &fixture.logical(),
            &fixture.clock.now(),
        )
        .unwrap();
    assert!(receipt.released.is_positive());
    assert!(fixture
        .multi
        .unsubmitted_orders(&fixture.domain_ab)
        .unwrap()
        .iter()
        .all(|view| view.order_id != a_order.logical_order_id));
}

// ---------------------------------------------------------------------------------------
// 4. No Parent rule: zero coordination. Parent rule: one serial owner, separate ledgers,
//    atomic rule install, no partial reservation, business conflict (not BUSY).
// ---------------------------------------------------------------------------------------

#[test]
fn no_parent_rule_means_zero_coordination() {
    let mut fixture = Fixture::new();
    for _ in 0..3 {
        fixture.adopt(&fixture.domain_ab.clone(), &fixture.a.clone());
    }
    fixture.adopt(&fixture.domain_c.clone(), &fixture.c.clone());
    let metrics = fixture.multi.metrics();
    let report = fixture.multi.coordination_report();
    assert!(!report.configured);
    assert_eq!(report.rules, 0);
    assert_eq!(report.checks, 0);
    assert_eq!(report.turns, 0);
    assert_eq!(report.conflicts, 0);
    assert!(report.engineering_codes().is_empty());
    assert_eq!(
        metrics.zero_coordination_decisions,
        metrics.routed_decisions,
        "every admission with no rule must be zero-coordination"
    );
    assert_eq!(metrics.coordination_checks, 0);
    assert_eq!(metrics.cross_domain_turns, 0);
}

#[test]
fn parent_rule_uses_serial_owner_with_separate_ledgers_and_no_partial_reservation() {
    let timeline = TimelineId::new("tl-r1-i05-parent").unwrap();
    let mut multi = MultiDomain::new("myrmeon-trading-service-r1-i05-parent", timeline.clone()).unwrap();
    let a = strategy("strategy-a");
    let c = strategy("strategy-c");
    let d = strategy("strategy-d");
    let ab = TrustedDomainConfig::new(domain_config(
        "dom-ab",
        "risk-ab",
        "acct-shared",
        INSTRUMENT,
        Product::Spot,
    ))
    .with_authorization(StrategyDomainAuthorization::full(a.clone()))
    .with_balance(asset(QUOTE), cash("10000"))
    .with_allocation(a.clone(), asset(QUOTE), cash("5000"));
    let spot_c = TrustedDomainConfig::new(domain_config(
        "dom-c",
        "risk-c",
        "acct-c",
        INSTRUMENT,
        Product::Spot,
    ))
    .with_authorization(StrategyDomainAuthorization::full(c.clone()))
    .with_balance(asset(QUOTE), cash("10000"))
    .with_allocation(c.clone(), asset(QUOTE), cash("5000"));
    let perp_d = TrustedDomainConfig::new(domain_config(
        "dom-d",
        "risk-d",
        "acct-d",
        PERP_INSTRUMENT,
        Product::Perpetual,
    ))
    .with_authorization(StrategyDomainAuthorization::full(d.clone()))
    .with_balance(asset(QUOTE), cash("10000"))
    .with_allocation(d.clone(), asset(QUOTE), cash("5000"))
    .with_perp_params(PerpMarginParams::new(Bps(1_000), Bps(500)).unwrap());
    // A rule referencing an unhosted domain must be rejected at install (no cross-service
    // coordination), and the whole batch must be atomic.
    let unhosted = parent_rule(
        &[
            RiskDomainId::new("risk-ab").unwrap(),
            RiskDomainId::new("risk-remote").unwrap(),
        ],
        &[a.clone(), c.clone()],
    );
    let reject = multi.install_trusted_domains(
        vec![ab.clone(), spot_c.clone(), perp_d.clone()],
        vec![unhosted],
    );
    assert!(matches!(
        reject.unwrap_err(),
        myrmeon_core::EconError::Unsupported("cross-service coordination")
    ));
    assert_eq!(multi.domains().count(), 0, "atomic install: nothing half-installed");

    let domains = multi
        .install_trusted_domains(
            vec![ab, spot_c, perp_d],
            vec![parent_rule(
                &[
                    RiskDomainId::new("risk-ab").unwrap(),
                    RiskDomainId::new("risk-c").unwrap(),
                ],
                &[a.clone(), c.clone()],
            )],
        )
        .unwrap();
    let domain_ab = domains[0].clone();
    let domain_c = domains[1].clone();
    let domain_d = domains[2].clone();
    let clock = AuthorityClockHandle::new("boot-r1-i05-parent");
    let logical = LogicalTime::new(timeline.clone(), 1_000);
    let make = |strategy: &StrategyId, slot: u32, instrument: &str, product: Product| {
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new("r1-i05-run").unwrap(),
            scope: ScopeId::new(format!("sim-{instrument}")).unwrap(),
            schedule_digest: Digest::of(b"r1-i05-parent"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        let decision_key = DecisionKey {
            strategy_id: strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        proposal_for(
            decision_key,
            trigger,
            cut_ref(&format!("sim-{instrument}"), slot as u64 + 1, &timeline).unwrap(),
            strategy.clone(),
            LogicalRunId::new("r1-i05-run").unwrap(),
            1,
            0,
            vec![Action::PlaceIoc {
                venue: VenueId::new("sim").unwrap(),
                instrument: InstrumentId::new(instrument).unwrap(),
                product,
                side: Side::Buy,
                price: Price::parse("100").unwrap(),
                qty: Qty::parse("1").unwrap(),
            }],
        )
    };

    // A's order occupies the shared in-flight group; A's own ledger holds the reservation.
    let a_proposal = make(&a, 0, INSTRUMENT, Product::Spot);
    let a_admission = multi
        .admit(&domain_ab, &a_proposal, &logical, &clock.now(), Some(Price::parse("100").unwrap()))
        .unwrap();
    assert_eq!(a_admission.disposition(), &Disposition::Accepted);
    let metrics = multi.metrics();
    assert_eq!(metrics.cross_domain_turns, 1);
    assert_eq!(metrics.coordination_checks, 1);
    let ab_reserved = multi
        .lane(&domain_ab)
        .unwrap()
        .core()
        .ledger()
        .strategy(&a)
        .unwrap()
        .assets
        .balance(&asset(QUOTE))
        .reserved;
    assert!(ab_reserved.is_positive());

    // C's order in the independent domain is a business conflict, resolved by the single
    // serial owner *before* any C ledger mutation: no partial reservation, C's stream still
    // records the named rejection.
    let c_proposal = make(&c, 1, INSTRUMENT, Product::Spot);
    let c_receipt = multi
        .admit(&domain_c, &c_proposal, &logical, &clock.now(), Some(Price::parse("100").unwrap()))
        .unwrap();
    assert!(matches!(
        c_receipt.disposition(),
        Disposition::Rejected { ref code } if code == "BEHAVIOR_CONFLICT"
    ));
    assert!(!c_receipt.installed);
    let c_reserved = multi
        .lane(&domain_c)
        .unwrap()
        .core()
        .ledger()
        .strategy(&c)
        .unwrap()
        .assets
        .balance(&asset(QUOTE))
        .reserved;
    assert_eq!(c_reserved, Cash::ZERO, "no partial reservation on conflict");
    assert!(multi.lane(&domain_c).unwrap().seq() > 0);
    let metrics = multi.metrics();
    assert_eq!(metrics.cross_domain_turns, 1, "only the successful turn commits");
    assert_eq!(metrics.coordination_conflicts, 1);
    assert!(metrics.engineering_retries == 0);
    assert!(multi.coordination_report().engineering_codes().is_empty());

    // D is unrelated to the shared rule and keeps progressing.
    let d_proposal = make(&d, 2, PERP_INSTRUMENT, Product::Perpetual);
    let d_admission = multi
        .admit_perp(&domain_d, &d_proposal, &logical, &clock.now(), Some(Price::parse("100").unwrap()), &[])
        .unwrap();
    assert_eq!(d_admission.disposition(), &Disposition::Accepted);

    // Rule update that would orphan live occupancy is refused (management safety).
    assert!(multi
        .install_cross_domain_rules(Vec::new())
        .is_err());
    assert_eq!(multi.cross_domain_rules().len(), 1);

    // Releasing the order releases the shared occupancy; C can then take the group.
    let cancel = VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-shared").unwrap(),
        instrument: InstrumentId::new(INSTRUMENT).unwrap(),
        venue_order_id: format!("v-{}", a_admission.receipt.order_refs[0].client_order_id.as_str()),
        client_order_id: a_admission.receipt.order_refs[0].client_order_id.as_str().to_string(),
        native_trade_id: None,
        kind: VenueReportKind::Canceled,
        qty: Qty::ZERO,
        price: Price::parse("100").unwrap(),
        fee: Cash::ZERO,
        fee_asset: asset(QUOTE),
        time: logical.clone(),
        provenance: "sim".into(),
    };
    assert_eq!(
        multi
            .route_report(&cancel, &logical, &clock.now())
            .unwrap(),
        domain_ab
    );
    let c_retry = make(&c, 3, INSTRUMENT, Product::Spot);
    let c_receipt = multi
        .admit(&domain_c, &c_retry, &logical, &clock.now(), Some(Price::parse("100").unwrap()))
        .unwrap();
    assert_eq!(c_receipt.disposition(), &Disposition::Accepted);
}

// ---------------------------------------------------------------------------------------
// 5. Crash/rebuild: lanes, rules, authorizations and an UNKNOWN obligation survive.
// ---------------------------------------------------------------------------------------

#[test]
fn snapshot_rebuild_preserves_domains_rules_auth_and_unknown_obligation() {
    let mut fixture = Fixture::new();
    let logical = fixture.logical();
    // A real order in AB and one in C, both admitted through the real ledgers.
    let a_order = fixture.adopt(&fixture.domain_ab.clone(), &fixture.a.clone());
    fixture.adopt(&fixture.domain_c.clone(), &fixture.c.clone());
    // An ambiguous delivery obligation (accepted, no writer claim) is held in AB.
    fixture
        .multi
        .hold_unknown_obligation(
            &fixture.domain_ab.clone(),
            &a_order.logical_order_id,
            AmbiguousDeliveryReason::WriterVanishedInFlight,
            &Json::object().set("detail", Json::str("crash after accept")),
            &logical,
            &fixture.clock.now(),
        )
        .unwrap();
    let before = fixture.multi.lane_progress();
    let snapshot = fixture.multi.to_state_json();

    let mut restored = MultiDomain::from_state_json(&snapshot).unwrap();
    let after = restored.lane_progress();
    assert_eq!(before.len(), after.len());
    for (domain, lane) in &before {
        assert_eq!(lane.seq, after[domain].seq);
        assert_eq!(lane.financial_revision, after[domain].financial_revision);
        assert_eq!(lane.journal_stream_id, after[domain].journal_stream_id);
        assert_eq!(lane.route, after[domain].route);
        assert_eq!(lane.auth_generation, after[domain].auth_generation);
    }
    // Authorizations and routing survive the rebuild.
    let session_a = fixture.session(&fixture.a.clone(), "acct-shared");
    let proposal = fixture.proposal_for(fixture.a.clone(), INSTRUMENT, Product::Spot, Side::Buy, "100", "0.1", 1);
    assert_eq!(
        restored.route_authenticated(&session_a, &proposal).unwrap(),
        fixture.domain_ab
    );
    assert!(restored.authorized_strategies(&fixture.domain_d).contains(&fixture.d));
    // The UNKNOWN delivery obligation is still held (not released, not resent).
    let ambiguous = restored.unsubmitted_orders(&fixture.domain_ab).unwrap();
    assert_eq!(ambiguous.len(), 1);
    assert_eq!(ambiguous[0].order_id, a_order.logical_order_id);
    // A late verifiable fill resolves it once after the rebuild.
    let fill = VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-shared").unwrap(),
        instrument: InstrumentId::new(INSTRUMENT).unwrap(),
        venue_order_id: "v-after-rebuild".into(),
        client_order_id: a_order.client_order_id.as_str().to_string(),
        native_trade_id: Some("native-after-rebuild".into()),
        kind: VenueReportKind::PartiallyFilled,
        qty: Qty::parse("0.1").unwrap(),
        price: Price::parse("100").unwrap(),
        fee: cash("0.01"),
        fee_asset: asset(QUOTE),
        time: logical.clone(),
        provenance: "sim".into(),
    };
    assert_eq!(
        restored
            .route_report(&fill, &logical, &fixture.clock.now())
            .unwrap(),
        fixture.domain_ab
    );
    let entry = restored
        .lane(&fixture.domain_ab)
        .unwrap()
        .core()
        .order(&a_order.logical_order_id)
        .unwrap();
    assert_eq!(entry.filled_qty.to_canonical(), "0.1");
    // Rebuilding again after the fill reproduces the same semantic state.
    let snapshot2 = restored.to_state_json();
    let restored2 = MultiDomain::from_state_json(&snapshot2).unwrap();
    assert_eq!(
        restored2
            .lane(&fixture.domain_ab)
            .unwrap()
            .core()
            .semantic_digest(),
        restored
            .lane(&fixture.domain_ab)
            .unwrap()
            .core()
            .semantic_digest()
    );
}

#[test]
fn actual_spot_flat_releases_only_settled_position_across_domains() {
    let mut f=Fixture::new();
    let (a,c,ab,dc)=(f.a.clone(),f.c.clone(),f.domain_ab.clone(),f.domain_c.clone());
    let mut rule=parent_rule(&[ab.clone(),dc.clone()],&[a.clone(),c.clone()]);
    rule.rule.kind=RuleKind::PositionExclusive;
    f.multi.install_cross_domain_rules(vec![rule]).unwrap();
    let buy=f.adopt(&ab,&a);
    let mut report=f.cancel_report(&buy,"acct-shared",INSTRUMENT);
    report.kind=VenueReportKind::Filled;
    report.native_trade_id=Some("buy-fill".into());report.qty=Qty::parse("0.1").unwrap();
    f.multi.route_report(&report,&f.logical(),&f.clock.now()).unwrap();
    assert!(matches!(f.admit_spot(&dc,&c,"100","0.1").disposition,Disposition::Rejected{ref code} if code=="BEHAVIOR_CONFLICT"));
    // A owns its opening 1 BTC and the newly acquired 0.1 BTC.
    let p=f.proposal_for(a.clone(),INSTRUMENT,Product::Spot,Side::Sell,"100","1.1",1);
    let sale=f.multi.admit(&ab,&p,&f.logical(),&f.clock.now(),Some(Price::parse("100").unwrap())).unwrap();
    let sell=&sale.receipt.order_refs[0];
    let mut r=f.cancel_report(sell,"acct-shared",INSTRUMENT);
    r.kind=VenueReportKind::PartiallyFilled;
    r.native_trade_id=Some("sell-1".into());r.qty=Qty::parse("0.8").unwrap();
    f.multi.route_report(&r,&f.logical(),&f.clock.now()).unwrap();
    assert!(matches!(f.admit_spot(&dc,&c,"100","0.1").disposition,Disposition::Rejected{ref code} if code=="BEHAVIOR_CONFLICT"));
    // Recover a partly sold position and complete with a late final fill.
    f.multi=MultiDomain::from_state_json(&f.multi.to_state_json()).unwrap();
    r.kind=VenueReportKind::Filled;r.native_trade_id=Some("sell-2".into());r.qty=Qty::parse("0.3").unwrap();
    f.multi.route_report(&r,&f.logical(),&f.clock.now()).unwrap();
    f.multi.route_report(&r,&f.logical(),&f.clock.now()).unwrap();
    assert!(f.multi.core(&ab).unwrap().ledger().strategy(&a).unwrap().lot_qty(&asset(BASE)).unwrap().is_zero());
    assert_eq!(f.admit_spot(&dc,&c,"100","0.1").disposition,Disposition::Accepted);
}

#[test]
fn opportunity_uses_shared_occurrence_and_only_parent_selected_release() {
    fn enter(f:&mut Fixture,domain:&RiskDomainId,strategy:&StrategyId)->myrmeon_core::event::DecisionReceipt {
        let mut p=f.proposal_for(strategy.clone(),INSTRUMENT,Product::Spot,Side::Buy,"100","0.1",1);
        p.trigger_key.canonical_occurrence_key="auction-42".into();
        p.decision_key.trigger_digest=p.trigger_key.digest();
        f.multi.admit(domain,&p,&f.logical(),&f.clock.now(),Some(Price::parse("100").unwrap())).unwrap().receipt
    }
    for release in [false,true] {
        let mut f=Fixture::new();
        let (a,c,ab,dc)=(f.a.clone(),f.c.clone(),f.domain_ab.clone(),f.domain_c.clone());
        let mut rule=parent_rule(&[ab.clone(),dc.clone()],&[a.clone(),c.clone()]);
        rule.rule.kind=RuleKind::OpportunityExclusive;
        rule.rule.opportunity=Some("auction-42".into());
        rule.rule.release_when_settled=release;
        f.multi.install_cross_domain_rules(vec![rule]).unwrap();
        let first=enter(&mut f,&ab,&a).order_refs[0].clone();
        let second=enter(&mut f,&ab,&a).order_refs[0].clone();
        let no=|r:myrmeon_core::event::DecisionReceipt|assert!(matches!(r.disposition,Disposition::Rejected{ref code} if code=="BEHAVIOR_CONFLICT"));
        no(enter(&mut f,&dc,&c));
        let cancel=f.cancel_report(&first,"acct-shared",INSTRUMENT);
        f.multi.route_report(&cancel,&f.logical(),&f.clock.now()).unwrap();
        no(enter(&mut f,&dc,&c));
        let mut unknown=f.cancel_report(&second,"acct-shared",INSTRUMENT);
        unknown.kind=VenueReportKind::Unknown;
        f.multi.route_report(&unknown,&f.logical(),&f.clock.now()).unwrap();
        f.multi=MultiDomain::from_state_json(&f.multi.to_state_json()).unwrap();
        no(enter(&mut f,&dc,&c));
        let mut term=f.cancel_report(&second,"acct-shared",INSTRUMENT);
        term.qty=Qty::parse("0.1").unwrap();
        f.multi.route_report(&term,&f.logical(),&f.clock.now()).unwrap();
        no(enter(&mut f,&dc,&c));
        let mut fill=term.clone();
        fill.kind=VenueReportKind::Filled;
        fill.native_trade_id=Some("auction-trade".into());
        f.multi.route_report(&fill,&f.logical(),&f.clock.now()).unwrap();
        f.multi=MultiDomain::from_state_json(&f.multi.to_state_json()).unwrap();
        let result=enter(&mut f,&dc,&c);
        if release {assert_eq!(result.disposition,Disposition::Accepted);} else {no(result);}
    }
}

#[test]
fn terminal_then_unsettled_late_fill_restores_parent_responsibility() {
    let mut f = Fixture::new();
    let (a, c, ab, dc) = (f.a.clone(), f.c.clone(), f.domain_ab.clone(), f.domain_c.clone());
    f.multi.install_cross_domain_rules(vec![parent_rule(&[ab.clone(), dc.clone()], &[a.clone(), c.clone()])]).unwrap();
    let order = f.admit_spot(&ab, &a, "100","0.1").order_refs[0].clone();
    let canceled = f.cancel_report(&order, "acct-shared", INSTRUMENT);
    f.multi.route_report(&canceled, &f.logical(), &f.clock.now()).unwrap();
    let second = f.admit_spot(&dc, &c, "100","0.1").order_refs[0].clone();

    let mut late = canceled.clone();
    late.kind = VenueReportKind::Filled;
    late.native_trade_id = Some("unsettled-late".into());
    late.qty = Qty::parse("0.1").unwrap();
    late.fee = Cash::from_raw(i128::MAX);
    assert!(f.multi.route_report(&late, &f.logical(), &f.clock.now()).is_err());
    assert!(f.multi.core(&ab).unwrap().order_obligation_open(f.multi.core(&ab).unwrap().order(&order.logical_order_id).unwrap()));
    let second_cancel = f.cancel_report(&second, "acct-c", INSTRUMENT);
    f.multi.route_report(&second_cancel, &f.logical(), &f.clock.now()).unwrap();
    for _ in 0..2 {
        let result = f.admit_spot(&dc, &c, "100","0.1");
        assert!(matches!(result.disposition, Disposition::Rejected{ref code} if code=="BEHAVIOR_CONFLICT"));
        f.multi=MultiDomain::from_state_json(&f.multi.to_state_json()).unwrap();
    }
}

// Two independently tracked Spot orders can settle in one report callback.
// Check the actual shared in-flight rule as well as the owning lane's balances.
#[test]
fn reverse_payments_release_both_shared_orders_only_after_fifo_settlement() {
    use myrmeon_core::core::ReportOutcome;
    let mut f = Fixture::new();
    let mut multi = MultiDomain::new("fifo-owner", f.timeline.clone()).unwrap();
    let lane = |name: &str, strategy: &StrategyId| {
        let mut config = domain_config(name, name, name, INSTRUMENT, Product::Spot);
        config.descriptor.mode = Mode::Live;
        config.descriptor.venue = VenueId::new("binance").unwrap();
        TrustedDomainConfig::new(config)
            .with_authorization(StrategyDomainAuthorization::full(strategy.clone()))
            .with_balance(asset(QUOTE), cash("500"))
            .with_allocation(strategy.clone(), asset(QUOTE), cash("500"))
    };
    let domains = multi.install_trusted_domains(vec![lane("first", &f.a), lane("second", &f.c)], vec![]).unwrap();
    multi.install_cross_domain_rules(vec![parent_rule(&domains, &[f.a.clone(), f.c.clone()])]).unwrap();
    let (a, c) = (f.a.clone(), f.c.clone());
    let logical = f.logical();
    let clock = f.clock.clone();
    let enter = |f: &mut Fixture, multi: &mut MultiDomain, domain: usize, owner: &StrategyId| {
        let mut p = f.proposal_for(owner.clone(), INSTRUMENT, Product::Spot, Side::Buy, "100", "0.1", 1);
        p.trigger_key.mode = Mode::Live;
        p.decision_key.trigger_digest = p.trigger_key.digest();
        let Action::PlaceIoc { venue, .. } = &mut p.actions[0] else { unreachable!() };
        *venue = VenueId::new("binance").unwrap();
        multi.admit(&domains[domain], &p, &f.logical(), &f.clock.now(), Some(Price::parse("100").unwrap())).unwrap().receipt
    };
    let mut reports = Vec::new();
    for slot in 1..=2 {
        let receipt = enter(&mut f, &mut multi, 0, &a);
        assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
        let order = &receipt.order_refs[0];
        multi.route_transport_fact(&TransportFact {
            writer_id: "fifo".into(), writer_sequence: slot,
            attempt_id: SendAttemptId::derive(order.logical_order_id, 1, 0),
            logical_order_id: order.logical_order_id, kind: TransportKind::WriterStarted,
            wire_digest: Digest::of(b"write"), clock: clock.now(), causal_ref: None,
        }, &logical, &clock.now()).unwrap();
        let mut row = f.cancel_report(order, "first", INSTRUMENT);
        row.venue = order.venue.clone();
        row.venue_order_id = slot.to_string();
        row.kind = VenueReportKind::Filled;
        row.native_trade_id = Some((slot + 98).to_string());
        row.qty = Qty::parse("0.1").unwrap();
        row.provenance = "binance:spot-full:order-transact-time".into();
        reports.push(row);
    }
    let apply = |m: &mut MultiDomain, row: &VenueReport| {
        let outcome = m.apply_report(&domains[0], row, &logical, &clock.now());
        m.core(&domains[0]).unwrap().report_outcome(row, outcome).unwrap()
    };
    for row in &mut reports {
        assert_eq!(apply(&mut multi, row), ReportOutcome::AwaitingSpotQuote);
        row.gross_quote = Some(cash("10"));
        row.provenance = "binance:myTrades:trade-time".into();
    }
    assert_eq!(apply(&mut multi, &reports[1]), ReportOutcome::AwaitingSpotQuote);
    assert!(matches!(enter(&mut f, &mut multi, 1, &c).disposition, Disposition::Rejected { ref code } if code == "BEHAVIOR_CONFLICT"));
    assert_eq!(apply(&mut multi, &reports[0]), ReportOutcome::Applied);
    assert_eq!(multi.core(&domains[0]).unwrap().ledger().strategy(&a).unwrap().assets.balance(&asset(QUOTE)).free, cash("480"));
    assert_eq!(enter(&mut f, &mut multi, 1, &c).disposition, Disposition::Accepted);
}
