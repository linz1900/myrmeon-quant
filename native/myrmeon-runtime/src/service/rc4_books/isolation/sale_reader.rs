//! The caller keeps this Reader connected through the final write check.
use super::*;
use myrmeon_core::event::{ExactCutRef, Level};
use myrmeon_core::ids::ScopeId;
use myrmeon_core::wire_capabilities::RULES_VERSION;

pub(super) fn send(addr: SocketAddr, cfg: &ServiceConfig) -> TcpStream {
    assert!(addr.ip().is_loopback());
    let boot = boot_namespace(&cfg.boot_file).unwrap();
    let mut socket = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    set_timeouts(&socket, 5000, 5000).unwrap();
    socket.set_nodelay(true).unwrap();
    handshake_client(&mut socket, PeerRole::Reader, &cfg.token, &boot, "reader").unwrap();

    let (announcement, cut) = feed(cfg, 1);
    write_frame(&mut socket, &announcement).unwrap();
    let clock = AuthorityClockHandle::new(boot);
    let message =
        protocol::market_cut(&cut, None).set("published_utc_ns", Json::int(clock.utc_now_ns()));
    write_frame(&mut socket, &message).unwrap();
    socket
}

fn feed(cfg: &ServiceConfig, seq: u64) -> (Json, MarketCut) {
    let boot = boot_namespace(&cfg.boot_file).unwrap();
    let source = c_worker::market_source();
    let (manifest, _) = c_worker::strategy(cfg.order_deadline_ns);
    let binding = &manifest.source_bindings[0];
    authorize_binding_in(&cfg.market_sources, binding).unwrap();
    let capability = AdapterCapability {
        venue: binding.venue.clone(),
        product: binding.product,
        channels: source.channels.clone(),
        max_depth: 1,
        supports_history: false,
        schema_version: binding.schema_version.clone(),
    };
    let announcement = protocol::reader_capability(
        "rc4-compact",
        &capability,
        &manifest.source_bindings,
        &Json::object().set("fixture", Json::Bool(true)),
    );
    let level = |price| Level {
        price: Price::parse(price).unwrap(),
        qty: Qty::parse("1").unwrap(),
    };
    let clock = AuthorityClockHandle::new(boot);
    let timeline = TimelineId::new(cfg.timeline.clone()).unwrap();
    let visible_ns = clock.utc_now_ns();
    let cut = MarketCut {
        venue: binding.venue.clone(),
        instrument: binding.instrument.clone(),
        cut_ref: ExactCutRef {
            scope: ScopeId::new(source.scope()).unwrap(),
            source_generation: 2,
            apply_sequence: seq,
            source_identity: format!("rc4-compact:2:{seq}"),
            schedule_digest: Digest::of(b"rc4-compact:single:5s"),
            rules_version: RULES_VERSION.into(),
            occurred_at_ns: Some(visible_ns),
            received_at_ns: visible_ns,
            available_at_ns: visible_ns,
            logical_time: LogicalTime::new(timeline, visible_ns),
            original_deadline_ns: visible_ns + 5_000_000_000,
        },
        bids: vec![level("100")],
        asks: vec![level("101")],
        last_price: None,
    };
    cut.validate().unwrap();
    (announcement, cut)
}

pub(super) fn gap(socket: &mut TcpStream, cfg: &ServiceConfig) {
    use myrmeon_core::market::{Continuity, MarketPayload, NormalizedMarketEvent, QualityStatus};
    let (manifest, _) = c_worker::strategy(cfg.order_deadline_ns);
    let binding = manifest.source_bindings[0].clone();
    let ns = AuthorityClockHandle::new(boot_namespace(&cfg.boot_file).unwrap()).utc_now_ns();
    let event = NormalizedMarketEvent {
        kind: binding.channel,
        schema_version: binding.schema_version.clone(),
        binding,
        native_occurrence_id: "rc4-compact:2:2".into(),
        source_generation: 2,
        source_sequence: 2,
        occurred_at_ns: Some(ns),
        received_at_ns: ns,
        available_at_ns: ns,
        logical_time: LogicalTime::new(TimelineId::new(cfg.timeline.clone()).unwrap(), ns),
        provenance: "rc4-compact".into(),
        rules_version: RULES_VERSION.into(),
        continuity: Continuity {
            status: QualityStatus::Gap,
            reason: "missing book update".into(),
        },
        payload: MarketPayload::Book {
            image: None,
            is_snapshot: false,
            bids: vec![Level {
                price: Price::parse("100").unwrap(),
                qty: Qty::parse("1").unwrap(),
            }],
            asks: vec![],
            update_id: Some(3),
        },
    };
    event.validate().unwrap();
    write_frame(
        socket,
        &protocol::market_event(std::slice::from_ref(&event), None, None),
    )
    .unwrap();
    // Reannouncement resets Reader statistics but must not remove the gap.
    let (announcement, compact) = feed(cfg, 2);
    write_frame(socket, &announcement).unwrap();
    write_frame(socket, &protocol::market_cut(&compact, None)).unwrap();
    // A newer cut can still carry an older occurrence.
    let (_, cut) = feed(cfg, 3);
    let mut stale = event;
    stale.continuity = Continuity::complete();
    stale.source_sequence = 1;
    stale.native_occurrence_id = "rc4-compact:2:1".into();
    stale.payload = MarketPayload::Book {
        image: None,
        is_snapshot: true,
        bids: cut.bids.clone(),
        asks: cut.asks.clone(),
        update_id: Some(1),
    };
    stale.validate().unwrap();
    write_frame(
        socket,
        &protocol::market_cut_with_events(&cut, None, &[stale]),
    )
    .unwrap();
}
