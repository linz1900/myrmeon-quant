use super::*;
use myrmeon_core::event::{TransportFact, TransportKind};
use myrmeon_core::ids::SendAttemptId;

fn close(f: &mut CoreFixture) -> DurableEpoch {
    DurableEpoch {
        epoch: f.core.stream_epoch(),
        durable_prefix: f.core.seq(),
        durable_digest: f.core.last_event_id().unwrap(),
        events: f.core.drain_events(),
    }
}

fn observe(f: &mut CoreFixture, epoch: u64, btc: &str, usdt: &str) -> DurableEpoch {
    f.core.set_stream_epoch(epoch);
    let at = epoch as i64 * 1000;
    let logical = LogicalTime::new(f.timeline.clone(), at);
    let balance = |asset: &str, amount: &str| Json::object()
        .set("asset", Json::str(asset))
        .set("free", Json::str(amount))
        .set("locked", Json::str("0"));
    let scope = &f.core.config().descriptor;
    let statement = Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str(scope.risk_domain.as_str()))
        .set("account", Json::str(scope.account.as_str()))
        .set("venue", Json::str(scope.venue.as_str()))
        .set("product", Json::str(scope.product.as_str()))
        .set("cutoff_ns", Json::int(at))
        .set("coverage", Json::object().set("complete", Json::Bool(true))
            .set("from_ns", Json::int(0)).set("through_ns", Json::int(at)))
        .set("balances", Json::array(vec![balance("BTC", btc), balance("USDT", usdt)]))
        .set("positions", Json::array(vec![]))
        .set("settlements", Json::array(vec![]));
    let issues = f.core.reconcile_account_witness(&statement, &logical, &MonoTime::new("boot-test", at)).unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    close(f)
}

fn working_buys(f: &mut CoreFixture, epoch: u64, generation: u64, batch: bool, suffix: &str) -> Vec<VenueReport> {
    buy_group(f, epoch, generation, 1 + usize::from(batch), suffix)
}

fn buy_group(f: &mut CoreFixture, epoch: u64, generation: u64, count: usize, suffix: &str) -> Vec<VenueReport> {
    f.core.set_stream_epoch(epoch);
    f.core.set_auth_generation(generation);
    f.logical = LogicalTime::new(f.timeline.clone(), epoch as i64 * 1000);
    f.mono = MonoTime::new("boot-test", epoch as i64 * 1000);
    let mut proposal = core_proposal(f, epoch as u32, Side::Buy, "100", "1");
    proposal.auth_generation = generation;
    for _ in 1..count {
        proposal.actions.push(proposal.actions[0].clone());
    }
    let receipt = f.core.admit(&proposal, &f.logical, &f.mono, Some(Price::parse("100").unwrap())).unwrap();
    assert_eq!(receipt.order_refs.len(), count, "{:?}", receipt.disposition);
    let mut fills = Vec::new();
    for (index, order) in receipt.order_refs.iter().enumerate() {
        let id = order.logical_order_id;
        let mut fact = TransportFact {
            writer_id: format!("writer-{epoch}{suffix}"),
            writer_sequence: index as u64 * 2 + 1,
            attempt_id: SendAttemptId::derive(id, generation, 0),
            logical_order_id: id,
            kind: TransportKind::WriterStarted,
            wire_digest: Digest::of(b"wire"),
            clock: f.mono.clone(),
            causal_ref: None,
        };
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        fact.writer_sequence += 1;
        fact.kind = TransportKind::HandedOff;
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
        let trade = format!("buy-{epoch}-{index}{suffix}");
        let mut ack = core_fill_report(f, order, &trade, VenueReportKind::Accepted, "0", "100", "0");
        ack.native_trade_id = None;
        ack.provenance = "sim-venue".into();
        f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
        let mut fill = core_fill_report(f, order, &trade, VenueReportKind::Filled, "1", "100", "0.1");
        fill.provenance = "sim-venue".into();
        fill.gross_quote = Some(Cash::parse("100").unwrap());
        fills.push(fill);
    }
    fills
}

fn buy(f: &mut CoreFixture, epoch: u64, generation: u64, batch: bool) -> (Json, DurableEpoch) {
    let fills = working_buys(f, epoch, generation, batch, "");
    let pending = paper_settlement::pending(&f.core, &f.strategy, batch).unwrap();
    for fill in fills.iter().rev() {
        f.core.apply_report(fill, &f.logical, &f.mono).unwrap();
    }
    (pending, close(f))
}

#[test]
fn paper_pending_cycle_replays_the_whole_history_and_only_the_latest_settlement() {
    let mut f = core_fixture();
    let opening = f.core.clone();
    let mut epochs = Vec::new();
    for (epoch, generation, batch, btc, cash) in [
        (1, 1, false, "6", "9899.9"),
        (3, 2, false, "7", "9799.8"),
        (5, 3, true, "9", "9599.6"),
    ] {
        let (pending, orders) = buy(&mut f, epoch, generation, batch);
        epochs.push(orders);
        epochs.push(observe(&mut f, epoch + 1, btc, cash));
        let proof = paper_settlement::witness(&opening, &epochs).unwrap_or_else(|| panic!("cycle {epoch}"));
        assert_eq!(proof.get("pending_order"), Some(&pending));
        assert_eq!(proof.str_field("settled_ledger_digest").unwrap(), paper_settlement::ledger(&f.core));
        assert!(f.core.orders().all(|(_, order)| !f.core.order_obligation_open(order)));
        if epoch == 1 {
            assert!(proof.get("service_epoch").is_none());
        } else {
            assert_eq!(proof.uint_field::<u64>("service_epoch"), Ok(epoch));
            assert_eq!(proof.uint_field::<u64>("auth_generation"), Ok(generation));
            assert_eq!(proof.uint_field::<u64>("settlement_epoch"), Ok(epoch + 1));
            assert!(paper_settlement::witness(&opening, &epochs[2..]).is_none());
        }
    }
    let mut broken = epochs.clone();
    broken[2].events.remove(0);
    assert!(paper_settlement::witness(&opening, &broken).is_none());
    let mut wrong_end = epochs.clone();
    wrong_end[4].durable_digest = epochs[0].durable_digest;
    assert!(paper_settlement::witness(&opening, &wrong_end).is_none());
    epochs[4].events.pop();
    assert!(paper_settlement::witness(&opening, &epochs).is_none());
}
