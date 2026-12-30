//! Settled fill movements, original lots and margin flows at one replay cut.
//! Never assign book cash, book debt or opening inventory to an activation.
use super::*;
use myrmeon_core::{
    event::SpotFeePolicy,
    fixed::Cash,
    ids::{AssetId, NativeFillKey, Side},
    ledger::FillSettlement,
    perp::PerpSettlement,
};
use std::collections::BTreeMap;

mod postings;
pub(super) use postings::Burns;

fn mismatch() -> EconError {
    unavailable("HISTORY_CONTRACT_SETTLEMENT_MISMATCH")
}

#[derive(Default)]
struct Amounts(BTreeMap<AssetId, Cash>);

impl Amounts {
    fn add(&mut self, asset: &AssetId, delta: Cash) -> Result<()> {
        if !delta.is_zero() {
            let amount = self.0.entry(asset.clone()).or_insert(Cash::ZERO);
            *amount = amount.checked_add(delta)?;
        }
        Ok(())
    }

    fn rows(self) -> Json {
        Json::array(
            self.0
                .into_iter()
                .map(|(asset, amount)| {
                    Json::object()
                        .set("asset", Json::str(asset.as_str()))
                        .set("amount", Json::str(amount.to_canonical()))
                })
                .collect(),
        )
    }
}

#[derive(Default)]
struct Basis {
    qty: Cash,
    cost: Cash,
    fee: Cash,
}

impl Basis {
    fn add(&mut self, lot: &myrmeon_core::ledger::Lot) -> Result<()> {
        self.qty = self.qty.checked_add(lot.qty)?;
        self.cost = self.cost.checked_add(lot.cost)?;
        self.fee = self.fee.checked_add(lot.open_entry_fee()?)?;
        Ok(())
    }
}

#[derive(Default)]
struct Origin {
    held: Basis,
    elsewhere: Basis,
    transferred_out: Cash,
    returned: Cash,
}

impl Origin {
    fn row(self, asset: AssetId, quote: &AssetId) -> Json {
        let amount = |n: Cash| Json::str(n.to_canonical());
        Json::object()
            .set("asset", Json::str(asset.as_str()))
            .set("quote", Json::str(quote.as_str()))
            .set("held", amount(self.held.qty))
            .set("held_cost", amount(self.held.cost))
            .set("held_entry_fee", amount(self.held.fee))
            .set("elsewhere", amount(self.elsewhere.qty))
            .set("elsewhere_cost", amount(self.elsewhere.cost))
            .set("elsewhere_entry_fee", amount(self.elsewhere.fee))
            .set("transferred_out", amount(self.transferred_out))
            .set("returned", amount(self.returned))
    }
}

pub(super) fn project(
    core: &EconomicCore,
    owner: &CapitalOrderOwnership,
    orders: &[(&LogicalOrderId, &OrderEntry)],
    events: &[&DomainEvent],
    burns: &Burns,
) -> Result<Json> {
    let mut data = project_orders(core, &owner.strategy, orders, events, Some(burns))?;
    if core.is_perp() {
        data = data.set("funding", postings::funding(core, &owner.strategy, orders, events)?);
    }
    Ok(data.set("binding", owner.to_json()))
}

pub(super) fn project_orders(
    core: &EconomicCore,
    strategy_id: &myrmeon_core::ids::StrategyId,
    orders: &[(&LogicalOrderId, &OrderEntry)],
    events: &[&DomainEvent],
    burns: Option<&Burns>,
) -> Result<Json> {
    let config = core.config();
    let product = config.descriptor.product;
    let mut added = Cash::ZERO;
    let mut released = Cash::ZERO;
    let mut realized = Cash::ZERO;
    let book = core.ledger().strategy(strategy_id).ok_or_else(mismatch)?;
    let mut movements = Amounts::default();
    let mut fees = Amounts::default();
    let mut charges = Amounts::default();
    let mut due = Amounts::default();
    for (asset, balance) in book.assets.assets() {
        due.add(asset, balance.settlement_due)?;
    }
    let mut reserves = Amounts::default();
    let mut positions = Amounts::default();
    let mut pending = BTreeMap::new();
    let mut buys = BTreeMap::new();

    for &(id, order) in orders {
        if *id != order.id || &order.strategy != strategy_id || order.product != product {
            return Err(mismatch());
        }
        let base = core
            .instrument_base(&order.instrument)
            .ok_or_else(mismatch)?;
        reserves.add(&config.quote, order.reserved_cash)?;
        reserves.add(base, order.reserved_qty)?;
        if !order.reserved_fee.is_zero() {
            let SpotFeePolicy::Third { asset, .. } = &config.descriptor.spot_fees else {
                return Err(mismatch());
            };
            reserves.add(asset, order.reserved_fee)?;
        }
        for fill in &order.fills {
            let key = NativeFillKey {
                venue: order.venue.clone(),
                account: config.descriptor.account.clone(),
                instrument: order.instrument.clone(),
                native_trade_id: fill.native_trade_id.clone(),
            }
            .digest();
            if pending.insert(key, (order, fill, base)).is_some() {
                return Err(mismatch());
            }
        }
    }

    // Use the recorded settlement even when native consideration differs
    // from rounded price times quantity. A sale credits net proceeds.
    for event in events {
        if event.event_type != DomainEventType::FillApplied {
            continue;
        }
        let key = event.fill_ref.ok_or_else(mismatch)?;
        let Some((order, fill, base)) = pending.remove(&key) else {
            continue;
        };
        if event.order_ref != Some(order.id) {
            return Err(mismatch());
        }
        if product == Product::Perpetual {
            let settlement = PerpSettlement::from_json(
                event.payload.get("perp_settlement").ok_or_else(mismatch)?,
            )?;
            if settlement.fee != fill.fee
                || settlement.margin_added.is_negative()
                || settlement.margin_released.is_negative()
                || settlement.fee.is_negative()
                || (!fill.fee.is_zero() && fill.fee_asset != config.quote)
                || event.payload.get("settlement").is_some()
            {
                return Err(mismatch());
            }
            // Margin changes collateral location, not equity. Report both legs
            // separately and never assign a shared position to this contract.
            added = added.checked_add(settlement.margin_added)?;
            released = released.checked_add(settlement.margin_released)?;
            realized = realized.checked_add(settlement.realized_pnl)?;
            fees.add(&config.quote, settlement.fee)?;
            movements.add(
                &config.quote,
                settlement.realized_pnl.checked_sub(settlement.fee)?,
            )?;
            continue;
        }
        let settled =
            FillSettlement::from_json(event.payload.get("settlement").ok_or_else(mismatch)?)?;
        fees.add(&fill.fee_asset, fill.fee)?;
        // A TRADE_FEE witness confirms the fill. Only a separately posted
        // charge changes this total. Do not rewrite the original cash flow.
        charges.add(&fill.fee_asset, fill.fee)?;
        let (held, charged) = core.separate_quote_fee(order.id, key);
        charges.add(&config.quote, charged)?;
        reserves.add(&config.quote, held)?;
        if fill.fee_asset != config.quote {
            movements.add(&fill.fee_asset, fill.fee.checked_neg()?)?;
        }
        match order.side {
            Side::Buy => {
                movements.add(base, fill.qty)?;
                movements.add(
                    &config.quote,
                    settled.cost_basis.checked_add(settled.fee)?.checked_neg()?,
                )?;
                buys.insert(key, (base, &order.instrument, fill.qty));
            }
            Side::Sell => {
                movements.add(base, fill.qty.checked_neg()?)?;
                movements.add(
                    &config.quote,
                    settled.cost_basis.checked_add(settled.realized_pnl)?,
                )?;
            }
        }
    }
    if !pending.is_empty() {
        return Err(mismatch());
    }

    if product == Product::Perpetual {
        return Ok(Json::object()
            .set("product", Json::str(product.as_str()))
            .set("net_movements", movements.rows())
            .set("remaining_lots", Json::array(vec![]))
            .set("fill_fees", fees.rows())
            .set("book_settlement_amounts", due.rows())
            .set(
                "book_settlement_due",
                Json::Bool(book.assets.has_settlement_due()),
            )
            .set("order_reserves", reserves.rows())
            .set(
                "perpetual",
                Json::object()
                    .set("quote", Json::str(config.quote.as_str()))
                    .set("margin_added", Json::str(added.to_canonical()))
                    .set("margin_released", Json::str(released.to_canonical()))
                    .set("realized_pnl", Json::str(realized.to_canonical())),
            ));
    }

    // FIFO sales and outbound transfers can shrink the original lots.
    // An inbound lot retains its old fill key and cannot become a new buy.
    let mut origins = BTreeMap::<AssetId, Origin>::new();
    if !buys.is_empty() {
        for (strategy, ledger) in core.ledger().strategies() {
            for lot in &ledger.lots {
                let Some((base, _, left)) = lot.fill_ref.and_then(|key| buys.get_mut(&key)) else {
                    continue;
                };
                if &lot.asset != *base || !lot.qty.is_positive() || lot.qty > *left {
                    return Err(mismatch());
                }
                *left = left.checked_sub(lot.qty)?;
                let origin = origins.entry(lot.asset.clone()).or_default();
                if strategy == strategy_id {
                    positions.add(base, lot.qty)?;
                    origin.held.add(lot)?;
                } else {
                    origin.elsewhere.add(lot)?;
                }
            }
        }
        // Count boundary crossings, not the current balance or movements
        // between two other books. A returned lot can move out again.
        for transfer in core.capital().position_transfers() {
            let incoming = &transfer.destination_strategy == strategy_id;
            for source in &transfer.sources {
                if !incoming && &source.source_strategy != strategy_id {
                    continue;
                }
                for leg in &source.legs {
                    let Some(&(base, instrument, _)) = buys.get(&leg.fill_ref) else {
                        continue;
                    };
                    if &transfer.asset != base || &transfer.instrument != instrument {
                        return Err(mismatch());
                    }
                    let origin = origins.entry(base.clone()).or_default();
                    let total = if incoming {
                        &mut origin.returned
                    } else {
                        &mut origin.transferred_out
                    };
                    *total = total.checked_add(leg.quantity)?;
                }
            }
        }
    }
    let inventory = origins
        .into_iter()
        .map(|(asset, row)| row.row(asset, &config.quote))
        .collect();
    let mut data = Json::object();
    if product == Product::PredictionClaim {
        if let Some(burns) = burns {
            data = data.set("redemption", burns.project(core, strategy_id, events, &mut buys)?);
        }
    }
    Ok(data
        .set("product", Json::str(product.as_str()))
        .set("net_movements", movements.rows())
        .set("remaining_lots", positions.rows())
        .set("fill_fees", fees.rows())
        .set("recorded_charges", charges.rows())
        .set("book_settlement_amounts", due.rows())
        .set("origin_inventory", Json::array(inventory))
        .set("order_reserves", reserves.rows())
        .set(
            "book_settlement_due",
            Json::Bool(book.assets.has_settlement_due()),
        ))
}
