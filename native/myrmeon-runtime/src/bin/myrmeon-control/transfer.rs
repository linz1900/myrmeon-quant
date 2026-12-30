//! Offline controlled transfer reconciliation. No control client, Gateway,
//! database, configuration discovery or executable state is exposed.
use super::{Digest, EconError, Json, Result};
use myrmeon_core::{
    core::EconomicCore,
    event::{DomainEvent, DomainEventType},
    ids::{Mode, Product, Side, StrategyId},
    Cash,
};

fn invalid() -> EconError {
    EconError::Conflict {
        what: "TRANSFER_ORIGIN_UNVERIFIED",
    }
}
fn field<'a>(row: &'a Json, name: &str) -> Result<&'a Json> {
    row.get(name).ok_or_else(invalid)
}
fn rows<'a>(row: &'a Json, name: &str) -> Result<&'a [Json]> {
    field(row, name)?.as_array().map(Vec::as_slice).ok_or_else(invalid)
}

fn review(core: &EconomicCore, plan: &Json) -> Result<()> {
    let mut body = plan.clone();
    let Json::Object(map) = &mut body else {
        return Err(invalid());
    };
    map.remove("review_sha256");
    let request = field(plan, "request")?;
    let capital = core.capital();
    let grant = capital.confirmed_grant().ok_or_else(invalid)?;
    let task = request.str_field("task_id")?;
    let revision = core.financial_revision();
    let desk = StrategyId::new("desk-tickets")?;
    let balance = core
        .ledger()
        .strategy(&desk)
        .ok_or_else(invalid)?
        .assets
        .balance(&core.config().quote);
    let source = field(plan, "source_balance")?;
    let [entry] = rows(plan, "transfer_sources")? else {
        return Err(invalid());
    };
    let [leg] = rows(request, "sources")? else {
        return Err(invalid());
    };
    if plan.str_field("review_sha256")? != Digest::of_json(&body).hex()
        || request.str_field("action")? != "TRANSFER_POSITION"
        || plan.str_field("operation")? != "TRANSFER_POSITION"
        || plan.str_field("service_sha256")? != grant.credential_binding.hex()
        || plan.str_field("principal")? != grant.principal
        || field(plan, "grant")? != &grant.to_json()
        || field(request, "grant_id")? != field(field(plan, "grant")?, "grant_id")?
        || field(request, "grant_generation")? != field(field(plan, "grant")?, "grant_generation")?
        || plan.str_field("task_id")? != task
        || plan.str_field("strategy_id")? != request.str_field("strategy_id")?
        || plan.uint_field::<u64>("financial_revision")? != revision
        || request.uint_field::<u64>("financial_revision")? != revision
        || field(plan, "remaining_principal")? != &capital.remaining_principal_json()
        || plan.str_field("task_remaining")?
            != capital
                .remaining_task_principal(task)
                .ok_or_else(invalid)?
                .to_canonical()
        || field(plan, "task_committed")?
            != &capital
                .committed_task_principal(task)
                .map_or(Json::Null, |v| Json::str(v.to_canonical()))
        || source.uint_field::<u64>("financial_revision")? != revision
        || source.str_field("asset")? != core.config().quote.as_str()
        || source.str_field("book")? != desk.as_str()
        || source.str_field("free")? != balance.free.to_canonical()
        || source.str_field("reserved")? != balance.reserved.to_canonical()
        || source.str_field("settlement_due")? != balance.settlement_due.to_canonical()
        || !source.bool_field("funding_evidence_ready")?
        || leg.str_field("source_strategy")? != desk.as_str()
        || entry.str_field("source_strategy")? != desk.as_str()
        || entry.str_field("quantity")? != leg.str_field("quantity")?
        || !Cash::parse(leg.str_field("quantity")?)?.is_positive()
        || field(entry, "allocation")? != &Json::Null
        || field(entry, "allocation_id")? != &Json::Null
        || capital.receipt(request.str_field("command_id")?).is_some()
    {
        return Err(invalid());
    }
    Ok(())
}

fn purchase(core: &EconomicCore, peer: &Json, fill_ref: Digest) -> Result<()> {
    let trade = field(peer, "trade")?;
    let id = peer.uint_field::<u64>("order_id")?;
    let mut orders = core.orders();
    let (_, order) = orders.next().ok_or_else(invalid)?;
    let [fill] = order.fills.as_slice() else {
        return Err(invalid());
    };
    let desk = StrategyId::new("desk-tickets")?;
    let book = core.ledger().strategy(&desk).ok_or_else(invalid)?;
    let [lot] = book.lots.as_slice() else {
        return Err(invalid());
    };
    if orders.next().is_some()
        || core.archived_order_count() != 0
        || order.side != Side::Buy
        || order.strategy != desk
        || order.state.as_str() != "FILLED"
        || order.product != Product::Spot
        || order.instrument != core.config().descriptor.instrument
        || order.venue_order_id.as_deref() != Some(&fill.venue_order_id)
        || peer.str_field("status")? != "FILLED"
        || id == 0
        || trade.uint_field::<u64>("orderId")? != id
        || fill.venue_order_id != id.to_string()
        || fill.native_trade_id != trade.uint_field::<u64>("id")?.to_string()
        || fill.fee_asset != core.config().quote
        || trade.str_field("commissionAsset")? != fill.fee_asset.as_str()
        || Cash::parse(trade.str_field("commission")?)? != fill.fee
        || Cash::parse(trade.str_field("qty")?)? != fill.qty
        || myrmeon_core::Price::parse(trade.str_field("price")?)? != fill.price
        || lot.fill_ref != Some(fill_ref)
        || lot.qty != fill.qty
        || lot.open_entry_fee()? != fill.fee
        || lot.cost != fill.price.mul_qty_floor(fill.qty.to_qty()?)?
        || lot.cost != fill.price.mul_qty_ceil(fill.qty.to_qty()?)?
        || core.capital().position_transfers().next().is_some()
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn verify(
    bytes: &[u8],
    original: Digest,
    purchase_pin: Digest,
    transfer_pin: Digest,
) -> Result<Json> {
    if bytes.len() > 1 << 20 || Digest::of(bytes) != original {
        return Err(invalid());
    }
    let doc = Json::parse(std::str::from_utf8(bytes).map_err(|_| invalid())?)?;
    doc.config_fields(
        "controlled desk transfer",
        &[
            "account",
            "opening",
            "peer",
            "events",
            "reviews",
            "receipts",
            "source_fill",
        ],
    )?;
    let events = rows(&doc, "events")?;
    let [history @ .., transfer, revoke] = events else {
        return Err(invalid());
    };
    let [first, unused] = rows(&doc, "reviews")? else {
        return Err(invalid());
    };
    let receipts = rows(&doc, "receipts")?;
    let [.., committed, _] = receipts else {
        return Err(invalid());
    };
    if Digest::of_json(&Json::array(history.to_vec())) != purchase_pin
        || Digest::of_json(&Json::array(vec![
            Json::array(events[..events.len() - 1].to_vec()),
            first.clone(),
            committed.clone(),
        ])) != transfer_pin
        || field(field(transfer, "payload")?, "command")? != field(first, "request")?
        || field(field(revoke, "payload")?, "command")?.str_field("action")? != "REVOKE"
    {
        return Err(invalid());
    }
    let fill = Digest::parse_hex(doc.str_field("source_fill")?)?;
    let mut core = EconomicCore::from_recovery_image(field(&doc, "opening")?.clone())?;
    let desc = &core.config().descriptor;
    if core.seq() != 0
        || core.financial_revision() != 0
        || desc.mode != Mode::LiveControlled
        || desc.product != Product::Spot
        || desc.venue.as_str() != "binance"
        || !desc.account.as_str().starts_with("fixture-")
        || desc.account.as_str() != doc.str_field("account")?
    {
        return Err(invalid());
    }
    let mut receipt_rows = receipts.iter();
    let mut snapshots = Vec::new();
    let mut suffix = Vec::new();
    let mut bought = false;
    for (i, raw) in events.iter().enumerate() {
        let event = DomainEvent::from_json(raw)?;
        if event.sequence != i as u64 + 1 || event.stream_epoch != 1 || event.to_json() != *raw {
            return Err(invalid());
        }
        if i == history.len() {
            if !bought {
                return Err(invalid());
            }
            purchase(&core, field(&doc, "peer")?, fill)?;
            review(&core, first)?;
        } else if i > history.len() {
            review(&core, unused)?;
            if first.str_field("service_sha256")? != unused.str_field("service_sha256")?
                || first.int_field("credential_revision")?
                    != unused.int_field("credential_revision")?
            {
                return Err(invalid());
            }
        }
        if i >= history.len() {
            if event.event_type != DomainEventType::CapitalManagementInstalled {
                return Err(invalid());
            }
            snapshots.push((core.semantic_digest(), core.recovery_image()?));
            suffix.push(event.clone());
        }
        core.replay_event(&event)?;
        if event.financial_revision != core.financial_revision() {
            return Err(invalid());
        }
        if event.event_type == DomainEventType::FillApplied {
            if bought || event.fill_ref != Some(fill) {
                return Err(invalid());
            }
            bought = true;
        }
        if event.event_type == DomainEventType::CapitalManagementInstalled {
            let observed = receipt_rows.next().ok_or_else(invalid)?;
            let id = field(&event.payload, "command")?.str_field("command_id")?;
            let saved = core.capital().receipt(id).ok_or_else(invalid)?;
            if observed.str_field("type")? != "CAPITAL_RESULT"
                || observed.str_field("status")? != "DURABLE"
                || saved.sequence != event.sequence
                || saved.event_id != event.event_id
                || field(observed, "receipt")? != &saved.to_json()
            {
                return Err(invalid());
            }
        }
    }
    if receipt_rows.next().is_some()
        || !core.capital().grant().is_some_and(|g| g.revoked)
        || core.capital().confirmed_grant().is_some()
        || core
            .capital()
            .receipt(field(unused, "request")?.str_field("command_id")?)
            .is_some()
        || core.capital().position_transfers().count() != 1
    {
        return Err(invalid());
    }
    let end = core.semantic_digest();
    snapshots.push((end, core.recovery_image()?));
    for (i, (state, image)) in snapshots.into_iter().enumerate() {
        let mut restored = EconomicCore::from_recovery_image(image)?;
        if restored.semantic_digest() != state {
            return Err(invalid());
        }
        for event in &suffix[i..] {
            restored.replay_event(event)?;
        }
        if restored.semantic_digest() != end {
            return Err(invalid());
        }
    }
    let mut lots = Vec::new();
    for (owner, book) in core.ledger().strategies() {
        for lot in book.lots.iter().filter(|lot| lot.fill_ref == Some(fill)) {
            lots.push(
                Json::object()
                    .set("strategy", Json::str(owner.as_str()))
                    .set("asset", Json::str(lot.asset.as_str()))
                    .set("quantity", Json::str(lot.qty.to_canonical()))
                    .set("cost", Json::str(lot.cost.to_canonical()))
                    .set("open_fee", Json::str(lot.open_entry_fee()?.to_canonical())),
            );
        }
    }
    Ok(Json::object()
        .set(
            "schema",
            Json::str("myrmeon-controlled-transfer-comparison/1"),
        )
        .set("source", Json::str(original.hex()))
        .set("source_fill", Json::str(fill.hex()))
        .set("state", Json::str(end.hex()))
        .set("sequence", Json::int(core.seq() as i64))
        .set("lots", Json::array(lots))
        .set("revoked", Json::Bool(true))
        .set("send_authority", Json::Bool(false)))
}
