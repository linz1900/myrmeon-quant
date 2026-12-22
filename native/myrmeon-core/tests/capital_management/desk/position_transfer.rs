//! Offline acceptance for handing existing Polymarket inventory to a
//! continuous strategy on the same account. Every quantity and price below is
//! a synthetic fixture: nothing here is a product default or live proposal.
use super::*;
use myrmeon_core::event::Action;

const NEW: &str = "steelers-sell";

const OLD: &str = "steelers-five";

/// The synthetic Polymarket wallet of `poly_recovery::wallet`, with a venue
/// minimum order notional small enough for the illustrative 15 x 0.012 order.
fn wallet(mode: Mode) -> Fixture {
    let mut f = spot_core();
    let mut cfg = config(Product::PredictionClaim, "PM.YES");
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
    assert!(EconomicCore::from_state_json(&value).is_err());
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
