//! Positive identity evidence for the initially supported historical order class.
use super::*;
use crate::recovery::{visit_epoch_event_pages, RecoveryAnchor};
use myrmeon_core::core::{decision_origin_digest, local_not_sent_writer_id, LocalNotSentReason};
use myrmeon_core::event::{
    Action, DecisionProposal, DecisionReceipt, Disposition, DomainEventType, TransportFact,
    TransportKind,
};
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{ActionIndex, LogicalOrderId, Mode, Product, SendAttemptId, Side};
use myrmeon_core::oms::{OrderEntry, OrderState};
use myrmeon_platform::pg::QueryBudget;

pub(crate) struct OrderIdentityScope<'a> {
    pub order: &'a OrderEntry,
    // The caller binds the account using the verified checkpoint opening descriptor.
    // A local unsent order has no venue/account report in the Journal.
    pub account: &'a str,
    pub domain: &'a str,
    pub logical_run: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OrderIdentityClaim {
    pub(super) class: &'static str,
    pub(super) key_digest: Digest,
    pub(super) payload_digest: Option<Digest>,
}

impl OrderIdentityClaim {
    pub(crate) fn proven_not_sent(
        order: &OrderEntry,
        decision_key: Digest,
        origin: Digest,
        decision_payload: Digest,
        transport_payload: Digest,
    ) -> [Self; 5] {
        [
            Self {
                class: "ORDER",
                key_digest: order.id.0,
                payload_digest: None,
            },
            Self {
                class: "CLIENT",
                key_digest: client_key(order.client_order_id.as_str()),
                payload_digest: None,
            },
            Self {
                class: "DECISION",
                key_digest: decision_key,
                payload_digest: Some(decision_payload),
            },
            Self {
                class: "ORIGIN",
                key_digest: origin,
                payload_digest: Some(decision_payload),
            },
            Self {
                class: "TRANSPORT",
                key_digest: transport_key(&local_not_sent_writer_id(&order.id), 1),
                payload_digest: Some(transport_payload),
            },
        ]
    }
}

pub(super) fn client_key(client: &str) -> Digest {
    Digest::of_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-client-order-identity/1"))
            .set("client_order_id", Json::str(client)),
    )
}

pub(super) fn transport_key(writer: &str, sequence: u64) -> Digest {
    Digest::of_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-transport-identity/1"))
            .set("writer_id", Json::str(writer))
            .set("writer_sequence", Json::int(sequence as i64)),
    )
}

pub(super) fn event_key(epoch: u64, sequence: u64) -> Digest {
    Digest::of_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-journal-event-identity/1"))
            .set("epoch", Json::int(epoch as i64))
            .set("sequence", Json::int(sequence as i64)),
    )
}

fn conflict(what: &'static str) -> EconError {
    EconError::Conflict { what }
}

/// The caller owns the read-only repeatable-read transaction and has verified this
/// exact Journal anchor inside it. It may use the proof only after COMMIT succeeds.
/// Core remains responsible for candidate completeness, all obligations and permissions.
pub(crate) fn prove_order_identities_at_anchor(
    pg: &mut PgConnection,
    stream_id: &str,
    anchor: RecoveryAnchor,
    coverage: &Json,
    scope: &OrderIdentityScope<'_>,
    claims: &[OrderIdentityClaim],
) -> Result<(u64, i64)> {
    if &identity_coverage_at_anchor(pg, stream_id, anchor)? != coverage {
        return Err(conflict("historical order identity coverage changed"));
    }
    prove_order_claims(pg, stream_id, anchor, coverage.uint_field::<u64>("row_ordinal")?, scope, claims)
}

pub(super) fn eligible_order(order: &OrderEntry) -> bool {
    matches!(order.product, Product::Spot | Product::Perpetual)
        && order.state == OrderState::ProvenNotSent && !order.writer_started && !order.handed_off
        && order.venue_order_id.is_none() && order.attempt_id.is_none()
        && order.cancel_attempt.is_none() && order.cancel_transport.is_none()
        && order.terminal_cumulative_qty.is_none() && order.fills.is_empty()
        && order.filled_qty.is_zero() && order.fees.is_zero() && order.spent_principal.is_zero()
        && order.reserved_cash.is_zero() && order.reserved_qty.is_zero() && order.reserved_fee.is_zero()
}

pub(super) fn prove_order_claims(
    pg: &mut PgConnection,
    stream_id: &str,
    anchor: RecoveryAnchor,
    ordinal: u64,
    scope: &OrderIdentityScope<'_>,
    claims: &[OrderIdentityClaim],
) -> Result<(u64, i64)> {
    let order = scope.order;
    let [order_claim, client_claim, decision_claim, origin_claim, transport_claim] = claims else {
        return Err(conflict(
            "historical order identity claim set is incomplete",
        ));
    };
    let decision_digest = decision_claim
        .payload_digest
        .ok_or_else(|| conflict("missing decision content digest"))?;
    let transport_digest = transport_claim
        .payload_digest
        .ok_or_else(|| conflict("missing transport content digest"))?;
    if claims
        != OrderIdentityClaim::proven_not_sent(
            order,
            decision_claim.key_digest,
            origin_claim.key_digest,
            decision_digest,
            transport_digest,
        )
    {
        return Err(conflict(
            "historical order identity claim set differs from the required class",
        ));
    }
    if stream_id.strip_prefix("domain:") != Some(scope.domain)
        || scope.account.is_empty()
        || scope.logical_run.is_empty()
        || !eligible_order(order)
    {
        return Err(EconError::Unsupported(
            "unproved historical order responsibility class",
        ));
    }
    let mut indexed = read_available_claims(pg, stream_id, anchor, ordinal, claims)?;
    let installed = take_event(&mut indexed, order_claim)?;
    let accepted = take_event(&mut indexed, decision_claim)?;
    let transport = take_event(&mut indexed, transport_claim)?;
    if take_event(&mut indexed, client_claim)?.event_id != installed.event_id
        || take_event(&mut indexed, origin_claim)?.event_id != accepted.event_id
        || accepted.sequence.checked_add(1) != Some(installed.sequence)
        || accepted.stream_epoch != installed.stream_epoch
        || installed.sequence >= transport.sequence
    {
        return Err(conflict(
            "historical order identity events do not establish one decision and order",
        ));
    }
    verify_decision_order(
        scope,
        &accepted,
        &installed,
        decision_claim,
        origin_claim,
        decision_digest,
    )?;

    let release_sequence = transport
        .sequence
        .checked_add(1)
        .ok_or(EconError::Overflow("historical order release sequence"))?;
    let release_claim = OrderIdentityClaim {
        class: "EVENT",
        key_digest: event_key(transport.stream_epoch, release_sequence),
        payload_digest: None,
    };
    let mut release_rows = read_available_claims(pg, stream_id, anchor, ordinal, &[release_claim])?;
    let release = take_event(&mut release_rows, &release_claim)?;
    verify_transport_release(
        scope,
        &transport,
        &release,
        installed.auth_generation,
        transport_digest,
    )?;
    Ok((release.sequence, release.logical_time.ticks_ns))
}

/// Bulk identity-row read with the committed interval of each establishing epoch.
/// Abandoned received suffixes have a Journal row but lie outside that interval.
pub(super) fn read_available_claims(
    pg: &mut PgConnection,
    stream_id: &str,
    anchor: RecoveryAnchor,
    coverage_ordinal: u64,
    claims: &[OrderIdentityClaim],
) -> Result<BTreeMap<(&'static str, Digest), DomainEvent>> {
    let keys = claims
        .iter()
        .map(|claim| {
            format!(
                "({}, {})",
                pg::quote_literal(claim.class),
                pg::quote_literal(&claim.key_digest.hex())
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let stream = pg::quote_literal(stream_id);
    let sql = format!(
        "SELECT r.class, r.key_digest, r.payload_digest, r.key_text, r.order_ref, r.aux,
                r.event_epoch, r.event_sequence, r.event_id,
                COALESCE(r.row_ordinal BETWEEN 1 AND {coverage_ordinal}
                  AND r.event_epoch BETWEEN 1 AND {} AND r.event_sequence BETWEEN 1 AND {}
                  AND r.event_sequence <= w.durable_prefix
                  AND r.event_sequence > COALESCE((
                     SELECT prior.durable_prefix FROM myrmeon_journal.journal_streams prior
                     WHERE prior.stream_id=r.stream_id AND prior.epoch<r.event_epoch
                     ORDER BY prior.epoch DESC LIMIT 1
                  ),0),FALSE)
         FROM myrmeon_journal.identity_rows r
         LEFT JOIN myrmeon_journal.journal_streams w ON w.stream_id=r.stream_id AND w.epoch=r.event_epoch
         WHERE r.stream_id={stream} AND (r.class,r.key_digest) IN ({keys})",
        anchor.epoch, anchor.sequence,
    );
    note_identity_sql_statements(1);
    let rows = pg
        .simple_query_bounded(&sql, QueryBudget::SMALL)
        .map_err(|error| identity_pg_error("historical order identity read", error))?;
    let malformed = || conflict("malformed historical order identity row");
    let mut events = BTreeMap::new();
    let mut verified = BTreeMap::new();
    for row in rows {
        if row.len() != 10 {
            return Err(malformed());
        }
        if row[9].as_deref() != Some("t") {
            return Err(conflict("historical order identity lies outside the committed Journal interval"));
        }
        let class = row[0].as_deref().ok_or_else(malformed)?;
        let key_digest = Digest::parse_hex(row[1].as_deref().ok_or_else(malformed)?)?;
        let claim = claims
            .iter()
            .find(|claim| claim.class == class && claim.key_digest == key_digest)
            .ok_or_else(malformed)?;
        let payload_digest = Digest::parse_hex(row[2].as_deref().ok_or_else(malformed)?)?;
        if claim
            .payload_digest
            .is_some_and(|digest| digest != payload_digest)
        {
            return Err(conflict("historical order identity content digest differs"));
        }
        let epoch: u64 = row[6]
            .as_deref()
            .and_then(|text| text.parse().ok())
            .ok_or_else(malformed)?;
        let sequence: u64 = row[7]
            .as_deref()
            .and_then(|text| text.parse().ok())
            .ok_or_else(malformed)?;
        let event_id = Digest::parse_hex(row[8].as_deref().ok_or_else(malformed)?)?;
        if sequence == anchor.sequence && (epoch != anchor.epoch || event_id != anchor.event_id) {
            return Err(conflict(
                "historical order identity at the anchor differs from the verified event",
            ));
        }
        let event = match events.entry((epoch, sequence, event_id)) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let mut event = None;
                note_identity_sql_statements(1);
                visit_epoch_event_pages(
                    pg,
                    stream_id,
                    epoch,
                    sequence,
                    sequence,
                    event_id,
                    |_, mut page| {
                        event = page.pop();
                        Ok(())
                    },
                )?;
                entry.insert(event.ok_or_else(malformed)?)
            }
        };
        if !derive_identity_rows(event)?.iter().any(|evidence| {
            evidence.class == class
                && evidence.key_digest == key_digest
                && evidence.payload_digest == payload_digest
                && evidence.key_text == row[3]
                && evidence.order_ref == row[4]
                && evidence.aux == row[5]
        }) {
            return Err(conflict(
                "historical order identity row differs from its authoritative Journal event",
            ));
        }
        verified.insert((claim.class, key_digest), event.clone());
    }
    Ok(verified)
}

fn take_event(
    verified: &mut BTreeMap<(&'static str, Digest), DomainEvent>,
    claim: &OrderIdentityClaim,
) -> Result<DomainEvent> {
    verified
        .remove(&(claim.class, claim.key_digest))
        .ok_or_else(|| conflict("historical order identity lacks positive Journal evidence"))
}

fn matching_scope(
    event: &DomainEvent,
    scope: &OrderIdentityScope<'_>,
    order_ref: Option<LogicalOrderId>,
) -> bool {
    event.domain_id.as_str() == scope.domain
        && event.logical_run.as_str() == scope.logical_run
        && event.strategy_instance.as_ref() == Some(&scope.order.strategy)
        && event.order_ref == order_ref
        && event.fill_ref.is_none()
        && event.provenance == "economic-core"
}

fn verify_decision_order(
    scope: &OrderIdentityScope<'_>,
    accepted: &DomainEvent,
    installed: &DomainEvent,
    decision: &OrderIdentityClaim,
    origin: &OrderIdentityClaim,
    digest: Digest,
) -> Result<()> {
    let order = scope.order;
    let bad = || conflict("historical decision and order differ from the scoped responsibility");
    let proposal =
        DecisionProposal::from_json(accepted.payload.get("original_proposal").ok_or_else(bad)?)?;
    let receipt = DecisionReceipt::from_json(accepted.payload.get("receipt").ok_or_else(bad)?)?;
    let [approved] = receipt.order_refs.as_slice() else {
        return Err(bad());
    };
    let position_key = proposal.decision_key.as_string();
    let [action] = proposal.actions.as_slice() else {
        return Err(bad());
    };
    if !matches!(action, Action::PlaceIoc { .. } | Action::PlaceNative { .. })
        || accepted.event_type != DomainEventType::DecisionAccepted
        || installed.event_type != DomainEventType::OrderInstalled
        || !matching_scope(accepted, scope, None)
        || !matching_scope(installed, scope, Some(order.id))
        || accepted.attempt_ref.is_some()
        || installed.attempt_ref.is_some()
        || accepted.auth_generation != order.auth_generation
        || installed.auth_generation != order.auth_generation
        || accepted.financial_revision != installed.financial_revision
        || receipt.economic_revision != accepted.financial_revision
        || receipt.accepted_cursor != installed.sequence
        || receipt.disposition != Disposition::Accepted
        || proposal.strategy_instance != order.strategy
        || proposal.logical_run.as_str() != scope.logical_run
        || proposal.auth_generation != order.auth_generation
        || proposal.payload_digest() != digest
        || proposal.decision_key.strategy_id != order.strategy
        || proposal.trigger_key.mode != Mode::Paper
        || proposal.trigger_key.logical_run.as_str() != scope.logical_run
        || proposal.decision_key.trigger_digest != proposal.trigger_key.digest()
        || proposal.decision_key.predecessor_revision != proposal.predecessor_revision
        || Digest::parse_hex(&position_key)? != decision.key_digest
        || decision_origin_digest(&proposal) != origin.key_digest
        || accepted.payload.str_field("decision_key")? != position_key
        || receipt.decision_key != position_key
        || accepted.payload.get("cancellations").is_some()
        || accepted.payload.uint_field::<u64>("actions")? != 1
        || accepted.payload.get("orders") != Some(&Json::array(vec![Json::str(order.id.hex())]))
        || LogicalOrderId::derive(
            &proposal.decision_key,
            ActionIndex(0),
            &order.venue,
            &order.instrument,
            order.side,
        ) != order.id
        || approved.mode != Mode::Paper
        || approved.domain.as_str() != scope.domain
        || approved.logical_order_id != order.id
        || approved.client_order_id != order.client_order_id
        || approved.strategy_instance != order.strategy
        || approved.auth_generation != order.auth_generation
        || approved.economic_revision != receipt.economic_revision
        || approved.logical_payload_digest != digest
        || approved.venue != order.venue
        || approved.instrument != order.instrument
        || approved.product != order.product
        || approved.side != order.side
        || approved.price != order.price
        || Cash::from(approved.qty) != order.qty
        || approved.deadline_mono_ns != order.deadline_mono_ns
        || approved.native_order != order.native_order
        || approved.perp_estimate != order.perp_estimate
        || approved.buy_budget != order.buy_budget
        || approved.close_authority_ref != order.close_authority_ref
        || approved.perp_options.reduce_only != order.reduce_only
        || approved.perp_options.close_only != order.close_only
    {
        return Err(bad());
    }
    let payload = &installed.payload;
    let approved = approved.to_json();
    for field in [
        "client_order_id",
        "venue",
        "instrument",
        "product",
        "side",
        "price",
        "qty",
        "reserved_cash",
        "reserved_qty",
        "reserved_fee",
        "deadline_mono_ns",
        "auth_generation",
        "close_authority_ref",
    ] {
        if payload.get(field) != approved.get(field) {
            return Err(bad());
        }
    }
    if payload.str_field("order_id")? != order.id.hex()
        || payload.str_field("strategy")? != order.strategy.as_str()
        || payload.str_field("decision_key")? != position_key
        || payload.int_field("created_logical_ns")? != order.created_logical_ns
        || payload.bool_field("reduce_only")? != order.reduce_only
        || payload.bool_field("close_only")? != order.close_only
    {
        return Err(bad());
    }
    let reservation_field = if order.product == Product::Perpetual || order.side == Side::Buy {
        "reserved_cash"
    } else {
        "reserved_qty"
    };
    if Cash::parse(approved.str_field(reservation_field)?)? != order.released {
        return Err(bad());
    }
    Ok(())
}

fn local_release_matches(payload: &Json, fact: &TransportFact) -> bool {
    let mut expected = Json::object()
        .set("reason", Json::str("PROVEN_NOT_SENT"))
        .set("writer_id", Json::str(&fact.writer_id))
        .set("writer_sequence", Json::int(1));
    if let Some(seal) = payload.get("seal") {
        if fact.wire_digest != LocalNotSentReason::SealedBeforeHandoff.wire_digest()
            || LocalNotSentReason::strategy_seal_code(&fact.logical_order_id, seal).is_none()
            || fact.causal_ref != Some(Digest::of_json(seal))
        {
            return false;
        }
        expected = expected.set("seal", seal.clone());
    }
    payload == &expected
}

fn verify_transport_release(
    scope: &OrderIdentityScope<'_>,
    transport: &DomainEvent,
    release: &DomainEvent,
    install_auth: u64,
    digest: Digest,
) -> Result<()> {
    let order_id = scope.order.id;
    let fact = TransportFact::from_json(&transport.payload)?;
    let attempt = SendAttemptId::derive(order_id, install_auth, 0);
    let local_writer = local_not_sent_writer_id(&order_id);
    let reason = [
        LocalNotSentReason::WriterQueueFull,
        LocalNotSentReason::WriterChannelClosed,
        LocalNotSentReason::SealedBeforeHandoff,
    ]
    .iter()
    .any(|reason| reason.wire_digest() == fact.wire_digest);
    if transport.event_type != DomainEventType::TransportInstalled
        || release.event_type != DomainEventType::ReservationReleased
        || !matching_scope(transport, scope, Some(order_id))
        || !matching_scope(release, scope, Some(order_id))
        || transport.attempt_ref != Some(attempt)
        || release.attempt_ref != Some(attempt)
        || transport.auth_generation < install_auth
        || release.auth_generation != transport.auth_generation
        || release.financial_revision != transport.financial_revision
        || release.stream_epoch != transport.stream_epoch
        || transport.sequence.checked_add(1) != Some(release.sequence)
        || release.logical_time != transport.logical_time
        || release.mono_time != transport.mono_time
        || fact.kind != TransportKind::ProvenNotSent
        || fact.logical_order_id != order_id
        || fact.content_digest() != digest
        || transport.payload != fact.to_json()
        || fact.writer_id != local_writer
        || fact.writer_sequence != 1
        || fact.attempt_id != attempt
        || fact.clock != transport.mono_time
        || fact.causal_ref.is_none()
        || !reason
        || !local_release_matches(&release.payload, &fact)
    {
        return Err(conflict(
            "historical order transport and release do not prove local unsent responsibility",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::core::{
        cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig,
    };
    use myrmeon_core::ids::{AssetId, ChannelId, DecisionSlot};
    use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
    use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
    use myrmeon_core::{
        Bps, DecisionKey, InstrumentId, LogicalRunId, Price, Qty, ScopeId, StrategyId, TriggerKey,
        VenueId,
    };

    #[test]
    fn r6_archive_release_allows_only_the_original_order_bound_seal_or_legacy_shape() {
        let id = LogicalOrderId(Digest::of(b"fixture"));
        let seal = Json::object().set("order", Json::str(id.hex())).set("reason", Json::str("STOP_CLOSED"));
        let mut fact = TransportFact {
            writer_id: local_not_sent_writer_id(&id), writer_sequence: 1,
            logical_order_id: id, attempt_id: SendAttemptId::derive(id, 1, 0),
            kind: TransportKind::ProvenNotSent, clock: MonoTime::new("fixture", 1),
            wire_digest: LocalNotSentReason::SealedBeforeHandoff.wire_digest(),
            causal_ref: Some(Digest::of_json(&seal)),
        };
        let legacy = Json::object().set("reason", Json::str("PROVEN_NOT_SENT"))
            .set("writer_id", Json::str(&fact.writer_id)).set("writer_sequence", Json::int(1));
        let payload = legacy.clone().set("seal", seal.clone());
        assert!(local_release_matches(&legacy, &fact));
        assert!(local_release_matches(&payload, &fact));
        assert!(!local_release_matches(&payload.clone().set("extra", Json::Null), &fact));
        assert!(!local_release_matches(&legacy.set("seal", seal.set("reason", Json::str("DEADLINE_EXPIRED"))), &fact));
        fact.wire_digest = LocalNotSentReason::WriterQueueFull.wire_digest();
        assert!(!local_release_matches(&payload, &fact));
    }

    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn round9_final_pg_order_identity_proof_requires_committed_scoped_envelopes() {
        let get = |name| std::env::var(name).expect("configure isolated MYRMEON_TEST_PG database");
        let config = PgConfig {
            host: get("MYRMEON_TEST_PG_HOST"),
            port: get("MYRMEON_TEST_PG_PORT").parse().unwrap(),
            user: get("MYRMEON_TEST_PG_USER"),
            password: get("MYRMEON_TEST_PG_PASSWORD"),
            database: get("MYRMEON_TEST_PG_DATABASE"),
            application_name: "r9-order-identity-proof".into(),
            connect_timeout_ms: 5_000,
        };
        let mut pg = PgConnection::connect(&config).unwrap();
        let mut writer = PgConnection::connect(&config).unwrap();
        ensure_schema(&mut writer).unwrap();
        ensure_identity_schema(&mut writer).unwrap();
        prefix::ensure_schema(&mut writer).unwrap();

        let domain = format!(
            "r9-order-proof-{}-{}",
            std::process::id(),
            crate::jsonutil::now_ns()
        );
        let stream = format!("domain:{domain}");
        let logical_run = LogicalRunId::new("fixture-run").unwrap();
        let timeline = TimelineId::new("fixture-timeline").unwrap();
        let strategy = StrategyId::new("fixture-strategy").unwrap();
        let logical = LogicalTime::new(timeline.clone(), 1_000);
        let mono = MonoTime::new("fixture-boot", 1_000);
        let base = AssetId::new("BTC").unwrap();
        let quote = AssetId::new("USDT").unwrap();
        let cash = Cash::parse("10000").unwrap();
        let mut core = EconomicCore::new(
            EconomicCoreConfig {
                descriptor: descriptor_for(
                    "fixture-domain",
                    &domain,
                    Mode::Paper,
                    "sim",
                    "fixture-account",
                    "BTCUSDT",
                    Product::Spot,
                    &["BTC", "USDT"],
                )
                .unwrap(),
                base,
                quote: quote.clone(),
                fee_bps: Bps(10),
                limits: RiskLimits {
                    max_order_notional: cash,
                    min_order_notional: Cash::parse("1").unwrap(),
                    max_in_flight_notional: cash,
                    max_open_orders: 8,
                    max_position_notional: Cash::ZERO,
                    max_account_position_notional: Cash::ZERO,
                    price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
                },
                capital: CapitalAuthorization::fixed(cash),
                client_namespace: "fixture.run".into(),
                logical_run: logical_run.clone(),
                next_client_ordinal: 1,
                order_deadline_ns: 5_000_000_000,
                risk_contract_version: "risk/1".into(),
            },
            timeline.clone(),
        )
        .unwrap();
        core.install_balance(&quote, cash).unwrap();
        core.allocate(&strategy, &quote, cash).unwrap();
        let opening_core = core.clone();
        let price = Price::parse("100").unwrap();
        let proposal = |slot: u32| {
            let trigger = TriggerKey {
                mode: Mode::Paper,
                logical_run: logical_run.clone(),
                scope: ScopeId::new("sim-BTCUSDT").unwrap(),
                schedule_digest: Digest::of(b"fixture schedule"),
                channel: ChannelId::new("trade").unwrap(),
                canonical_occurrence_key: format!("trade:{slot}"),
            };
            proposal_for(
                DecisionKey {
                    strategy_id: strategy.clone(),
                    strategy_version: "1".into(),
                    trigger_digest: trigger.digest(),
                    predecessor_revision: 0,
                    decision_slot: DecisionSlot(slot),
                },
                trigger,
                cut_ref("sim-BTCUSDT", u64::from(slot) + 1, &timeline).unwrap(),
                strategy.clone(),
                logical_run.clone(),
                1,
                0,
                vec![Action::PlaceIoc {
                    venue: VenueId::new("sim").unwrap(),
                    instrument: InstrumentId::new("BTCUSDT").unwrap(),
                    product: Product::Spot,
                    side: Side::Buy,
                    price,
                    qty: Qty::parse("1").unwrap(),
                }],
            )
        };
        let first = proposal(0);
        let receipt = core.admit(&first, &logical, &mono, Some(price)).unwrap();
        let order_id = receipt.order_refs[0].logical_order_id;
        let opening = core.drain_events();
        assert_eq!(opening.len(), 2);
        let installed = &opening[1];
        let identity = IdentityIndexConfig {
            enabled: true,
            required_version: IDENTITY_INDEX_VERSION,
        };
        let loaded = load_stream(&mut writer, &stream, 1, &identity)
            .unwrap()
            .unwrap();
        let state = persist_batch(
            &mut writer,
            &stream,
            1,
            &opening,
            installed.sequence,
            &installed.event_id,
            Some((&identity, loaded.identity.as_ref().unwrap())),
        )
        .unwrap()
        .unwrap();

        // The terminal proof crosses the runtime epoch. A later committed order keeps
        // the release below the head so its missing envelope cannot be masked by proving
        // only the head event.
        core.set_stream_epoch(2);
        core.install_local_not_sent(
            &order_id,
            LocalNotSentReason::WriterQueueFull,
            &Json::object(),
            &logical,
            &mono,
        )
        .unwrap();
        core.admit(&proposal(1), &logical, &mono, Some(price))
            .unwrap();
        let tail = core.drain_events();
        let transport = &tail[0];
        let release = &tail[1];
        let head = tail.last().unwrap();
        persist_batch(
            &mut writer,
            &stream,
            2,
            &tail,
            head.sequence,
            &head.event_id,
            Some((&identity, &state)),
        )
        .unwrap();

        let witness = std::env::temp_dir().join(&domain);
        std::fs::create_dir_all(&witness).unwrap();
        let chain = prefix::admit(
            &mut writer,
            &witness,
            &stream,
            prefix::Head {
                epoch: 2,
                sequence: head.sequence,
                event_id: head.event_id,
            },
        )
        .unwrap();
        let pin = prefix::replay::Pin::from_journal(
            &stream,
            &chain.describe(
                &stream,
                Json::object()
                    .set("stream_id", Json::str(&stream))
                    .set("durable_prefix", Json::int(head.sequence as i64))
                    .set("durable_digest", Json::str(head.event_id.hex())),
            ),
        )
        .unwrap();
        // Publish the verified PG prefix to a real A/B slot, then reopen it. The
        // same-generation eligible order and the still-live second order must differ.
        let economic = crate::economic_checkpoint::Store::new(
            crate::recovery::RecoveryConfig {
                pg: config.clone(), stream_id: stream.clone(), replay_through_epoch: None,
                venue_tape: None, timeline: timeline.as_str().to_owned(),
                boot_file: witness.join("boot"), max_events: 64,
            }, pin, crate::economic_checkpoint::Options::parse(Some(
                &Json::object().set("economic_checkpoint", Json::object()
                    .set("enabled", Json::Bool(true)).set("require_identity_index", Json::Bool(true))))).unwrap().unwrap(),
            witness.join("service.status"), &opening_core,
        ).unwrap();
        let seeded = economic.recover(&opening_core).unwrap();
        assert_eq!(seeded.startup_seed.int_field("proved_local_unsent_orders"), Ok(1));
        let reopened = economic.recover(&opening_core).unwrap();
        assert_eq!(reopened.generation, 1);
        assert_eq!(reopened.base_sequence, head.sequence);
        assert_eq!(reopened.range.events, 0);
        assert_eq!(reopened.core.semantic_digest(), core.semantic_digest());
        let slot = crate::jsonutil::load(&witness.join("service.economic-checkpoint.0.json")).unwrap();
        let proof_rows = slot.get("order_proofs").unwrap().get("objects").unwrap().as_array().unwrap();
        assert_eq!(proof_rows.len(), 1);
        assert_eq!(proof_rows[0].str_field("order_id"), Ok(order_id.hex().as_str()));
        assert_eq!(slot.get("image").unwrap().str_field("schema"), Ok("myrmeon-economic-recovery-image/4"));
        eprintln!("cross_epoch_slot={} generation=1 epoch={} seq={} tail={} verified_objects=1 image_bytes={}",
            witness.display(), head.stream_epoch, head.sequence, reopened.range.events, seeded.startup_seed.int_field("image_bytes").unwrap());
        let proof_scope = OrderIdentityScope {
            order: core.order(&order_id).unwrap(),
            account: "fixture-account",
            domain: &domain,
            logical_run: logical_run.as_str(),
        };
        let claims = OrderIdentityClaim::proven_not_sent(
            proof_scope.order,
            first.decision_key.digest(),
            decision_origin_digest(&first),
            first.payload_digest(),
            transport.payload_digest,
        );
        let begin = |pg: &mut PgConnection| {
            pg.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .unwrap();
            let range = prefix::replay::visit(
                pg,
                &stream,
                pin.admission,
                Some(pin),
                Some(pin.anchor),
                None,
                None,
                prefix::replay::Limits {
                    private_publisher: false,
                    events: 16,
                    canonical_bytes: 1 << 20,
                },
                |_| Ok(()),
            )
            .unwrap();
            identity_coverage_at_anchor(pg, &stream, range.anchor.position).unwrap()
        };
        let prove = |pg: &mut PgConnection, coverage: &Json, claims: &[OrderIdentityClaim]| {
            prove_order_identities_at_anchor(
                pg,
                &stream,
                pin.anchor.position,
                coverage,
                &proof_scope,
                claims,
            )
        };
        let literal = pg::quote_literal(&stream);
        let indexed_transport = format!(
            "stream_id={literal} AND class='TRANSPORT' AND key_digest={}",
            pg::quote_literal(&claims[4].key_digest.hex())
        );
        let indexed_client = format!(
            "stream_id={literal} AND class='CLIENT' AND key_digest={}",
            pg::quote_literal(&claims[1].key_digest.hex())
        );
        let coverage = begin(&mut pg);
        prove(&mut pg, &coverage, &claims).unwrap();
        assert!(prove(&mut pg, &coverage, &claims[..4]).is_err());
        let mut wrong_claims = claims;
        wrong_claims[3].key_digest = Digest::of(b"different trigger origin");
        assert!(prove(&mut pg, &coverage, &wrong_claims).is_err());
        let wrong_scope = OrderIdentityScope {
            logical_run: "foreign-run",
            ..proof_scope
        };
        assert!(prove_order_identities_at_anchor(
            &mut pg,
            &stream,
            pin.anchor.position,
            &coverage,
            &wrong_scope,
            &claims
        )
        .is_err());

        // A writer commits a missing row after this snapshot started. The snapshot
        // remains coherent, and a fresh committed snapshot rejects the same claim.
        writer
            .simple_query(&format!(
                "DELETE FROM myrmeon_journal.identity_rows WHERE {indexed_client}"
            ))
            .unwrap();
        prove(&mut pg, &coverage, &claims).unwrap();
        pg.simple_query("COMMIT").unwrap();
        let coverage = begin(&mut pg);
        assert!(prove(&mut pg, &coverage, &claims).is_err());
        pg.simple_query("COMMIT").unwrap();

        rebuild_identity_index(&mut writer, &identity, &stream).unwrap();
        let fresh = begin(&mut pg);
        assert!(
            prove(&mut pg, &coverage, &claims).is_err(),
            "a stale generation cannot authorize retirement"
        );
        prove(&mut pg, &fresh, &claims).unwrap();
        pg.simple_query("COMMIT").unwrap();

        // The same canonical transport bytes in an abandoned prior-epoch suffix
        // do not become authoritative even if an index row targets the envelope.
        let abandoned = DomainEvent::issue(
            transport.domain_id.clone(),
            1,
            transport.sequence,
            transport.event_type,
            transport.payload.clone(),
            transport.order_ref,
            transport.attempt_ref,
            None,
            transport.strategy_instance.clone(),
            transport.logical_run.clone(),
            transport.auth_generation,
            transport.financial_revision,
            Vec::new(),
            transport.logical_time.clone(),
            transport.mono_time.clone(),
            "economic-core",
        );
        writer.simple_query(&format!("{} UPDATE myrmeon_journal.identity_rows SET event_epoch=1,event_id={} WHERE {indexed_transport};",
            journal_event_insert_sql(&stream, 1, &abandoned, &mut AppendPrefix::Disabled), pg::quote_literal(&abandoned.event_id.hex()))).unwrap();
        let fresh = begin(&mut pg);
        assert!(prove(&mut pg, &fresh, &claims).is_err());
        pg.simple_query("COMMIT").unwrap();

        rebuild_identity_index(&mut writer, &identity, &stream).unwrap();
        // Corrupt only the indexed order reference. The envelope still verifies,
        // but the index cannot authorize responsibility for another order.
        writer
            .simple_query(&format!(
                "UPDATE myrmeon_journal.identity_rows SET order_ref={} WHERE {indexed_transport}",
                pg::quote_literal(&Digest::ZERO.hex())
            ))
            .unwrap();
        let fresh = begin(&mut pg);
        assert!(prove(&mut pg, &fresh, &claims).is_err());
        pg.simple_query("COMMIT").unwrap();

        rebuild_identity_index(&mut writer, &identity, &stream).unwrap();
        // A real indexed release is required even when metadata and validated head
        // have not changed. Mutate the disposable fixture only.
        writer.simple_query(&format!("DELETE FROM myrmeon_journal.journal_events WHERE stream_id={literal} AND epoch=2 AND sequence={}", release.sequence)).unwrap();
        let fresh = begin(&mut pg);
        assert!(prove(&mut pg, &fresh, &claims).is_err());
        pg.simple_query("COMMIT").unwrap();
    }
}
