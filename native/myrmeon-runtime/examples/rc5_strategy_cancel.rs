//! Initial Worker only for check_strategy_writer_recovery.py. The harness releases
//! one strategy cancel after the placement ACK, then kills the supervised lane.
use myrmeon_core::core::proposal_for;
use myrmeon_core::event::{Action, Disposition, MarketCut};
use myrmeon_core::fixed::{Price, Qty};
use myrmeon_core::ids::{
    ChannelId, DecisionKey, DecisionSlot, LogicalOrderId, LogicalRunId, Mode, Product, Side,
    StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::market::ChannelKind;
use myrmeon_core::strategy::{ExecutionAuthorization, Program, RuleAction};
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole};
use myrmeon_runtime::{jsonutil, protocol, worker::WorkerConfig};
use std::error::Error;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;

enum Step {
    WaitBid,
    PlacementSent(String),
    WaitMarker(LogicalOrderId),
    CancelSent(String),
    Done,
}

fn connect(path: &Path, config: &WorkerConfig) -> Result<(TcpStream, u64), Box<dyn Error>> {
    let address: SocketAddr = config.service_addr.parse()?;
    let service = jsonutil::load(&path.with_file_name("service.json"))?;
    let venue = service.get("venue").ok_or("missing venue")?;
    let peer: SocketAddr = venue.str_field("addr")?.parse()?;
    let one_bid = Program::from_json(&Json::parse(
        r#"{"rules":[{
        "id":"one-bid",
        "when":{"kind":"COMPARE","left":{"kind":"BEST_BID"},"op":"EQ",
                "right":{"kind":"CONST","value":"100"}},
        "action":{"kind":"PLACE_NATIVE","side":"BUY","quantity":{"kind":"CONST","value":"1"},
                  "price":{"kind":"CONST","value":"100"},"reduce_only":false,
                  "native_order":{"order_type":"LIMIT","time_in_force":"GTC"}}
    }]}"#,
    )?)?;
    if !address.ip().is_loopback()
        || !peer.ip().is_loopback()
        || service.str_field("bind")? != config.service_addr
        || service.str_field("mode")? != "LIVE_CONTROLLED"
        || venue.str_field("adapter")? != "BINANCE_NATIVE_LOOPBACK"
        || config.mode != Mode::LiveControlled
        || config.product != Product::Spot
        || config.venue != "binance"
        || config.instrument != "BTCUSDT"
        || config.strategy_id != "s"
        || config.engine_mode != "component-plan"
        || config.decision_triggers != [ChannelKind::BookDelta]
        || config.program != one_bid
        || config.manifest.native_program_digest != Some(one_bid.digest())
    {
        return Err("expected the controlled RC5 one-bid fixture".into());
    }
    let mut socket = TcpStream::connect(address)?;
    set_timeouts(&socket, 12_000, 12_000)?;
    handshake_client(
        &mut socket,
        PeerRole::Worker,
        &config.token,
        &boot_namespace(&config.boot_file)?,
        &config.strategy_id,
    )?;
    let bindings = config.source_bindings.iter().map(|b| b.to_json()).collect();
    let install = protocol::message(protocol::WORKER_INSTALL)
        .set("strategy", Json::str(&config.strategy_id))
        .set("execution_instrument", Json::str(&config.instrument))
        .set("source_bindings", Json::array(bindings))
        .set("manifest", config.manifest.to_json())
        .set("program", config.program.to_json())
        .set("mode", Json::str(config.mode.as_str()))
        .set("logical_run", Json::str(&config.logical_run))
        .set("engine", Json::str(&config.engine_mode));
    write_frame(&mut socket, &install)?;
    let installed = read_frame(&mut socket)?;
    protocol::expect_kind(&installed, protocol::WORKER_INSTALLED)?;
    let generation = installed.uint_field::<u64>("auth_generation")?;
    let grant = ExecutionAuthorization::from_json(
        installed
            .get("execution_authorization")
            .ok_or("missing grant")?,
    )?;
    grant.validate(&config.manifest)?;
    // The setup binds manual operations to a per-lane operator reference.
    let grants = service
        .get("execution_authorizations")
        .and_then(Json::as_array)
        .ok_or("missing controlled authorizations")?;
    let [approved] = grants.as_slice() else {
        return Err("expected one static authorization".into());
    };
    let operator = service
        .get("execution_risk")
        .ok_or("missing risk settings")?
        .str_field("manual_operator")?;
    if !operator.starts_with("operator-")
        || grant.authorization_ref != operator
        || ExecutionAuthorization::from_json(approved)?.to_json() != grant.to_json()
        || grant.auth_generation != generation
        || installed.int_field("accepted_cursor")? != 0
        || installed.str_field("program_digest")? != one_bid.digest().hex()
    {
        return Err("expected a fresh RC5 fixture grant".into());
    }
    socket.set_read_timeout(None)?;
    jsonutil::save(
        &config.ready_file,
        &Json::object()
            .set("status", Json::str("READY"))
            .set("strategy", Json::str(&config.strategy_id))
            .set("pid", Json::int(std::process::id() as i64)),
    )?;
    Ok((socket, generation))
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args_os().nth(2).ok_or("expected --config PATH")?;
    let path = Path::new(&path);
    let marker = path.with_file_name("rc5-cancel-go");
    if marker.try_exists()? {
        return Err("stale RC5 marker".into());
    }
    let config = WorkerConfig::load(path)?;
    let (mut socket, generation) = connect(path, &config)?;
    let strategy = StrategyId::new(&config.strategy_id)?;
    let run = LogicalRunId::new(&config.logical_run)?;
    let venue = VenueId::new(&config.venue)?;
    let price = Price::parse("100")?;
    let qty = Qty::parse("1")?;
    let RuleAction::PlaceNative { native_order, .. } = &config.program.rules[0].action else {
        return Err("missing native order".into());
    };
    let mut step = Step::WaitBid;
    loop {
        let frame = read_frame(&mut socket)?;
        match frame.str_field("type")? {
            protocol::MARKET_CUT => {
                // Poll only on a new cut. Never hold a ticket or revision across the barrier.
                let target = match step {
                    Step::WaitBid => None,
                    Step::WaitMarker(id) if marker.is_file() => Some(id),
                    _ => continue,
                };
                let cut = MarketCut::from_json(frame.get("cut").ok_or("missing cut")?)?;
                if cut.venue.as_str() != "binance-spot"
                    || cut.instrument.as_str() != config.instrument
                    || frame.str_field("source_product")? != "SPOT"
                {
                    return Err("unexpected fixture cut".into());
                }
                if target.is_none() && cut.bids.first().map(|b| b.price) != Some(price) {
                    continue;
                }
                let account = frame.get("account").ok_or("missing account")?;
                let revision = account.uint_field::<u64>("economic_revision")?;
                let ticket = frame.get("order_validity").ok_or("missing validity")?;
                let payload = ticket.get("payload").ok_or("missing ticket payload")?;
                if account.uint_field::<u64>("auth_generation")? != generation
                    || payload.int_field("epoch")? != 1
                    || payload.str_field("cut")? != cut.cut_ref.digest().hex()
                {
                    return Err("unexpected fixture generation, epoch or cut".into());
                }
                let action = match target {
                    Some(target) => Action::Cancel {
                        venue: venue.clone(),
                        instrument: cut.instrument.clone(),
                        target,
                    },
                    None => Action::PlaceNative {
                        venue: venue.clone(),
                        instrument: cut.instrument.clone(),
                        product: config.product,
                        side: Side::Buy,
                        price,
                        qty,
                        total_pusd: None,
                        reduce_only: false,
                        native_order: native_order.clone(),
                    },
                };
                let trigger = TriggerKey {
                    mode: config.mode,
                    logical_run: run.clone(),
                    scope: cut.cut_ref.scope.clone(),
                    schedule_digest: cut.cut_ref.schedule_digest,
                    channel: ChannelId::new("BOOK_DELTA")?,
                    canonical_occurrence_key: cut.cut_ref.source_identity.clone(),
                };
                let key = DecisionKey {
                    strategy_id: strategy.clone(),
                    strategy_version: config.manifest.strategy_version.clone(),
                    trigger_digest: trigger.digest(),
                    predecessor_revision: revision,
                    decision_slot: DecisionSlot(1),
                };
                let mut proposal = proposal_for(
                    key,
                    trigger,
                    cut.cut_ref,
                    strategy.clone(),
                    run.clone(),
                    generation,
                    revision,
                    vec![action],
                );
                let pending = proposal.decision_key.as_string();
                step = if target.is_some() {
                    Step::CancelSent(pending)
                } else {
                    // The calculation source and the Service's execution venue differ.
                    let book = MarketCut::from_json(
                        frame
                            .get("execution_book")
                            .ok_or("missing execution book")?,
                    )?;
                    if frame.str_field("execution_product")? != "SPOT"
                        || book.instrument != cut.instrument
                    {
                        return Err("unexpected execution book".into());
                    }
                    proposal
                        .dependencies
                        .push(protocol::execution_price_ref(&book, config.product));
                    Step::PlacementSent(pending)
                };
                let request =
                    protocol::proposal_message(&proposal).set("order_validity", ticket.clone());
                write_frame(&mut socket, &request)?;
            }
            protocol::DECISION_RECEIPT => {
                let receipt = protocol::receipt_from(&frame)?;
                println!("{}", receipt.to_json().canonical_string());
                if !matches!(receipt.disposition, Disposition::Accepted) {
                    return Err("fixture proposal rejected".into());
                }
                step = match &step {
                    Step::PlacementSent(key) if *key == receipt.decision_key => {
                        let [order] = receipt.order_refs.as_slice() else {
                            return Err("expected exactly one placement order".into());
                        };
                        Step::WaitMarker(order.logical_order_id)
                    }
                    Step::CancelSent(key) if *key == receipt.decision_key => Step::Done,
                    _ => return Err("unexpected fixture receipt".into()),
                };
            }
            protocol::ERROR => {
                return Err(format!("service error {}", frame.canonical_string()).into())
            }
            _ => {}
        }
    }
}
