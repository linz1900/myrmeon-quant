//! Offline acceptance for handing existing Polymarket inventory to a
//! continuous strategy on the same account. Every quantity and price below is
//! a synthetic fixture: nothing here is a product default or live proposal.
use super::*;
use myrmeon_core::event::Action;

#[path = "position_transfer/ownership.rs"]
mod ownership;

#[path = "position_transfer/independent.rs"]
mod independent;

const NEW: &str = "steelers-sell";

const OLD: &str = "steelers-five";

/// The synthetic Polymarket wallet of `poly_recovery::wallet`, with a venue
/// minimum order notional small enough for the illustrative 15 x 0.012 order.
fn wallet(mode: Mode) -> Fixture {
    wallet_with_limit(mode, None)
}

fn wallet_with_limit(mode: Mode, limit: Option<&str>) -> Fixture {
    let mut f = spot_core();
    let mut cfg = config(Product::PredictionClaim, "PM.YES");
    if let Some(limit) = limit {
        cfg.risk_contract_version = myrmeon_core::core::POSITION_RISK_VERSION.into();
        cfg.limits.max_position_notional = cash(limit);
    }
    cfg.descriptor.mode = mode;
    cfg.descriptor.venue = VenueId::new("polymarket").unwrap();
    cfg.base = asset("PM.YES");
    cfg.quote = asset("pUSD");
    cfg.descriptor.settlement_assets = vec![asset("PM.YES"), asset("pUSD")];
    cfg.limits.min_order_notional = cash("0.01");
    f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
    f.strategy = strategy("desk-tickets");
    f.core
        .install_balance(&asset("pUSD"), cash("1000"))
        .unwrap();
    f.core
        .allocate(&f.strategy, &asset("pUSD"), cash("1000"))
        .unwrap();
    f
}

fn authority_for(mode: Mode, strategies: &[&str], generation: i64, expires_at_ms: i64, limit: &str) -> Json {
    let grant = grant_mode(limit, limit, false, mode)
        .set("command_id", Json::str("grant-test"))
        .set("grant_generation", Json::int(generation))
        .set("expires_at_ms", Json::int(expires_at_ms));
    let source = grant
        .get("principal_source")
        .unwrap()
        .clone()
        .set("rotation_tasks", Json::array(vec![]))
        .set("venue", Json::str("polymarket"))
        .set("product", Json::str("PREDICTION_CLAIM"))
        .set("settlement_asset", Json::str("pUSD"))
        .set(
            "strategies_by_task",
            Json::object().set(
                "main-task",
                Json::array(strategies.iter().map(|id| Json::str(*id)).collect()),
            ),
        );
    grant.set("principal_source", source)
}

fn transfer_position(
    id: &str,
    destination_strategy: &str,
    destination_allocation: &str,
    task: &str,
    sources: &[(&str, &str)],
    revision: u64,
) -> Json {
    command(id, "TRANSFER_POSITION")
        .set("task_id", Json::str(task))
        .set("allocation_id", Json::str(destination_allocation))
        .set("strategy_id", Json::str(destination_strategy))
        .set("instrument", Json::str("PM.YES"))
        .set("asset", Json::str("PM.YES"))
        .set("financial_revision", Json::int(revision as i64))
        .set(
            "sources",
            Json::array(
                sources
                    .iter()
                    .map(|(source, quantity)| {
                        Json::object()
                            .set("source_strategy", Json::str(*source))
                            .set("quantity", Json::str(*quantity))
                    })
                    .collect(),
            ),
        )
}

fn claim_quantity(f: &Fixture, owner: &str) -> Cash {
    f.core
        .ledger()
        .strategy(&strategy(owner))
        .map(|book| book.assets.balance(&asset("PM.YES")).free)
        .unwrap_or_default()
}

fn quote_cash(f: &Fixture, owner: &str) -> Cash {
    f.core
        .ledger()
        .strategy(&strategy(owner))
        .map(|book| book.assets.balance(&asset("pUSD")).free)
        .unwrap_or_default()
}

fn claim_fill(
    f: &mut Fixture,
    order: &ApprovedOrderRef,
    qty: &str,
    price: &str,
    fee: &str,
    trade: &str,
) {
    let mut report = fill_report(
        f,
        order,
        VenueReportKind::Filled,
        qty,
        price,
        fee,
        trade,
        "PM.YES",
    );
    report.venue = order.venue.clone();
    report.fee_asset = asset("pUSD");
    report.gross_quote = Some(
        Price::parse(price)
            .unwrap()
            .mul_qty_floor(Qty::parse(qty).unwrap())
            .unwrap(),
    );
    for _ in 0..2 {
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    }
}

/// Strategy-origin claim buy/sell on the Polymarket claim book.
fn claim_proposal(
    f: &Fixture,
    owner: &str,
    slot: u32,
    side: Side,
    price: &str,
    qty: &str,
) -> myrmeon_core::event::DecisionProposal {
    let mut proposal = make_proposal(
        f,
        &strategy(owner),
        slot,
        side,
        price,
        qty,
        Product::PredictionClaim,
        "PM.YES",
    );
    if let Action::PlaceIoc { venue, .. } = &mut proposal.actions[0] {
        *venue = VenueId::new("polymarket").unwrap();
    }
    proposal.trigger_key.mode = f.core.config().descriptor.mode;
    proposal.decision_key.trigger_digest = proposal.trigger_key.digest();
    if proposal.trigger_key.mode.uses_native_venue() {
        proposal.actions = vec![Action::PlaceNative {
            venue: VenueId::new("polymarket").unwrap(),
            instrument: InstrumentId::new("PM.YES").unwrap(),
            product: Product::PredictionClaim,
            side,
            price: Price::parse(price).unwrap(),
            qty: Qty::parse(qty).unwrap(),
            total_pusd: None,
            reduce_only: false,
            native_order: myrmeon_core::native_order::NativeOrder {
                order_type: "GTC".into(),
                ..Default::default()
            },
        }];
    }
    proposal
}

fn claim_trade(
    f: &mut Fixture,
    owner: &str,
    slot: u32,
    side: Side,
    qty: &str,
    price: &str,
    fee: &str,
) -> DecisionReceipt {
    let proposal = claim_proposal(f, owner, slot, side, price, qty);
    let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let order = &receipt.order_refs[0];
    claim_fill(
        f,
        order,
        qty,
        price,
        fee,
        &format!("{owner}-{slot}"),
    );
    receipt
}

/// Manual (personal) claim purchase. The book is the account's personal
/// `desk-tickets` book and is not a capital allocation.
fn manual_claim_buy(
    f: &mut Fixture,
    id: &str,
    qty: &str,
    price: &str,
    fee: &str,
    writer_sequence: u64,
) -> ApprovedOrderRef {
    let terms = Json::parse(
        r#"{"schema":"myrmeon-order-request/2","account_scope":"acct-sim",
        "book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,
        "request_id":"manual","deadline_ns":"60000000000","wait_policy":"NO_WAIT",
        "order":{"venue":"polymarket","product":"PREDICTION_CLAIM","instrument":"PM.YES","side":"BUY",
        "order_type":"GTC","quantity_kind":"SHARES","quantity":"5","price":"0.5","fee_upper_bps":1000}}"#,
    )
    .unwrap()
    .set("request_id", Json::str(id))
    .set(
        "order",
        Json::parse(
            r#"{"venue":"polymarket","product":"PREDICTION_CLAIM","instrument":"PM.YES","side":"BUY",
        "order_type":"GTC","quantity_kind":"SHARES","quantity":"5","price":"0.5","fee_upper_bps":1000}"#,
        )
        .unwrap()
        .set("quantity", Json::str(qty))
        .set("price", Json::str(price)),
    );
    let confirm = Json::object()
        .set("request_id", Json::str(id))
        .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
    f.core
        .submit_personal_request(&terms, &confirm, &f.logical, &f.mono)
        .unwrap();
    let order = f
        .core
        .admit_personal_request(
            id,
            &f.strategy,
            1,
            Price::parse(price).unwrap(),
            &Default::default(),
            &f.logical,
            &f.mono,
        )
        .unwrap();
    if order.is_none() {
        panic!("manual admission refused: {:?}", f.core.personal_request(id).unwrap());
    }
    let order = order.unwrap();
    f.core
        .install_transport_fact(
            &transport_start(f, &order, "manual-writer", writer_sequence),
            &f.logical,
            &f.mono,
        )
        .unwrap();
    claim_fill(f, &order, qty, price, fee, id);
    order
}

/// Build the synthetic 15-share opening: three filled buys of five, two
/// manual and one `steelers-five`, then the old grant expires.
fn fifteen_share_opening(f: &mut Fixture) {
    committed(
        f,
        authority_for(
            Mode::LiveControlled,
            &["A", "B", "C", OLD],
            1,
            1_000,
            "500",
        ),
    );
    committed(f, allocate("five-alloc", OLD, "300", "main-task"));
    committed(f, activate("five-run", OLD, 1, None));
    claim_trade(f, OLD, 1, Side::Buy, "5", "0.4", "0.02");
    manual_claim_buy(f, "manual-one", "5", "0.45", "0.02", 1);
    manual_claim_buy(f, "manual-two", "5", "0.5", "0.02", 2);
    assert_eq!(claim_quantity(f, "desk-tickets"), cash("10"));
    assert_eq!(claim_quantity(f, OLD), cash("5"));
    assert_eq!(f.core.ledger().total(&asset("PM.YES")).unwrap(), cash("15"));
    assert_eq!(f.core.capital().trading_limit(f.core.capital().allocation(OLD).unwrap()).unwrap(), cash("300"));
    // The venue total is 15. The prior authorization reaches its deadline.
    assert!(f
        .core
        .observe_grant_expiry(1_000, &f.logical, &f.mono)
        .unwrap());
    assert!(f.core.capital().grant_expired());
    assert!(f
        .core
        .capital()
        .active_contract(&strategy(OLD), 1_000)
        .is_none());
}

fn renewed_grant() -> Json {
    authority_for(Mode::LiveControlled, &["A", "B", "C", OLD, NEW], 2, 100_000, "500")
        .set("command_id", Json::str("grant-renew"))
}

#[test]
fn fifteen_share_position_transfer_accepts_recovery_and_continuous_sell() {
    let mut f = wallet(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    fifteen_share_opening(&mut f);

    // The expired grant cannot post a transfer or activate a contract.
    let stale = transfer_position(
        "early",
        NEW,
        NEW,
        "main-task",
        &[("desk-tickets", "10"), (OLD, "5")],
        f.core.financial_revision(),
    );
    assert!(submit(&mut f, stale.clone()).is_err());
    assert!(submit(&mut f, activate("early-run", NEW, 1, None)).is_err());

    committed(&mut f, renewed_grant());
    assert!(!f.core.capital().grant_expired());
    assert_eq!(f.core.capital().grant().unwrap().generation, 2);

    // A stale financial revision is refused; a wrong source quantity cannot
    // silently shrink. Nothing moves on a rejected command.
    let before = f.core.to_state_json();
    let mut wrong_revision = stale.clone();
    wrong_revision = wrong_revision
        .set("command_id", Json::str("stale-review"))
        .set("grant_generation", Json::int(2))
        .set("financial_revision", Json::int(1));
    assert!(submit(&mut f, wrong_revision).is_err());
    let mut too_much = transfer_position(
        "too-much",
        NEW,
        NEW,
        "main-task",
        &[("desk-tickets", "10"), (OLD, "5.00000001")],
        f.core.financial_revision(),
    );
    too_much = too_much.set("grant_generation", Json::int(2)).set(
        "sources",
        Json::array(vec![
            Json::object()
                .set("source_strategy", Json::str("desk-tickets"))
                .set("quantity", Json::str("10")),
            Json::object()
                .set("source_strategy", Json::str(OLD))
                .set("quantity", Json::str("5.00000001")),
        ]),
    );
    assert!(submit(&mut f, too_much).is_err());
    assert_eq!(f.core.to_state_json(), before);

    let revision = f.core.financial_revision();
    assert!(revision > 0);
    let cash_before_transfer = [quote_cash(&f, "desk-tickets"), quote_cash(&f, OLD)];
    let command = transfer_position(
        "takeover",
        NEW,
        NEW,
        "main-task",
        &[("desk-tickets", "10"), (OLD, "5")],
        revision,
    )
    .set("grant_generation", Json::int(2));
    let receipt = pending(&mut f, command.clone());
    assert_eq!(
        receipt.effect.get("position_transfer").unwrap().str_field("quantity").unwrap(),
        "15"
    );
    // One atomic event: both sources were debited and the destination credited.
    assert_eq!(claim_quantity(&f, "desk-tickets"), cash("0"));
    assert_eq!(claim_quantity(&f, OLD), cash("0"));
    assert_eq!(claim_quantity(&f, NEW), cash("15"));
    assert_eq!(quote_cash(&f, NEW), cash("0"));
    assert_eq!(f.core.ledger().total(&asset("PM.YES")).unwrap(), cash("15"));
    let destination = f.core.capital().allocation(NEW).unwrap();
    assert_eq!(destination.principal, cash("0"));
    assert_eq!(destination.task_id, "main-task");
    assert_eq!(destination.bound_instrument.as_ref().unwrap().as_str(), "PM.YES");
    assert!(destination.revolving.is_some());
    assert_eq!(destination.net_inflow().unwrap(), cash("0"));
    // The transfer is not profit and creates no cash or spending capacity.
    assert_eq!(destination.revolving.as_ref().unwrap().net, cash("0"));
    assert_eq!(f.core.capital().trading_limit(destination).unwrap(), cash("0"));
    assert_eq!(
        f.core.capital().position_transfers().count(),
        1
    );
    assert_eq!(
        f.core.capital().position_transfer_flows(&strategy(NEW)).unwrap().cost_in,
        cash("6.75")
    );
    assert_eq!(
        f.core.capital().position_transfer_flows(&strategy(NEW)).unwrap().fee_in,
        cash("0.06")
    );

    // A pending transfer reserves the whole command: no second capital write
    // and no new order may spend either side until the Journal ACK.
    assert!(submit(&mut f, command.clone()).is_ok());
    assert!(submit(&mut f, allocate("blocked", "A", "1", "main-task")).is_err());
    let checkpoint = f.core.to_state_json();
    let restored = EconomicCore::from_state_json(&checkpoint).unwrap();
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    let mut log = f.core.drain_events();
    let mut recovered = EconomicCore::from_state_json(&checkpoint).unwrap();
    ack(&mut f, &receipt);
    assert_eq!(
        recovered
            .ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id)
            .unwrap()
            .as_ref(),
        Some(&receipt)
    );
    assert_eq!(recovered.semantic_digest(), f.core.semantic_digest());
    log.extend(f.core.drain_events());
    let cut = f.core.compact_recovery_image().unwrap();
    assert_eq!(
        EconomicCore::from_recovery_image(cut)
            .unwrap()
            .semantic_digest(),
        f.core.semantic_digest()
    );

    // A snapshot restored before the ACK, with only the ACK supplied later,
    // reaches the same durable state. A cold replay from the opening does too.
    let post = f.core.to_state_json();
    let replayable = EconomicCore::from_state_json(&post).unwrap();
    assert_eq!(replayable.semantic_digest(), f.core.semantic_digest());

    // The continuous takeover contract is allowed on zero cash: its basis is
    // the transferred inventory, not an artificial principal balance.
    committed(
        &mut f,
        activate("sell-run", NEW, 1, None).set("grant_generation", Json::int(2)),
    );
    log.extend(f.core.drain_events());
    assert!(f
        .core
        .capital()
        .active_contract(&strategy(NEW), 100)
        .is_some());
    assert!(f
        .core
        .capital()
        .confirmed_contract(&strategy(OLD))
        .is_none());

    // Sell exactly 15 once at the illustrative limit 0.012. With no cash the
    // ordinary sell admission and base-shares reservation still apply.
    let receipt = claim_trade(&mut f, NEW, 2, Side::Sell, "15", "0.012", "0.00018");
    assert_eq!(receipt.order_refs.len(), 1);
    assert_eq!(receipt.order_refs[0].qty, Qty::parse("15").unwrap());
    assert_eq!(receipt.order_refs[0].price, Price::parse("0.012").unwrap());
    assert_eq!(claim_quantity(&f, NEW), cash("0"));
    let sold = f.core.ledger().total(&asset("pUSD")).unwrap();
    assert_eq!(
        sold,
        cash("1000")
            .checked_sub(cash("6.75"))
            .unwrap()
            .checked_sub(cash("0.06"))
            .unwrap()
            .checked_add(cash("0.18"))
            .unwrap()
            .checked_sub(cash("0.00018"))
            .unwrap()
    );

    let view = f.core.capital_book_view(&strategy(NEW), &Default::default()).unwrap();
    assert_eq!(view.str_field("deployed_capital").unwrap(), "0");
    assert_eq!(view.str_field("trading_limit").unwrap(), "0");
    let a = f.core.capital().allocation(NEW).unwrap();
    // Equity is exhausted: proceeds 0.18 minus 6.00 cost minus 0.06 entry fee
    // minus 0.00018 sell fee.
    let loss = cash("6.75")
        .checked_sub(cash("0.18"))
        .unwrap()
        .checked_add(cash("0.06"))
        .unwrap()
        .checked_add(cash("0.00018"))
        .unwrap();
    assert_eq!(a.revolving.as_ref().unwrap().net, loss.checked_neg().unwrap());
    assert_eq!(a.revolving.as_ref().unwrap().loss, Cash::ZERO);
    assert_eq!(a.revolving.as_ref().unwrap().deficit, loss);
    assert!(f.core.reviewed_desk_return(NEW, cash("0.01")).is_err());
    let blocked = give_back("deficit-exit", NEW, "0")
        .set("grant_generation", Json::int(2)).set("other_cash", Json::str("0.01"));
    deny_at(&mut f, blocked, 600);
    let performance = f.core.realized_performance(&strategy(NEW)).unwrap();
    assert_eq!(
        performance.str_field("net_realized_pnl").unwrap(),
        loss.checked_neg().unwrap().to_canonical()
    );
    assert_eq!(
        performance.str_field("realized_buy_fees").unwrap(),
        "0.06"
    );
    assert_eq!(
        performance.str_field("realized_sell_fees").unwrap(),
        "0.00018"
    );
    // The former holders keep their original realized results: the transfer
    // created no profit or fee in either source book.
    for (index, owner) in ["desk-tickets", OLD].into_iter().enumerate() {
        assert_eq!(quote_cash(&f, owner), cash_before_transfer[index]);
        let perf = f.core.realized_performance(&strategy(owner)).unwrap();
        assert_eq!(perf.str_field("realized_buy_fees").unwrap(), "0");
        assert_eq!(perf.str_field("net_realized_pnl").unwrap(), "0");
    }
    // Everything still restores from snapshots and replays from the opening.
    let final_state = f.core.to_state_json();
    assert_eq!(
        EconomicCore::from_state_json(&final_state)
            .unwrap()
            .semantic_digest(),
        f.core.semantic_digest()
    );
    log.extend(f.core.drain_events());
    replay_history(&f, &opening, &log);
}

#[test]
fn partial_split_return_and_repeated_fills_conserve_basis_across_books() {
    let mut f = wallet(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(
        &mut f,
        authority_for(Mode::LiveControlled, &["A", "B", "C", OLD, NEW], 1, 100_000, "500"),
    );
    committed(&mut f, allocate("five-alloc", OLD, "300", "main-task"));
    committed(&mut f, activate("five-run", OLD, 1, None));
    // One fill of 10 shares with a single buy fee. Splitting it must split the
    // fee basis exactly, including the rounding remainder.
    claim_trade(&mut f, OLD, 1, Side::Buy, "10", "0.4", "0.05");
    let original_fee = f
        .core
        .ledger()
        .strategy(&strategy(OLD))
        .unwrap()
        .lots
        .iter()
        .map(|lot| lot.open_entry_fee().unwrap())
        .fold(Cash::ZERO, |a, b| a.checked_add(b).unwrap());
    assert_eq!(original_fee, cash("0.05"));
    let original_cost = f.core.ledger().strategy(&strategy(OLD)).unwrap().lot_cost(&asset("PM.YES")).unwrap();
    assert_eq!(original_cost, cash("4"));

    // Move 4 to NEW and keep 6 in OLD. Then split NEW again to A, and return
    // a fragment to OLD, merging two fragments of the same original fill.
    let revision = f.core.financial_revision();
    committed(
        &mut f,
        transfer_position("first", NEW, NEW, "main-task", &[(OLD, "4")], revision),
    );
    assert_eq!(claim_quantity(&f, OLD), cash("6"));
    assert_eq!(claim_quantity(&f, NEW), cash("4"));
    let revision = f.core.financial_revision();
    committed(
        &mut f,
        transfer_position("second", "A", "A", "main-task", &[(NEW, "1"), (OLD, "2")], revision),
    );
    assert_eq!(claim_quantity(&f, OLD), cash("4"));
    assert_eq!(claim_quantity(&f, NEW), cash("3"));
    assert_eq!(claim_quantity(&f, "A"), cash("3"));
    let revision = f.core.financial_revision();
    committed(
        &mut f,
        transfer_position("return", NEW, NEW, "main-task", &[("A", "3")], revision),
    );
    assert_eq!(claim_quantity(&f, "A"), cash("0"));
    assert_eq!(claim_quantity(&f, NEW), cash("6"));
    // A now has two lots from the same original fill: original chunk and the
    // returned fragment. The old strict unique-fill check must accept both.
    let new_lots = f.core.ledger().strategy(&strategy(NEW)).unwrap().lots.clone();
    assert_eq!(new_lots.iter().filter(|lot| &lot.asset == &asset("PM.YES")).count(), 3);
    assert!(new_lots.iter().all(|lot| lot.fill_ref.is_some()));
    // Combined surviving quantity and unamortized fee never exceed the fill.
    let open = f.core.ledger().strategies().try_fold(Cash::ZERO, |total, (_, book)| {
        book.lots.iter().try_fold(total, |sum, lot| sum.checked_add(lot.open_entry_fee().unwrap()))
    }).unwrap();
    assert_eq!(open, original_fee);
    let quantity = f.core.ledger().total(&asset("PM.YES")).unwrap();
    assert_eq!(quantity, cash("10"));

    // Partial sale from a mixed-fill book still consumes FIFO and both
    // remaining fragments keep the conserved fee basis.
    assert!(submit(&mut f, activate("a-run", "A", 1, None)).is_err());
    committed(&mut f, activate("new-run", NEW, 1, None));
    claim_trade(&mut f, NEW, 2, Side::Sell, "2", "0.5", "0.01");
    assert_eq!(claim_quantity(&f, NEW), cash("4"));
    let remaining_fee = f.core.ledger().strategy(&strategy(NEW)).unwrap().lots.iter()
        .try_fold(Cash::ZERO, |sum, lot| sum.checked_add(lot.open_entry_fee().unwrap())).unwrap();
    assert!(remaining_fee <= original_fee);
    assert_eq!(f.core.ledger().total(&asset("PM.YES")).unwrap(), cash("8"));
    // Restoring validates FIFO/fee/quantity evidence across all books.
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    replay(&mut f, &opening);
}

#[test]
fn transfer_evidence_rejects_double_claimed_fill_fee_and_quantity() {
    let mut f = wallet(Mode::LiveControlled);
    committed(
        &mut f,
        authority_for(Mode::LiveControlled, &["A", "B", "C", OLD, NEW], 1, 100_000, "500"),
    );
    committed(&mut f, allocate("five-alloc", OLD, "300", "main-task"));
    committed(&mut f, activate("five-run", OLD, 1, None));
    claim_trade(&mut f, OLD, 1, Side::Buy, "10", "0.4", "0.05");
    let revision = f.core.financial_revision();
    committed(
        &mut f,
        transfer_position("split", NEW, NEW, "main-task", &[(OLD, "5")], revision),
    );
    assert_eq!(claim_quantity(&f, NEW), cash("5"));
    let good = f.core.to_state_json();
    assert!(EconomicCore::from_state_json(&good).is_ok());

    // Keep the same account quantity, cost and open fees. Move one unit back
    // without a transfer receipt and reseal the altered snapshot.
    let mut shifted = good.clone();
    let Json::Object(root) = &mut shifted else { unreachable!() };
    let Json::Object(ledger) = root.get_mut("ledger").unwrap() else { unreachable!() };
    let Json::Array(rows) = ledger.get_mut("strategies").unwrap() else { unreachable!() };
    let mut changed = 0;
    for row in rows {
        let amount = match row.str_field("strategy").unwrap() {
            OLD => "6",
            NEW => "4",
            _ => continue,
        };
        let Json::Object(row) = row else { unreachable!() };
        let Json::Object(book) = row.get_mut("book").unwrap() else { unreachable!() };
        let Json::Array(lots) = book.get_mut("lots").unwrap() else { unreachable!() };
        lots[0] = lots[0].clone().set("qty", Json::str(amount)).set("delivered", Json::str(amount));
        let Json::Object(assets) = book.get_mut("assets").unwrap() else { unreachable!() };
        let Json::Array(balances) = assets.get_mut("balances").unwrap() else { unreachable!() };
        let balance = balances.iter_mut().find(|r| r.str_field("asset") == Ok("PM.YES")).unwrap();
        *balance = balance.clone().set("free", Json::str(amount));
        changed += 1;
    }
    assert_eq!(changed, 2);
    reject_transfer_evidence(shifted);

    for receipt_only in [false, true] {
        let mut altered = good.clone();
        let Json::Object(root) = &mut altered else { unreachable!() };
        let Json::Object(capital) = root.get_mut("book_authority_v2").unwrap() else { unreachable!() };
        if receipt_only {
            let Json::Array(receipts) = capital.get_mut("receipts").unwrap() else { unreachable!() };
            let receipt = receipts.iter_mut().find(|r| r.str_field("command_id") == Ok("split")).unwrap();
            let Json::Object(fields) = receipt else { unreachable!() };
            let Json::Object(effect) = fields.get_mut("effect").unwrap() else { unreachable!() };
            let row = effect.get_mut("position_transfer").unwrap();
            *row = row.clone().set("quantity", Json::str("4"));
        } else {
            let Json::Array(records) = capital.get_mut("position_transfers").unwrap() else { unreachable!() };
            let Json::Object(record) = &mut records[0] else { unreachable!() };
            let Json::Array(sources) = record.get_mut("sources").unwrap() else { unreachable!() };
            let Json::Object(source) = &mut sources[0] else { unreachable!() };
            let Json::Array(legs) = source.get_mut("legs").unwrap() else { unreachable!() };
            let time = legs[0].int_field("at_ns").unwrap();
            legs[0] = legs[0].clone().set("at_ns", Json::int(time + 1));
        }
        reject_transfer_evidence(altered);
    }

    // Duplicating the transferred fragment's fee would claim more than the
    // original fill charged. The restorer must reject it in every book.
    tamper_new_book(&good, |book| {
        if let Some(Json::Array(lots)) = book.get_mut("lots") {
            if let Some(Json::Object(lot)) = lots.first_mut() {
                lot.insert("entry_fee".into(), Json::str("0.05"));
            }
        }
    });

    // Inflating the surviving quantity beyond the original fill is refused too.
    tamper_new_book(&good, |book| {
        if let Some(Json::Object(assets)) = book.get_mut("assets") {
            if let Some(Json::Array(balances)) = assets.get_mut("balances") {
                for balance in balances.iter_mut() {
                    if balance.str_field("asset").ok() == Some("PM.YES") {
                        if let Json::Object(object) = balance {
                            object.insert("free".into(), Json::str("9"));
                        }
                    }
                }
            }
        }
        if let Some(Json::Array(lots)) = book.get_mut("lots") {
            if let Some(Json::Object(lot)) = lots.first_mut() {
                lot.insert("qty".into(), Json::str("9"));
                lot.insert("delivered".into(), Json::str("9"));
            }
        }
    });
}

fn reseal_transfer_snapshot(mut value: Json) -> Json {
    let Json::Object(root) = &mut value else { unreachable!() };
    root.remove("digest").unwrap();
    let seal = myrmeon_core::Digest::of_json(&value);
    value.set("digest", Json::str(seal.hex()))
}

fn reject_transfer_evidence(value: Json) {
    let result = EconomicCore::from_state_json(&reseal_transfer_snapshot(value));
    assert!(matches!(result, Err(myrmeon_core::EconError::Conflict {
        what: "position transfer evidence disagrees with original buy fills",
    })), "{:?}", result.err());
}

fn tamper_new_book(state: &Json, edit: impl Fn(&mut std::collections::BTreeMap<String, Json>)) {
    let mut value = state.clone();
    if let Json::Object(root) = &mut value {
        let ledger = match root.get_mut("ledger") {
            Some(Json::Object(ledger)) => ledger,
            _ => panic!("ledger object"),
        };
        let strategies = match ledger.get_mut("strategies") {
            Some(Json::Array(strategies)) => strategies,
            _ => panic!("strategies array"),
        };
        for entry in strategies.iter_mut() {
            if entry.str_field("strategy").ok() != Some(NEW) {
                continue;
            }
            if let Json::Object(object) = entry {
                if let Some(Json::Object(book)) = object.get_mut("book") {
                    edit(book);
                }
            }
        }
    } else {
        panic!("state object");
    }
    assert!(EconomicCore::from_state_json(&reseal_transfer_snapshot(value)).is_err());
}

#[test]
fn rejected_transfer_keeps_every_source_and_reservation_unchanged() {
    let mut f = wallet(Mode::LiveControlled);
    committed(
        &mut f,
        authority_for(Mode::LiveControlled, &["A", "B", "C", OLD, NEW], 1, 100_000, "500"),
    );
    committed(&mut f, allocate("five-alloc", OLD, "300", "main-task"));
    committed(&mut f, activate("five-run", OLD, 1, None));
    claim_trade(&mut f, OLD, 1, Side::Buy, "10", "0.4", "0.05");
    let revision = f.core.financial_revision();

    // Unknown strategy scope, duplicate source, wrong asset and stale revision
    // all fail before any lot or balance is changed.
    let before = f.core.to_state_json();
    let mut wrong_scope = transfer_position("scope", NEW, NEW, "main-task", &[(OLD, "1")], revision);
    wrong_scope = wrong_scope.set("strategy_id", Json::str("not-approved"));
    assert!(submit(&mut f, wrong_scope).is_err());
    let duplicate = transfer_position("dupe", NEW, NEW, "main-task", &[(OLD, "1"), (OLD, "1")], revision);
    assert!(submit(&mut f, duplicate).is_err());
    let mut wrong_asset = transfer_position("asset", NEW, NEW, "main-task", &[(OLD, "1")], revision);
    wrong_asset = wrong_asset.set("asset", Json::str("NO"));
    assert!(submit(&mut f, wrong_asset).is_err());
    let mut wrong_instrument = transfer_position("instrument", NEW, NEW, "main-task", &[(OLD, "1")], revision);
    wrong_instrument = wrong_instrument.set("instrument", Json::str("PM.NO"));
    assert!(submit(&mut f, wrong_instrument).is_err());
    let no_fill = transfer_position("zero", NEW, NEW, "main-task", &[(OLD, "0")], revision);
    assert!(submit(&mut f, no_fill).is_err());
    assert!(submit(&mut f, transfer_position("empty", NEW, NEW, "main-task", &[], revision)).is_err());
    assert_eq!(f.core.to_state_json(), before);

    // A resting reservation is owned by its book: only free inventory moves,
    // and the reserved quantity never appears in the destination.
    let _ = claim_trade(&mut f, OLD, 2, Side::Buy, "5", "0.4", "0.01");
    // The second buy left OLD with 15 shares; a fresh sell reservation holds 5.
    let receipt = f.core.admit(
        &claim_proposal(&f, OLD, 3, Side::Sell, "0.6", "5"),
        &f.logical,
        &f.mono,
        None,
    ).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let before = f.core.to_state_json();
    let over_free = transfer_position(
        "over-free",
        NEW,
        NEW,
        "main-task",
        &[(OLD, "10.00000001")],
        f.core.financial_revision(),
    );
    assert!(submit(&mut f, over_free).is_err());
    assert_eq!(f.core.to_state_json(), before);
    let revision = f.core.financial_revision();
    committed(
        &mut f,
        transfer_position("free-only", NEW, NEW, "main-task", &[(OLD, "8")], revision),
    );
    assert_eq!(claim_quantity(&f, OLD), cash("2"));
    assert_eq!(claim_quantity(&f, NEW), cash("8"));
    let old_book = f.core.ledger().strategy(&strategy(OLD)).unwrap();
    assert_eq!(old_book.assets.balance(&asset("PM.YES")).reserved, cash("5"));
    assert_eq!(f.core.ledger().total(&asset("PM.YES")).unwrap(), cash("15"));
}
#[test]
fn live_spot_transfer_then_late_buy_keeps_fifo() {
    let mut f = desk_mode(Mode::Live);
    committed(&mut f, grant_mode("1000","1000",true,Mode::Live));
    for id in ["A","B"] {
        committed(&mut f, allocate(&format!("draw-{id}"),id,"400","main-task"));
        committed(&mut f, desk_activation(&format!("run-{id}"),id,limits("200")));
    }
    let buy = |f: &mut Fixture, owner: &str, slot: u32, id: &str, ns: i64| {
        let admitted = admit_spot(f, owner, slot, Side::Buy, "100");
        assert_eq!(admitted.disposition, Disposition::Accepted);
        let order = &admitted.order_refs[0];
        let mut r = fill_report(f, order, VenueReportKind::Filled, "1", "100", "0.01", id, "BTCUSDT");
        r.venue = order.venue.clone();
        r.gross_quote = Some(cash("100"));
        r.provenance = "binance:myTrades:trade-time".into();
        r.time.ticks_ns = ns;
        f.core.apply_report(&r, &f.logical, &f.mono).unwrap();
    };
    buy(&mut f,"A",1,"101",101);
    let move_btc = transfer_position("btc-move","B","B","main-task",&[("A","1")],f.core.financial_revision())
        .set("instrument",Json::str("BTCUSDT")).set("asset",Json::str("BTC"));
    committed(&mut f, move_btc);
    buy(&mut f,"B",2,"103",103);
    buy(&mut f,"B",3,"102",102);
    let book = f.core.ledger().strategy(&strategy("B")).unwrap();
    assert_eq!(book.lots.iter().map(|lot|lot.at_ns).collect::<Vec<_>>(),vec![101,102,103]);
    assert_eq!(book.assets.balance(&asset("BTC")).free,cash("3"));
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
}

fn assert_no_sale(f: &Fixture, id: &str) {
    let perf = f.core.realized_performance(&strategy(id)).unwrap();
    assert_eq!(perf.get("closed_entry_cost"), Some(&Json::Null));
    assert_eq!(perf.str_field("net_realized_pnl"), Ok("0"));
}

fn moved_claim(f: &mut Fixture, id: &str, to: &str, sources: &[(&str, &str)]) -> CapitalReceipt {
    let revision = f.core.financial_revision();
    committed(f, transfer_position(id, to, to, "main-task", sources, revision))
}

#[test]
fn g4_revoked_claim_return_waits_for_the_original_redemption_and_preserves_basis() {
    let mut f = wallet(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(&mut f, authority_for(Mode::LiveControlled, &["A", "B"], 1, 1000, "500"));
    let buy = manual_claim_buy(&mut f, "manual", "10", "0.4", "0.05", 1);
    let moved = moved_claim(&mut f, "inventory", "B", &[("desk-tickets", "10")]);
    committed(&mut f, activate("sell", "B", 1, None));
    let sale = claim_trade(&mut f, "B", 2, Side::Sell, "4", "0.5", "0.01");
    let original = f.core.order(&buy.logical_order_id).unwrap().clone();
    let sold = f.core.order(&sale.order_refs[0].logical_order_id).unwrap().clone();
    assert_eq!(free(&f, "desk-tickets"), cash("995.95"));
    assert_eq!(free(&f, "B"), cash("1.99"));
    let leg = Json::parse(r#"{"instrument":"PM.YES","owners":[{"strategy":"B","shares":"6"}]}"#).unwrap();
    let plan = Json::object()
        .set("wallet", Json::str("0x000000000000000000000000000000000000000a"))
        .set("legs", Json::array(vec![leg.clone()]));
    let hold = f.core.reserve_prediction_redemption(&plan, &f.logical, &f.mono).unwrap();
    committed(&mut f, command("revoke", "REVOKE"));
    let review = |f: &Fixture, total: &str| {
        reviewed_exit(f, "0")
            .set("allocation_id", Json::str("B"))
            .set("other_cash", Json::str(total))
    };
    let stale = review(&f, "1.99");
    let mut history = f.core.drain_events();
    replay_history(&f, &opening, &history);
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    let held = f.core.ledger().strategy(&strategy("B")).unwrap().assets.balance(&asset("PM.YES"));
    assert_eq!((held.free, held.reserved), (Cash::ZERO, cash("6")));
    assert!(f.core.reviewed_desk_return("B", cash("1.99")).is_err());
    deny_at(&mut f, stale.clone(), 600);
    let claim = leg.set("burned_shares", Json::str("6"))
        .set("collateral_asset", Json::str("pUSD"))
        .set("received", Json::str("6"))
        .set("fee_asset", Json::str("pUSD"))
        .set("fee", Json::str("0.03"));
    let fact = plan.set("reservation", Json::str(hold.hex()))
        .set("transaction_id", Json::str("b".repeat(64)))
        .set("legs", Json::array(vec![claim.clone()]));
    for bad in [
        fact.clone().set("reservation", Json::str("c".repeat(64))),
        fact.clone().set("legs", Json::array(vec![claim.clone().set("burned_shares", Json::str("5"))])),
        fact.clone().set("legs", Json::array(vec![claim.set("fee_asset", Json::str("unknown"))])),
    ] {
        let before = f.core.semantic_digest();
        assert!(f.core.apply_finalized_prediction_redemption(&bad, &f.logical, &f.mono).is_err());
        assert_eq!(f.core.semantic_digest(), before);
    }
    assert!(f.core.apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono).unwrap());
    assert!(!f.core.has_pending_prediction_redemptions());
    assert_eq!(free(&f, "B"), cash("7.96"));
    assert_eq!(f.core.ledger().total(&asset("PM.YES")).unwrap(), Cash::ZERO);
    deny_at(&mut f, stale, 600);
    deny_at(&mut f, give_back("return", "B", "0").set("other_cash", Json::str("7.96")), 600);
    let fresh = review(&f, "7.96");
    deny_at(&mut f, fresh.clone(), 499);
    let excessive = review(&f, "7.96000001");
    deny_at(&mut f, excessive, 600);
    assert_eq!(f.core.reviewed_desk_return("B", cash("7.96")).unwrap(), (Cash::ZERO, cash("7.96")));
    history.extend(f.core.drain_events());
    let mut before_ack = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    let cmd = CapitalCommand::from_json(&fresh).unwrap();
    let CapitalSubmission::Pending(receipt) = f.core.propose_capital_command(&cmd, 600, &f.logical, &f.mono).unwrap()
        else { panic!("fresh exit needs acknowledgment") };
    assert_eq!(receipt.effect.str_field("transferred_basis_out"), Ok("4.05"));
    assert_eq!(receipt.effect.str_field("other_cash"), Ok("7.96"));
    assert_eq!(receipt.effect.str_field("returned_principal"), Ok("0"));
    assert_eq!(free(&f, "desk-tickets"), cash("995.95"));
    let suffix = f.core.drain_events();
    assert_eq!(suffix.len(), 1);
    before_ack.replay_events(&suffix).unwrap();
    before_ack.replay_events(&suffix).unwrap();
    history.extend(suffix);
    ack(&mut f, &receipt);
    assert_eq!(before_ack.semantic_digest(), f.core.semantic_digest());
    f.core = before_ack;
    assert_eq!(f.core.propose_capital_command(&cmd, 1200, &f.logical, &f.mono).unwrap(),
               CapitalSubmission::Durable(receipt));
    assert!(!f.core.apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono).unwrap());
    assert_eq!(f.core.pending_event_count(), 0);
    assert!(f.core.capital().grant().unwrap().revoked);
    assert_eq!(f.core.capital().committed_task_principal("main-task"), None);
    assert_eq!(free(&f, "desk-tickets"), cash("1003.91"));
    assert_eq!(free(&f, "B"), Cash::ZERO);
    assert_eq!(f.core.order(&original.id), Some(&original));
    assert_eq!(f.core.order(&sold.id), Some(&sold));
    assert_eq!(f.core.capital().receipt("inventory"), Some(&moved));
    let allocation = f.core.capital().allocation("B").unwrap();
    let book = allocation.revolving.as_ref().unwrap();
    assert_eq!((book.net, book.transferred_basis_out), (cash("3.91"), cash("4.05")));
    replay_history(&f, &opening, &history);
}

#[test]
fn claim_transfer_basis_is_closed_only_by_a_sale_or_redemption() {
    let mut f = wallet(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(&mut f, authority_for(Mode::LiveControlled, &["A", "B"], 1, 1000, "500"));
    committed(&mut f, allocate("initial", "A", "400", "main-task"));
    committed(&mut f, activate("active-a", "A", 1, None));
    claim_trade(&mut f, "A", 1, Side::Buy, "10", "0.4", "0");
    moved_claim(&mut f, "to-b", "B", &[("A", "4")]);
    for id in ["A", "B"] { assert_no_sale(&f, id); }
    moved_claim(&mut f, "inverse", "A", &[("B", "1")]);
    moved_claim(&mut f, "again", "B", &[("A", "1")]);
    for id in ["A", "B"] { assert_no_sale(&f, id); }
    claim_trade(&mut f, "A", 2, Side::Sell, "6", "0.5", "0");
    let perf = f.core.realized_performance(&strategy("A")).unwrap();
    assert_eq!(perf.str_field("closed_entry_cost"), Ok("2.4"));
    assert_eq!(perf.str_field("gross_realized_pnl"), Ok("0.6"));
    assert_eq!(cash("0.6").raw() * 100 / cash("2.4").raw(), 25);
    committed(&mut f, activate("active-b", "B", 1, None));
    claim_trade(&mut f, "B", 3, Side::Sell, "2", "0.5", "0.01");
    let perf = f.core.realized_performance(&strategy("B")).unwrap();
    assert_eq!(perf.str_field("closed_entry_cost"), Ok("0.8"));
    assert_eq!(perf.str_field("gross_realized_pnl"), Ok("0.2"));
    assert_eq!(perf.str_field("net_realized_pnl"), Ok("0.19"));
    let fact = Json::parse(r#"{"wallet":"0x000000000000000000000000000000000000000a",
        "legs":[{"instrument":"PM.YES","burned_shares":"2","collateral_asset":"pUSD",
        "received":"2","fee_asset":"pUSD","fee":"0.02","owners":[{"strategy":"B","shares":"2"}]}]}"#)
        .unwrap().set("transaction_id", Json::str("b".repeat(64)));
    let mut log = f.core.drain_events();
    let checkpoint = f.core.compact_recovery_image().unwrap();
    assert!(f.core.apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono).unwrap());
    assert!(!f.core.apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono).unwrap());
    let tail = f.core.drain_events();
    assert_eq!(tail[0].payload.bool_field("retain_quote_proceeds"), Ok(true));
    assert_eq!(tail[0].payload.bool_field("retain_claim_scope_v1"), Ok(true));
    let mut legacy = EconomicCore::from_recovery_image(checkpoint.clone()).unwrap();
    let mut old = tail[0].clone();
    let Json::Object(fields) = &mut old.payload else { unreachable!() };
    fields.remove("retain_quote_proceeds");
    old.payload_digest = Digest::of_json(&old.payload);
    old.event_id = old.compute_event_id();
    // A scope marker cannot appear on its own. Actual legacy writers emitted neither field.
    assert!(legacy.clone().replay_event(&old).is_err());
    let Json::Object(fields) = &mut old.payload else { unreachable!() };
    fields.remove("retain_claim_scope_v1");
    old.payload_digest = Digest::of_json(&old.payload);
    old.event_id = old.compute_event_id();
    legacy.replay_event(&old).unwrap();
    let state = legacy.to_state_json();
    assert_eq!(state.get("applied_redemptions").unwrap().as_array().unwrap()[0]
        .get("settlement_fact"), Some(&Json::Null));
    let legacy = EconomicCore::from_state_json(&state).unwrap();
    let unproved = legacy.realized_performance(&strategy("B")).unwrap();
    assert_eq!(unproved.get("closed_entry_cost"), Some(&Json::Null));
    assert_eq!(unproved.str_field("net_realized_pnl"), Ok("1.37"));
    let mut restored = EconomicCore::from_recovery_image(checkpoint).unwrap();
    restored.replay_events(&tail).unwrap();
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    let perf = restored.realized_performance(&strategy("B")).unwrap();
    assert_eq!(perf.str_field("closed_entry_cost"), Ok("1.6"));
    assert_eq!(perf.str_field("gross_realized_pnl"), Ok("1.4"));
    assert_eq!(perf.str_field("realized_sell_fees"), Ok("0.03"));
    assert_eq!(perf.str_field("net_realized_pnl"), Ok("1.37"));
    log.extend(tail);
    replay_history(&f, &opening, &log);
}

fn changed_history(state: &Json, commitments: Json) -> Json {
    let capital = state.get("book_authority_v2").unwrap().clone().set("task_committed", commitments);
    let mut body = state.clone().set("book_authority_v2", capital);
    let Json::Object(fields) = &mut body else { unreachable!() };
    fields.remove("digest");
    let digest = Digest::of_json(&body);
    body.set("digest", Json::str(digest.hex()))
}

fn check_task_restore(f: &Fixture, invalid: Json) {
    let state = f.core.to_state_json();
    let changed = changed_history(&state, invalid.clone());
    assert!(EconomicCore::from_state_json(&changed).is_err());
    for original in [f.core.recovery_image().unwrap(), f.core.compact_recovery_image().unwrap()] {
        assert_eq!(EconomicCore::from_recovery_image(original.clone()).unwrap().semantic_digest(),
            f.core.semantic_digest());
        let state = changed_history(original.get("state").unwrap(), invalid.clone())
            .set("digest", changed.get("digest").unwrap().clone());
        let mut image = original.set("state", state);
        let Json::Object(fields) = &mut image else { unreachable!() };
        fields.remove("image_digest");
        let digest = Digest::of_json(&image);
        assert!(EconomicCore::from_recovery_image(image.set("image_digest", Json::str(digest.hex()))).is_err());
    }
}

#[test]
fn first_manual_inventory_does_not_create_a_task_commitment_or_a_top_up_right() {
    for recipient in ["A", "B"] {
        let mut f = wallet(Mode::LiveControlled);
        let opening = f.core.to_state_json();
        committed(&mut f, authority_for(Mode::LiveControlled, &["A", "B"], 1, 1000, "500"));
        manual_claim_buy(&mut f, "manual", "10", "0.4", "0.02", 1);
        moved_claim(&mut f, "inventory", "B", &[("desk-tickets", "4")]);
        assert_eq!(f.core.capital().committed_task_principal("main-task"), None);
        let projection = f.core.capital_book_view(&strategy("B"), &Default::default()).unwrap();
        assert_eq!(projection.bool_field("first_inventory_funding"), Ok(true));
        let mut log = f.core.drain_events();
        replay_history(&f, &opening, &log);
        check_task_restore(&f, Json::object().set("main-task", Json::str("0")));
        check_task_restore(&f, Json::object().set("unknown", Json::str("0")));
        let mut restored = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        let draw = if recipient == "B" {
            transfer("draw", "ADD_PRINCIPAL", "B", "20")
        } else {
            allocate("draw", "A", "20", "main-task").set("allow_additional_principal", Json::Bool(false))
        };
        committed(&mut f, draw);
        let funded = f.core.capital().allocation(recipient).unwrap();
        assert_eq!(funded.principal_sources.initial, cash("20"));
        assert_eq!(funded.principal_sources.added, Cash::ZERO);
        assert!(!funded.allow_additional_principal);
        assert_eq!(f.core.capital().committed_task_principal("main-task"), Some(cash("20")));
        assert_eq!(claim_quantity(&f, "B"), cash("4"));
        let tail = f.core.drain_events();
        restored.replay_events(&tail).unwrap();
        assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
        log.extend(tail);
        check_task_restore(&f, Json::object());
        if recipient == "B" {
            moved_claim(&mut f, "empty-b", "A", &[("B", "4")]);
        }
        committed(&mut f, give_back("refund", recipient, "20"));
        assert_eq!(f.core.capital().committed_task_principal("main-task"), Some(Cash::ZERO));
        for owner in ["A", "B"] {
            assert!(submit(&mut f, transfer("blocked", "ADD_PRINCIPAL", owner, "1")).is_err());
        }
        log.extend(f.core.drain_events());
        check_task_restore(&f, Json::object());
        replay_history(&f, &opening, &log);
    }
}

#[test]
fn mixed_spot_manual_fill_dispute_follows_the_transferred_shares_and_revoked_return() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    let desk = "desk-tickets";
    let buy = filled_manual_before_grant(&mut f);
    let mut original = fill_report(&f, &buy, VenueReportKind::Filled,
        "1", "99", "0.05", "manual-fill", "BTCUSDT");
    original.venue = buy.venue.clone();
    let statement = original.to_json()
        .set("risk_domain", Json::str(f.core.config().descriptor.risk_domain.as_str()))
        .set("product", Json::str("SPOT")).set("side", Json::str("BUY"));
    let pin = Digest::of_json(&statement);
    committed(&mut f, grant_mode("1000", "1000", true, Mode::LiveControlled));
    committed(&mut f, allocate("cash-C", "C", "300", "main-task"));
    committed(&mut f, activate("run-C", "C", 1, None));
    for (from, to, qty) in [(desk, "A", "1"), ("A", "B", "0.4")] {
        let movement = transfer_position(&format!("move-{to}"), to, to, "main-task",
            &[(from, qty)], f.core.financial_revision())
            .set("instrument", Json::str("BTCUSDT")).set("asset", Json::str("BTC"));
        committed(&mut f, movement);
    }
    let posted = f.core.ledger().to_state_json();
    let mut disputed = original.clone();
    disputed.fee = cash("0.06");
    assert!(f.core.apply_report(&disputed, &f.logical, &f.mono).is_err());
    let mut history = f.core.drain_events();
    let dispute = history.iter()
        .find(|e| e.payload.str_field("disposition") == Ok("FILL_CONFLICT")).unwrap().payload_digest;
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&history).unwrap();
    f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    for core in [&f.core, &replay] {
        for name in [desk, "A", "B"] {
            assert!(core.settlement_blocked(&strategy(name)));
        }
        assert!(!core.settlement_blocked(&strategy("C")));
        assert!(core.capital_domain_uncertain());
        assert_eq!(core.ledger().to_state_json(), posted);
    }
    let other = statement.clone().set("fee", Json::str("0.06"));
    assert!(f.core.resolve_fill_conflict(dispute, &other, Digest::of_json(&other),
        &f.logical, &f.mono).is_err());
    assert!(f.core.settlement_blocked(&strategy("B")));
    f.core.resolve_fill_conflict(dispute, &statement, pin, &f.logical, &f.mono).unwrap();
    f.core.apply_report(&original, &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.ledger().to_state_json(), posted);
    for name in [desk, "A", "B", "C"] {
        assert!(!f.core.settlement_blocked(&strategy(name)));
    }
    spot_trade(&mut f, "C", 3, Side::Buy, "100", "0.01");
    committed(&mut f, command("revoke", "REVOKE"));
    let give_back = command("review", "EXIT_POSITION")
        .set("allocation_id", Json::str("B"))
        .set("instrument", Json::str("BTCUSDT")).set("asset", Json::str("BTC"))
        .set("quantity", Json::str("0.2"))
        .set("financial_revision", Json::int(f.core.financial_revision() as i64))
        .set("expires_at_ms", Json::int(900));
    committed(&mut f, give_back);
    history.extend(f.core.drain_events());
    replay_history(&f, &opening, &history);
    assert!(f.core.capital().confirmed_grant().is_none());
    for (name, qty) in [(desk, "0.2"), ("A", "0.6"), ("B", "0.2"), ("C", "1")] {
        let book = f.core.ledger().strategy(&strategy(name)).unwrap();
        assert_eq!(book.assets.balance(&asset("BTC")).free, cash(qty));
    }

    // Retaining the total and the receipt cannot turn the returned share
    // into an unkeyed opening lot. No desk sale consumed this quantity.
    reject_missing_spot_origin(&f, desk);
}

fn reject_missing_spot_origin(f: &Fixture, owner: &str) {
    for disguise in [false, true] {
        let mut changed = f.core.to_state_json();
        let Json::Object(root) = &mut changed else { unreachable!() };
        let Some(Json::Object(ledger)) = root.get_mut("ledger") else { unreachable!() };
        let Some(Json::Array(books)) = ledger.get_mut("strategies") else { unreachable!() };
        let Json::Object(entry) = books.iter_mut().find(|row| row.str_field("strategy") == Ok(owner)).unwrap()
            else { unreachable!() };
        let Some(Json::Object(book)) = entry.get_mut("book") else { unreachable!() };
        let Some(Json::Array(lots)) = book.get_mut("lots") else { unreachable!() };
        let Json::Object(lot) = &mut lots[0] else { unreachable!() };
        lot.insert("fill_ref".into(), Json::Null);
        if disguise {
            // The shape of an opening lot cannot cover missing sale volume.
            lot.insert("at_ns".into(), Json::int(0));
            lot.insert("entry_fee".into(), Json::str("0"));
        }
        reject_transfer_evidence(changed);
    }
}

#[test]
fn mixed_spot_transfer_reconciles_net_base_delivery_and_consumption() {
    let mut f = desk_mode(Mode::LiveControlled);
    f.core.install_balance(&asset("BTC"), cash("1")).unwrap();
    f.core.allocate_inventory(&f.strategy, &asset("BTC"), cash("1"), cash("99")).unwrap();
    let opening = f.core.to_state_json();
    committed(&mut f, grant_mode("1000", "1000", true, Mode::LiveControlled));
    for owner in ["A", "B"] {
        committed(&mut f, allocate(&format!("draw-{owner}"), owner, "400", "main-task"));
        committed(&mut f, activate(&format!("run-{owner}"), owner, 1, None));
    }
    let charged = |f: &mut Fixture, slot, side, native| {
        let receipt = admit_spot(f, "B", slot, side, "100");
        assert_eq!(receipt.disposition, Disposition::Accepted);
        let order = &receipt.order_refs[0];
        let mut fill = fill_report(f, order, VenueReportKind::Filled, "1", "100", "0.01", native, "BTCUSDT");
        fill.venue = order.venue.clone();
        fill.fee_asset = asset("BTC");
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    };
    charged(&mut f, 1, Side::Buy, "b-buy");
    spot_trade(&mut f, "A", 2, Side::Buy, "100", "0.01");
    let movement = transfer_position("move", "B", "B", "main-task", &[("A", "1")],
        f.core.financial_revision())
        .set("instrument", Json::str("BTCUSDT")).set("asset", Json::str("BTC"));
    committed(&mut f, movement);
    charged(&mut f, 3, Side::Sell, "b-sell");
    // B received 0.99 and then 1. Its sale consumed 1.01, including the fee.
    let book = f.core.ledger().strategy(&strategy("B")).unwrap();
    assert_eq!(book.assets.balance(&asset("BTC")).free, cash("0.98"));
    assert_eq!(book.lots.len(), 1);
    let history = f.core.drain_events();
    replay_history(&f, &opening, &history);
    reject_missing_spot_origin(&f, "B");
}

#[test]
fn pending_spot_transfer_restores_both_books_until_the_exact_ack() {
    let mut f = desk_mode(Mode::LiveControlled);
    committed(&mut f, grant_mode("1000", "1000", true, Mode::LiveControlled));
    for owner in ["A", "B"] {
        committed(&mut f, allocate(&format!("draw-{owner}"), owner, "400", "main-task"));
        committed(&mut f, activate(&format!("run-{owner}"), owner, 1, None));
    }
    spot_trade(&mut f, "A", 1, Side::Buy, "100", "0.01");
    f.core.drain_events();
    let before = f.core.to_state_json();
    let transfer = transfer_position("move", "B", "B", "main-task", &[("A", "0.4")], f.core.financial_revision())
        .set("instrument", Json::str("BTCUSDT")).set("asset", Json::str("BTC"));
    let receipt = pending(&mut f, transfer.clone());
    let events = f.core.drain_events();
    let saved = f.core.to_state_json();
    for replacement in [
        ("affected_strategies", Json::array(vec![Json::str("A")])),
        ("affected_strategies", Json::array(vec![Json::str("B")])),
        ("command_id", Json::str("run-B")),
    ] {
        let mut changed = saved.clone();
        let Json::Object(root) = &mut changed else { unreachable!() };
        let Json::Object(capital) = root.get_mut("book_authority_v2").unwrap() else { unreachable!() };
        let Json::Object(waiting) = capital.get_mut("pending").unwrap() else { unreachable!() };
        waiting.insert(replacement.0.to_owned(), replacement.1);
        assert!(matches!(
            EconomicCore::from_state_json(&reseal_transfer_snapshot(changed)),
            Err(myrmeon_core::EconError::Conflict {
                what: "pending position transfer disagrees with its receipt",
            })
        ));
    }
    f.core = EconomicCore::from_state_json(&saved).unwrap();
    assert_eq!(submit(&mut f, transfer.clone()).unwrap(), CapitalSubmission::Pending(receipt.clone()));
    let old = f.core.capital().receipt("run-B").unwrap().clone();
    assert!(f.core.ack_capital_command(old.epoch, old.sequence, old.event_id).is_err());
    assert_eq!(f.core.to_state_json(), saved);
    ack(&mut f, &receipt);
    assert_eq!(submit(&mut f, transfer).unwrap(), CapitalSubmission::Durable(receipt));
    assert!(f.core.drain_events().is_empty());
    assert_eq!(f.core.capital().position_transfers().count(), 1);
    for (owner, amount) in [("A", "0.6"), ("B", "0.4")] {
        let book = f.core.ledger().strategy(&strategy(owner)).unwrap();
        assert_eq!(book.assets.balance(&asset("BTC")).free, cash(amount));
    }
    let mut replay = EconomicCore::from_state_json(&before).unwrap();
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
}

#[test]
fn spot_transfer_refreshes_both_position_limits_and_refunds_proven_residual() {
    for revoke in [false, true] {
        let mut cfg = config(Product::Spot, "BTCUSDT");
        cfg.risk_contract_version = myrmeon_core::core::POSITION_RISK_VERSION.into();
        cfg.limits.max_position_notional = cash("150");
        cfg.limits.max_account_position_notional = cash("200");
        let mut f = desk_with_config(Mode::LiveControlled, cfg);
        let opening = f.core.to_state_json();
        committed(&mut f, grant_mode("1000", "1000", true, Mode::LiveControlled));
        for owner in ["A", "B"] {
            committed(&mut f, allocate(&format!("draw-{owner}"), owner, "400", "main-task"));
            committed(&mut f, activate(&format!("run-{owner}"), owner, 1, None));
        }
        let btc = InstrumentId::new("BTCUSDT").unwrap();
        f.core.set_spot_position_mark(&btc, Price::parse("100").unwrap());
        spot_trade(&mut f, "A", 1, Side::Buy, "100", "0.01");
        let transfer = transfer_position("move", "B", "B", "main-task", &[("A", "1")], f.core.financial_revision())
            .set("instrument", Json::str("BTCUSDT")).set("asset", Json::str("BTC"));
        let receipt = pending(&mut f, transfer.clone());
        assert!(submit(&mut f, give_back("before-ack", "A", "1")).is_err());
        assert!(f.core.reviewed_desk_return("A", cash("1")).is_err());
        ack(&mut f, &receipt);
        assert!(f.core.ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id).unwrap().is_none());
        assert!(matches!(submit(&mut f, transfer), Ok(CapitalSubmission::Durable(_))));
        assert_eq!(f.core.ledger().total(&asset("BTC")).unwrap(), cash("1"));
        let mut log = f.core.drain_events();
        let mut recovered = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        let mut cold = EconomicCore::from_state_json(&opening).unwrap();
        cold.replay_events(&log).unwrap();
        for core in [&mut f.core, &mut recovered, &mut cold] {
            core.set_spot_position_mark(&btc, Price::parse("100").unwrap());
            let view = core.capital_book_view(&strategy("A"), &Default::default()).unwrap();
            assert_eq!(view.str_field("refundable_principal"), Ok("299.99"));
            assert_eq!(view.str_field("refundable_other_cash"), Ok("0"));
            assert_eq!(view.str_field("trading_limit"), Ok("400"));
            assert_eq!(core.reviewed_desk_return("A", cash("1")).unwrap(), (cash("1"), Cash::ZERO));
            assert!(core.reviewed_desk_return("A", cash("300")).is_err());
        }
        for replacement in [recovered, cold] {
            let live = std::mem::replace(&mut f.core, replacement);
            assert_eq!(admit_spot(&mut f, "B", 2, Side::Buy, "100").disposition.code(), Some("POSITION_LIMIT"));
            assert_eq!(admit_spot(&mut f, "A", 3, Side::Buy, "100").disposition, Disposition::Accepted);
            f.core = live;
        }
        assert_eq!(admit_spot(&mut f, "B", 2, Side::Buy, "100").disposition.code(), Some("POSITION_LIMIT"));
        log.extend(f.core.drain_events());
        let request = if revoke {
            committed(&mut f, command("revoke", "REVOKE"));
            reviewed_exit(&f, "1")
        } else {
            give_back("return", "A", "1")
        };
        exit(&mut f, request.clone());
        assert_eq!(free(&f, "A"), cash("298.99"));
        assert_eq!(f.core.capital().allocation("A").unwrap().principal, cash("399"));
        assert!(matches!(submit(&mut f, request), Ok(CapitalSubmission::Durable(_))));
        log.extend(f.core.drain_events());
        replay_history(&f, &opening, &log);
    }
}

#[test]
fn recovered_cost_and_fees_leave_as_other_cash_once_without_forging_task_history() {
    let mut f = wallet(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(&mut f, authority_for(Mode::LiveControlled, &["A", "B"], 1, 1000, "500"));
    manual_claim_buy(&mut f, "manual", "10", "0.4", "0.05", 1);
    moved_claim(&mut f, "inventory", "B", &[("desk-tickets", "10")]);
    committed(&mut f, activate("sell", "B", 1, None));
    claim_trade(&mut f, "B", 2, Side::Sell, "10", "0.5", "0.01");
    let parts = f.core.reviewed_desk_return("B", cash("4.99")).unwrap();
    assert_eq!(parts, (Cash::ZERO, cash("4.99")));
    let outbound = |id, amount| give_back(id, "B", "0").set("other_cash", Json::str(amount));
    let mut log = f.core.drain_events();
    for (id, amount, basis, left) in [
        ("one", "1.94", "1", "3.05"), ("two", "3.05", "4.05", "0")
    ] {
        let row = outbound(id, amount);
        exit(&mut f, row.clone());
        assert!(matches!(submit(&mut f, row), Ok(CapitalSubmission::Durable(_))));
        assert_eq!(free(&f, "B"), cash(left));
        assert_eq!(f.core.capital().committed_task_principal("main-task"), None);
        let book = f.core.capital().allocation("B").unwrap();
        let r = book.revolving.as_ref().unwrap();
        assert_eq!(r.transferred_basis_out, cash(basis));
        assert_eq!(r.net, cash("0.94"));
        assert_eq!((r.loss, r.deficit, book.surplus().unwrap()), (Cash::ZERO, Cash::ZERO, Cash::ZERO));
        log.extend(f.core.drain_events());
        replay_history(&f, &opening, &log);
    }
    assert!(f.core.reviewed_desk_return("B", cash("0.00000001")).is_err());
}

#[test]
fn claim_position_transfer_multiple_sources_refresh_fifo_limit_after_partial_inverse() {
    let mode = Mode::LiveControlled;
    let mut f = wallet_with_limit(mode, Some("150"));
    let opening = f.core.to_state_json();
    let grant = authority_for(mode, &["A", "B", "C"], 1, 1000, "1000");
    let terms = Json::object().set("max_principal", Json::str("1000"))
        .set("allow_additional_principal", Json::Bool(true));
    let scope = grant.get("principal_source").unwrap().clone()
        .set("rotation_tasks", Json::array(vec![Json::str("main-task")]));
    committed(&mut f, grant.set("principal_source", scope)
        .set("task_limits", Json::object().set("main-task", terms)));
    for (owner, amount) in [("A", "400"), ("B", "400"), ("C", "150")] {
        committed(&mut f, allocate(&format!("draw-{owner}"), owner, amount, "main-task"));
        committed(&mut f, activate(&format!("run-{owner}"), owner, 1, None));
    }
    claim_trade(&mut f, "A", 1, Side::Buy, "200", "0.4", "0.02");
    claim_trade(&mut f, "C", 2, Side::Buy, "100", "0.4", "0.01");
    // A sends 60 plus C's 40. B now owns exactly 100 of FIFO cost.
    moved_claim(&mut f, "together", "B", &[("A", "150"), ("C", "100")]);
    let buy = |f: &mut Fixture, slot, quantity| {
        let p = claim_proposal(f, "B", slot, Side::Buy, "0.4", quantity);
        f.core.admit(&p, &f.logical, &f.mono, None).unwrap()
    };
    assert_eq!(buy(&mut f, 3, "250").disposition.code(), Some("POSITION_LIMIT"));
    moved_claim(&mut f, "partial-reverse", "A", &[("B", "125")]);
    assert_eq!(claim_quantity(&f, "A"), cash("175"));
    assert_eq!(claim_quantity(&f, "B"), cash("125"));
    assert_eq!(claim_quantity(&f, "C"), Cash::ZERO);
    assert_eq!(f.core.ledger().total(&asset("PM.YES")).unwrap(), cash("300"));
    let basis = |id| f.core.ledger().strategy(&strategy(id)).unwrap().lot_cost(&asset("PM.YES")).unwrap();
    assert_eq!((basis("A"), basis("B")), (cash("70"), cash("50")));
    // Leave room for the claim's independent order fee ceiling.
    assert_eq!(buy(&mut f, 4, "249").disposition, Disposition::Accepted);
    replay(&mut f, &opening);
}

#[test]
fn position_transfer_split_preserves_prior_loss_and_recipient_principal() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("1000", "1000", true));
    for owner in ["A", "B"] {
        committed(&mut f, allocate(&format!("draw-{owner}"), owner, "400", "main-task"));
        committed(&mut f, activate(&format!("run-{owner}"), owner, 1, None));
    }
    spot_trade(&mut f, "B", 1, Side::Buy, "50", "0");
    spot_trade(&mut f, "B", 2, Side::Sell, "40", "0");
    spot_trade(&mut f, "A", 3, Side::Buy, "100", "0.01");
    let move_btc = transfer_position("move", "B", "B", "main-task", &[("A", "1")], f.core.financial_revision())
        .set("instrument", Json::str("BTCUSDT")).set("asset", Json::str("BTC"));
    committed(&mut f, move_btc);
    spot_trade(&mut f, "B", 4, Side::Sell, "95", "0.02");
    let view = f.core.capital_book_view(&strategy("B"), &Default::default()).unwrap();
    assert_eq!(view.str_field("refundable_principal"), Ok("384.97"));
    assert_eq!(view.str_field("refundable_other_cash"), Ok("100.01"));
    assert_eq!(free(&f, "B"), cash("484.98"));
    assert_eq!(f.core.reviewed_desk_return("B", cash("70")).unwrap(), (Cash::ZERO, cash("70")));
    let split = split(&[("C", "70")]).set("source_allocation_id", Json::str("B"));
    exit(&mut f, split);
    assert_eq!(f.core.capital().allocation("C").unwrap().principal, Cash::ZERO);
    assert_eq!(f.core.capital().allocation("C").unwrap().surplus().unwrap(), cash("70"));
    let mut log = f.core.drain_events();
    replay_history(&f, &opening, &log);
    let refund = give_back("refund", "B", "0").set("other_cash", Json::str("30.01"));
    exit(&mut f, refund);
    let b = f.core.capital().allocation("B").unwrap();
    let r = b.revolving.as_ref().unwrap();
    assert_eq!((r.loss, r.deficit, r.net), (cash("15.03"), Cash::ZERO, cash("-15.03")));
    assert_eq!((b.principal, r.transferred_basis_out), (cash("400"), cash("100.01")));
    assert_eq!(free(&f, "B"), cash("384.97"));
    assert_eq!(f.core.reviewed_desk_return("B", cash("1")).unwrap(), (cash("1"), Cash::ZERO));
    log.extend(f.core.drain_events());
    replay_history(&f, &opening, &log);
}

#[test]
fn position_transfer_economic_cuts_agree_with_integer_cash_and_both_snapshot_tails() {
    let mut f = wallet(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(&mut f, authority_for(Mode::LiveControlled, &["A", "B"], 1, 1000, "500"));
    committed(&mut f, allocate("initial", "A", "400", "main-task"));
    committed(&mut f, activate("activate-a", "A", 1, None));
    let mut log = f.core.drain_events();
    // Independent integer oracle in thousandths. One share cost 400 and
    // carries 5 in entry fees. A sale receives 500 less 10 per order.
    let mut expected = [(400_000_i128, 0_i128), (0, 0)];
    let verify = |core: &EconomicCore, expected: [(i128, i128); 2]| {
        for (id, (quote, shares)) in ["A", "B"].into_iter().zip(expected) {
            let Some(book) = core.ledger().strategy(&strategy(id)) else {
                assert_eq!((quote, shares), (0, 0));
                continue;
            };
            let base = asset("PM.YES");
            let fees: i128 = book.lots.iter().map(|lot| lot.open_entry_fee().unwrap().raw()).sum();
            assert_eq!(book.assets.total(&asset("pUSD")).unwrap().raw(), quote * 100_000);
            assert_eq!(book.assets.total(&base).unwrap().raw(), shares * 100_000_000);
            assert_eq!(book.lot_cost(&base).unwrap().raw(), shares * 400 * 100_000);
            assert_eq!(fees, shares * 5 * 100_000);
        }
    };
    let mut cut = |f: &mut Fixture, after| {
        let mut cold = EconomicCore::from_state_json(&opening).unwrap();
        cold.replay_events(&log).unwrap();
        let mut full = EconomicCore::from_recovery_image(cold.recovery_image().unwrap()).unwrap();
        let mut compact = EconomicCore::from_recovery_image(cold.compact_recovery_image().unwrap()).unwrap();
        for event in f.core.drain_events() {
            cold.replay_event(&event).unwrap();
            full.replay_event(&event).unwrap();
            compact.replay_event(&event).unwrap();
            if matches!(event.event_type, DomainEventType::FillApplied | DomainEventType::CapitalManagementInstalled) {
                expected = after;
            }
            verify(&cold, expected);
            assert_eq!(full.semantic_digest(), cold.semantic_digest());
            assert_eq!(compact.semantic_digest(), cold.semantic_digest());
            log.push(event);
        }
        verify(&f.core, after);
        assert_eq!(cold.semantic_digest(), f.core.semantic_digest());
    };
    let spent = 400_000 - 10 * (400 + 5);
    claim_trade(&mut f, "A", 1, Side::Buy, "10", "0.4", "0.05");
    cut(&mut f, [(spent, 10), (0, 0)]);
    moved_claim(&mut f, "to-b", "B", &[("A", "4")]);
    cut(&mut f, [(spent, 6), (0, 4)]);
    moved_claim(&mut f, "to-a", "A", &[("B", "1")]);
    cut(&mut f, [(spent, 7), (0, 3)]);
    committed(&mut f, activate("activate-b", "B", 1, None));
    cut(&mut f, [(spent, 7), (0, 3)]);
    claim_trade(&mut f, "B", 2, Side::Sell, "3", "0.5", "0.01");
    cut(&mut f, [(spent, 7), (3 * 500 - 10, 0)]);
    claim_trade(&mut f, "A", 3, Side::Sell, "7", "0.5", "0.01");
    cut(&mut f, [(spent + 7 * 500 - 10, 0), (3 * 500 - 10, 0)]);
    replay_history(&f, &opening, &log);
}

#[test]
fn g4_revoked_spot_exit_returns_only_reviewed_inventory_once() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    let original = filled_manual_before_grant(&mut f);
    let desk = "desk-tickets";
    let btc = asset("BTC");
    let fill = f.core.ledger().strategy(&strategy(desk)).unwrap().lots[0].fill_ref.unwrap();
    committed(&mut f, grant_mode("1000", "1000", true, Mode::LiveControlled));
    let handoff = transfer_position(
        "handoff", "A", "A", "main-task", &[(desk, "1")], f.core.financial_revision(),
    )
    .set("instrument", Json::str("BTCUSDT"))
    .set("asset", Json::str("BTC"));
    committed(&mut f, handoff);

    let review = |f: &Fixture, id: &str, quantity: &str| {
        command(id, "EXIT_POSITION")
            .set("allocation_id", Json::str("A"))
            .set("instrument", Json::str("BTCUSDT"))
            .set("asset", Json::str("BTC"))
            .set("quantity", Json::str(quantity))
            .set("financial_revision", Json::int(f.core.financial_revision() as i64))
            .set("expires_at_ms", Json::int(900))
    };
    let active = review(&f, "still-active", "0.4");
    deny_at(&mut f, active, 100);
    committed(&mut f, command("revoke", "REVOKE"));
    let excess = review(&f, "too-much", "1.1");
    deny_at(&mut f, excess, 100);
    let row = review(&f, "give-back", "0.4");
    let receipt = pending(&mut f, row.clone());
    assert_eq!(receipt.effect.get("exit_position"), Some(&row));
    assert_eq!(
        receipt.effect.get("position_transfer").unwrap().str_field("quantity"),
        Ok("0.4")
    );
    let mut events = f.core.drain_events();
    let pending_state = f.core.to_state_json();
    f.core = EconomicCore::from_state_json(&pending_state).unwrap();
    assert_eq!(
        submit(&mut f, row.clone()).unwrap(),
        CapitalSubmission::Pending(receipt.clone())
    );
    assert_eq!(f.core.to_state_json(), pending_state);
    let held = f.core.ledger().strategy(&strategy(desk)).unwrap().assets.balance(&btc);
    assert_eq!((held.free, held.reserved), (Cash::ZERO, cash("0.4")));
    ack(&mut f, &receipt);
    assert_eq!(
        submit(&mut f, row.clone()).unwrap(),
        CapitalSubmission::Durable(receipt)
    );
    deny_at(&mut f, row.set("command_id", Json::str("stale-review")), 100);

    // One original purchase of 1 BTC for 99 USDT plus a 0.05 USDT fee.
    // The handoff and return move basis without cash or a second purchase.
    for (owner, qty, cost, fee) in [
        ("A", "0.6", "59.4", "0.03"),
        (desk, "0.4", "39.6", "0.02"),
    ] {
        let book = f.core.ledger().strategy(&strategy(owner)).unwrap();
        let balance = book.assets.balance(&btc);
        assert_eq!((balance.free, balance.reserved), (cash(qty), Cash::ZERO));
        assert_eq!(book.lots.len(), 1);
        let lot = &book.lots[0];
        assert_eq!(lot.fill_ref, Some(fill));
        assert_eq!(
            (lot.qty, lot.cost, lot.open_entry_fee().unwrap()),
            (cash(qty), cash(cost), cash(fee))
        );
    }
    assert_eq!(free(&f, desk), cash("9900.95"));
    assert_eq!(free(&f, "A"), Cash::ZERO);
    assert_eq!(f.core.personal_order_ref("manual-origin"), Some(&original));
    let capital = f.core.capital();
    assert!(capital.grant().unwrap().revoked);
    assert!(capital.confirmed_grant().is_none());
    assert_eq!(capital.committed_task_principal("main-task"), None);
    assert_eq!(capital.position_transfers().count(), 2);
    let returned = capital.position_transfers().last().unwrap();
    assert_eq!(returned.destination_strategy.as_str(), desk);
    assert_eq!(returned.destination_allocation_id, desk);
    assert_eq!(returned.sources[0].legs[0].fill_ref, fill);
    events.extend(f.core.drain_events());
    replay_history(&f, &opening, &events);
}
