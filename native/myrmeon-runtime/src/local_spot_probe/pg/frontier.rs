//! Read-only T4 check for the two settled prefixes of the fixed local tape.
//! The caller verifies the retained contract, input, requests and Journal
//! independently. Neither a matching state digest nor a receipt grants authority.
use super::*;
use myrmeon_core::{
    core::decision_origin_digest,
    event::MarketCut,
    ids::{ActionIndex, LogicalOrderId},
    market::NormalizedMarketEvent,
    oms::OrderState,
    EconError, Qty, Result,
};

fn mismatch(what: &'static str) -> EconError {
    EconError::Conflict { what }
}

pub(super) fn restore_b(
    core: &EconomicCore,
    first: &NormalizedMarketEvent,
    cut: &MarketCut,
    contract: Digest,
) -> Result<WorkerState> {
    let cfg = core.config();
    let scope = &cfg.descriptor;
    let program = program();
    if contract != program.digest()
        || !matches!(scope.mode, Mode::Backtest | Mode::Paper)
        || scope.domain_id.as_str() != "local"
        || scope.risk_domain.as_str() != "pool"
        || scope.account.as_str() != "test-wallet"
        || cfg.logical_run.as_str() != "pilot"
        || scope.product != Product::Spot
        || scope.venue != first.binding.venue
        || scope.instrument != first.binding.instrument
        || core.timeline() != &first.logical_time.timeline_id
    {
        return Err(mismatch("T4 program or account"));
    }

    // Compare the entire normalized row and book, including fields outside
    // the trigger digest. This local fixture reader has no sink or callback.
    let (listings, rows) = tape();
    let history = if core.seq() == 21 {
        &rows[..2]
    } else {
        &rows[..1]
    };
    let mut reader = source(&listings, history, DepthRole::Simulation);
    let binding = reader.simulation_binding()?.clone();
    let terms = listings.resolve(
        &binding.venue,
        Product::Spot,
        &InstrumentId::new("BTC-USD")?,
        10,
        12,
    )?;
    if reader.snapshot(&binding)? != *first
        || market(first, terms, &binding, &first.logical_time)? != *cut
        || terms.assets() != (&cfg.base, &cfg.quote)
        || terms.fee_bps() != cfg.fee_bps
    {
        return Err(mismatch("T4 first observation"));
    }

    if !matches!(core.seq(), 15 | 21) {
        return Err(mismatch("T4 unsettled or unexpected prefix"));
    }
    let count = history.len() + 2;
    if !core.decision_identity_coverage_complete()
        || core.decision_origin_count() != count
        || core.historical_decision_keys(None, count + 1).len() != count
        || core.has_unresolved_settlement()
        || core.orders().count() != count - 1
        || core
            .orders()
            .any(|(_, order)| core.order_obligation_open(order))
    {
        return Err(mismatch("T4 incomplete history or open liability"));
    }

    // All three original actors start empty and observe exactly the same cut.
    // Never install the engine, evaluate a rule, admit or redeliver a receipt.
    let engine = NativeProgramEngine::new(program, 2, 4)?;
    let mut b = WorkerState::new("myrmeon-state/1");
    engine.observe_cut(&mut b, cut)?;
    verify(core, "limit", cut, &b, 0)?;
    verify(core, "a", cut, &b, 3)?;
    b.accepted_cursor = verify(core, "b", cut, &b, 10)?;

    if count == 4 {
        let second = reader.snapshot(&binding)?;
        let next = market(&second, terms, &binding, &second.logical_time)?;
        let mut c = WorkerState::new("myrmeon-state/1");
        engine.observe_cut(&mut c, &next)?;
        verify(core, "c", &next, &c, 17)?;
    }
    Ok(b)
}

fn verify(
    core: &EconomicCore,
    name: &str,
    cut: &MarketCut,
    observed: &WorkerState,
    cursor: u64,
) -> Result<u64> {
    let manifest = StrategyManifest::with_defaults(name)?;
    let id = manifest.strategy_id;
    let cfg = core.config();
    let scope = &cfg.descriptor;
    let trigger = TriggerKey {
        mode: scope.mode,
        logical_run: cfg.logical_run.clone(),
        scope: cut.cut_ref.scope.clone(),
        schedule_digest: cut.cut_ref.schedule_digest,
        channel: ChannelId::new("depth")?,
        canonical_occurrence_key: cut.cut_ref.source_identity.clone(),
    };
    let key = DecisionKey {
        strategy_id: id.clone(),
        strategy_version: manifest.strategy_version,
        trigger_digest: trigger.digest(),
        predecessor_revision: 0,
        decision_slot: DecisionSlot(0),
    };
    let record = core
        .decision(&key.as_string())
        .ok_or_else(|| mismatch("T4 missing decision"))?;
    let proposal = record
        .original_proposal
        .as_ref()
        .ok_or_else(|| mismatch("T4 missing proposal"))?;
    let receipt = &record.receipt;
    if record.strategy.as_ref() != Some(&id)
        || core.decision_for_origin(&decision_origin_digest(proposal)) != Some(record)
        || proposal.payload_digest() != record.payload_digest
        || proposal.strategy_instance != id
        || proposal.logical_run != cfg.logical_run
        || proposal.decision_key != key
        || proposal.trigger_key != trigger
        || proposal.cut_ref != cut.cut_ref
        || !proposal.dependencies.is_empty()
        || proposal.position_guard.is_some()
        || !proposal.perp_options.is_empty()
        || proposal.predecessor_revision != 0
        || proposal.state_before_ref != WorkerState::new(&manifest.state_schema_version).digest()
        || proposal.proposed_state_after_ref != observed.digest()
        || receipt.decision_key != key.as_string()
        || receipt.accepted_cursor != cursor
    {
        return Err(mismatch("T4 decision or observation identity"));
    }

    let [Action::PlaceIoc {
        venue,
        instrument,
        product: Product::Spot,
        side: Side::Buy,
        price,
        qty,
    }] = proposal.actions.as_slice()
    else {
        return Err(mismatch("T4 original cash IOC"));
    };
    if venue != &scope.venue
        || instrument != &scope.instrument
        || *price != Price::parse("100")?
        || *qty != Qty::parse(if name == "limit" { "1" } else { "0.8" })?
    {
        return Err(mismatch("T4 original cash terms"));
    }
    if name == "limit" {
        if !matches!(&receipt.disposition, Disposition::Rejected { code } if code == "RISK_LIMIT")
            || !receipt.order_refs.is_empty()
        {
            return Err(mismatch("T4 expected risk rejection"));
        }
        return Ok(receipt.accepted_cursor);
    }

    let [approved] = receipt.order_refs.as_slice() else {
        return Err(mismatch("T4 expected one approved order"));
    };
    let order_id = LogicalOrderId::derive(&key, ActionIndex(0), venue, instrument, Side::Buy);
    let entry = core
        .order(&order_id)
        .ok_or_else(|| mismatch("T4 missing settled order"))?;
    let (state, filled) = match name {
        "a" => (OrderState::Filled, "0.8"),
        "b" => (OrderState::Canceled, "0.2"),
        "c" => (OrderState::Canceled, "0"),
        _ => return Err(mismatch("T4 unknown owner")),
    };
    if receipt.disposition != Disposition::Accepted
        || approved.logical_order_id != order_id
        || approved.logical_payload_digest != record.payload_digest
        || approved.auth_generation != proposal.auth_generation
        || approved.auth_generation != entry.auth_generation
        || approved.economic_revision != receipt.economic_revision
        || approved.strategy_instance != id
        || approved.mode != scope.mode
        || approved.domain != scope.risk_domain
        || approved.venue != *venue
        || approved.instrument != *instrument
        || approved.product != Product::Spot
        || approved.side != Side::Buy
        || approved.price != *price
        || approved.qty != *qty
        || entry.id != order_id
        || entry.client_order_id != approved.client_order_id
        || entry.strategy != id
        || entry.venue != *venue
        || entry.instrument != *instrument
        || entry.product != Product::Spot
        || entry.side != Side::Buy
        || entry.price != *price
        || entry.qty != Cash::from(*qty)
        || entry.state != state
        || entry.filled_qty != Cash::parse(filled)?
    {
        return Err(mismatch("T4 receipt or settled order"));
    }
    Ok(receipt.accepted_cursor)
}

#[test]
fn same_occurrence_and_cut_ref_do_not_prove_a_book_or_its_origin() {
    let (listings, rows) = tape();
    let mut reader = source(&listings, &rows, DepthRole::Simulation);
    let binding = reader.simulation_binding().unwrap().clone();
    let terms = listings
        .resolve(
            &binding.venue,
            Product::Spot,
            &InstrumentId::new("BTC-USD").unwrap(),
            10,
            12,
        )
        .unwrap();
    let mut first = reader.snapshot(&binding).unwrap();
    let mut cut = market(&first, terms, &binding, &first.logical_time).unwrap();
    let contract = program().digest();
    let core = open(Mode::Paper, terms);

    // There is no accepted history yet. Only authentic input can reach that check.
    assert_eq!(
        restore_b(&core, &first, &cut, contract),
        Err(mismatch("T4 unsettled or unexpected prefix"))
    );
    let original = cut.clone();
    cut.asks[0].qty = Qty::parse("2").unwrap();
    assert_eq!(
        restore_b(&core, &first, &cut, contract),
        Err(mismatch("T4 first observation"))
    );
    first.provenance.push_str("/other");
    assert_eq!(
        restore_b(&core, &first, &original, contract),
        Err(mismatch("T4 first observation"))
    );
}
