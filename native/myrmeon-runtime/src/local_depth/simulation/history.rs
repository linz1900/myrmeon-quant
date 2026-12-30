//! Rebuild only the private simulated counterparty from authenticated history.
use myrmeon_core::{
    event::{ApprovedOrderRef, SpotFeePolicy, VenueReport, VenueReportKind},
    ids::Product,
    simulation::{SimVenueState, VenueTrade},
    time::LogicalTime,
    Cash, EconError, Mode, Qty, Result,
};

/// The caller authenticates the original order and response, applies the
/// historical market rows in sequence and discards the staging venue on error.
/// Nothing here creates a new submission, report for Core or trading authority.
pub(crate) fn restore_response(
    venue: &mut SimVenueState,
    order: &ApprovedOrderRef,
    reports: &[VenueReport],
    at: &LogicalTime,
) -> Result<()> {
    if !matches!(order.mode, Mode::Backtest | Mode::Paper)
        || order.product != Product::Spot
        || order.buy_budget.is_some()
        || order.native_order.is_some()
        || order.perp_estimate.is_some()
        || order.perp_options != Default::default()
        || order.close_authority_ref.is_some()
        || venue.fee_policy != SpotFeePolicy::Quote
        || venue.base == venue.quote
    {
        return Err(EconError::Unsupported(
            "expected ordinary local quote-fee Spot IOC",
        ));
    }
    let client = order.client_order_id.as_str();
    if venue.seen_client_orders.contains_key(client) {
        return Err(EconError::DuplicateConflict { key: client.into() });
    }
    let mismatch = || EconError::Conflict {
        what: "local Spot IOC response differs from history",
    };
    let venue_order = format!("{}o{}", venue.venue.as_str(), venue.next_order_id);
    if order.venue != venue.venue
        || order.instrument != venue.instrument
        || at.ticks_ns < 0
        || venue
            .trades
            .last()
            .is_some_and(|trade| trade.at_ns > at.ticks_ns)
        || reports.iter().any(|r| {
            r.venue != venue.venue
                || r.account != venue.account
                || r.instrument != venue.instrument
                || r.client_order_id != client
                || r.venue_order_id != venue_order
                || r.claim_position.is_some()
                || r.fee_asset != venue.quote
                || r.time != *at
                || r.provenance != "sim-venue"
        })
    {
        return Err(mismatch());
    }

    let mut rows = reports.iter();
    let control = |row: &VenueReport, kind, qty| {
        row.kind == kind
            && row.qty == qty
            && row.price == order.price
            && row.fee == Cash::ZERO
            && row.gross_quote.is_none()
            && row.native_trade_id.is_none()
    };
    if !rows
        .next()
        .is_some_and(|r| control(r, VenueReportKind::Accepted, Qty::ZERO))
    {
        return Err(mismatch());
    }

    let outcome = venue
        .markets
        .get(&venue.instrument)
        .ok_or_else(mismatch)?
        .quote_spot_ioc(
            order.side,
            order.price,
            order.qty,
            &venue.fees,
            &venue.fee_policy,
        )?;
    let mut base = venue.ledger.unallocated(&venue.base);
    let mut quote = venue.ledger.unallocated(&venue.quote);
    let mut filled = Qty::ZERO;
    let mut next_trade = venue.next_trade_id;
    let mut trades = Vec::new();
    for fill in outcome.fills {
        // A shortage on the first level fails the original IOC. Only a
        // funded prefix can terminate early with a cumulative cancellation.
        (base, quote) =
            match venue.balances_after_fill(
                &venue.base,
                order.side,
                &fill,
                &venue.quote,
                base,
                quote,
            ) {
                Ok(balances) => balances,
                Err(
                    EconError::InsufficientInventory { .. } | EconError::InsufficientFunds { .. },
                ) if filled.is_positive() => break,
                Err(err) => return Err(err),
            };
        filled = filled.checked_add(fill.qty)?;
        let kind = if filled == order.qty {
            VenueReportKind::Filled
        } else {
            VenueReportKind::PartiallyFilled
        };
        let trade_id = format!("{}t{}", venue.venue.as_str(), next_trade);
        let row = rows.next().ok_or_else(mismatch)?;
        if row.kind != kind
            || row.native_trade_id.as_ref() != Some(&trade_id)
            || row.qty != fill.qty
            || row.price != fill.price
            || row.fee != fill.fee
            || row.gross_quote != Some(fill.principal)
        {
            return Err(mismatch());
        }
        next_trade = next_trade
            .checked_add(1)
            .ok_or(EconError::Overflow("local trade id"))?;
        trades.push(VenueTrade {
            claim_position: None,
            gross_quote: row.gross_quote,
            instrument: Some(row.instrument.clone()),
            fee_asset: Some(row.fee_asset.clone()),
            venue_order_id: row.venue_order_id.clone(),
            client_order_id: row.client_order_id.clone(),
            native_trade_id: trade_id,
            side: order.side,
            qty: row.qty,
            price: row.price,
            fee: row.fee,
            at_ns: row.time.ticks_ns,
        });
    }
    if filled != order.qty
        && !rows
            .next()
            .is_some_and(|r| control(r, VenueReportKind::Canceled, filled))
    {
        return Err(mismatch());
    }
    if rows.next().is_some() {
        return Err(mismatch());
    }

    let next_order = venue
        .next_order_id
        .checked_add(1)
        .ok_or(EconError::Overflow("local order id"))?;
    let book = venue
        .markets
        .get_mut(&venue.instrument)
        .ok_or_else(mismatch)?;
    for trade in &trades {
        book.consume_fill(trade.side, trade.price, trade.qty)?;
    }
    venue.ledger.install_unallocated(&venue.base, base)?;
    venue.ledger.install_unallocated(&venue.quote, quote)?;
    venue.trades.extend(trades);
    venue.next_order_id = next_order;
    venue.next_trade_id = next_trade;
    venue.seen_client_orders.insert(client.into(), venue_order);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::{
        event::Level, ids::Side, simulation::FeeSchedule, time::TimelineId, Bps, ClientOrderId,
        Digest, LogicalOrderId, Price,
    };

    fn fixture(inventory: &str, limit: &str) -> (SimVenueState, ApprovedOrderRef, LogicalTime) {
        let mut venue = SimVenueState::new(
            "local".parse().unwrap(),
            "pool".parse().unwrap(),
            "pair".parse().unwrap(),
            "BASE".parse().unwrap(),
            "QUOTE".parse().unwrap(),
            Cash::parse(inventory).unwrap(),
            Cash::ZERO,
            FeeSchedule {
                taker_bps: Bps::new(10).unwrap(),
            },
        );
        let ask = |price| Level {
            price: Price::parse(price).unwrap(),
            qty: Qty::parse("1").unwrap(),
        };
        venue
            .apply_market(vec![], vec![ask("10"), ask("11")], None)
            .unwrap();
        let order = ApprovedOrderRef {
            venue: venue.venue.clone(),
            instrument: venue.instrument.clone(),
            mode: Mode::Paper,
            product: Product::Spot,
            side: Side::Buy,
            price: Price::parse(limit).unwrap(),
            qty: Qty::parse("2").unwrap(),
            client_order_id: ClientOrderId::new("local", 1).unwrap(),
            domain: "cash".parse().unwrap(),
            strategy_instance: "strategy".parse().unwrap(),
            logical_order_id: LogicalOrderId(Digest::of(b"order")),
            logical_payload_digest: Digest::of(b"decision"),
            economic_revision: 1,
            deadline_mono_ns: 10,
            auth_generation: 1,
            risk_contract_version: "local".into(),
            reserved_cash: Cash::parse("23").unwrap(),
            reserved_qty: Qty::ZERO,
            reserved_fee: Cash::ZERO,
            perp_options: Default::default(),
            buy_budget: None,
            native_order: None,
            perp_estimate: None,
            close_authority_ref: None,
        };
        (
            venue,
            order,
            LogicalTime::new(TimelineId::new("test").unwrap(), 3),
        )
    }

    fn original(
        venue: &mut SimVenueState,
        order: &ApprovedOrderRef,
        at: &LogicalTime,
    ) -> Vec<VenueReport> {
        venue
            .submit_ioc(
                &order.client_order_id,
                order.side,
                order.price,
                order.qty,
                at.clone(),
            )
            .unwrap()
    }

    #[test]
    fn full_partial_unfunded_tail_and_zero_fill_restore_the_same_state() {
        for (inventory, limit) in [("2", "11"), ("2", "10"), ("1", "11"), ("2", "9")] {
            let (mut staged, order, at) = fixture(inventory, limit);
            let mut expected = staged.clone();
            let reports = original(&mut expected, &order, &at);
            restore_response(&mut staged, &order, &reports, &at).unwrap();
            assert_eq!(staged.ledger, expected.ledger);
            assert_eq!(staged.trades, expected.trades);
            assert_eq!(staged.next_trade_id, expected.next_trade_id);
            assert_eq!(staged.next_order_id, expected.next_order_id);
            assert_eq!(staged.seen_client_orders, expected.seen_client_orders);
            let best =
                |v: &SimVenueState| v.markets[&v.instrument].best_remaining_price(order.side);
            assert_eq!(best(&staged), best(&expected));
            assert!(restore_response(&mut staged, &order, &reports, &at).is_err());
        }
    }

    #[test]
    fn rejects_omissions_reordering_and_economic_or_identity_changes() {
        let (venue, order, at) = fixture("2", "11");
        let reports = original(&mut venue.clone(), &order, &at);
        let reject = |rows: &[VenueReport]| {
            assert!(restore_response(&mut venue.clone(), &order, rows, &at).is_err())
        };
        for i in 0..reports.len() {
            let mut copy = reports.clone();
            copy.remove(i);
            reject(&copy);
        }
        let edits: &[fn(&mut Vec<VenueReport>)] = &[
            |r| r.swap(1, 2),
            |r| r.push(r[2].clone()),
            |r| r[1].fee = Cash::ZERO,
            |r| r[2].gross_quote = None,
            |r| r[2].native_trade_id = r[1].native_trade_id.clone(),
            |r| r[1].fee_asset = "BASE".parse().unwrap(),
            |r| r[0].time.ticks_ns += 1,
            |r| r[2].price = r[1].price,
        ];
        for edit in edits {
            let mut copy = reports.clone();
            edit(&mut copy);
            reject(&copy);
        }
        let (limited, _, _) = fixture("1", "11");
        let mut partial = original(&mut limited.clone(), &order, &at);
        // Early cancellation is invalid when both levels were funded.
        reject(&partial);
        let cancel = partial.pop().unwrap();
        assert!(restore_response(&mut limited.clone(), &order, &partial, &at).is_err());
        partial.push(VenueReport {
            qty: Qty::ZERO,
            ..cancel
        });
        assert!(restore_response(&mut limited.clone(), &order, &partial, &at).is_err());
        let (mut empty, _, _) = fixture("0", "11");
        assert!(matches!(
            restore_response(&mut empty, &order, &reports, &at),
            Err(EconError::InsufficientInventory { .. })
        ));
    }
}
