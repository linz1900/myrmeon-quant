//! Wire messages for the trusted service, worker, venue, journal and control paths.

use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{
    ControlCommand, DecisionProposal, DecisionReceipt, DomainEvent, ExactCutRef, JournalAck,
    MarketCut, VenueReport,
};
use myrmeon_core::json::Json;
use myrmeon_core::market::{
    AdapterCapability, ChannelKind, NormalizedMarketEvent, SourceBinding,
};

/// A market cut's legacy scope string omits the product. Bind the risk-price
/// input to the actual execution market, including when spot and perp share a symbol.
pub fn execution_price_ref(
    book: &MarketCut,
    product: myrmeon_core::ids::Product,
) -> myrmeon_core::ids::Digest {
    myrmeon_core::ids::Digest::of_json(&Json::array(vec![
        Json::str("myrmeon-execution-price/1"),
        Json::str(book.venue.as_str()),
        Json::str(product.as_str()),
        Json::str(book.instrument.as_str()),
        Json::str(book.cut_ref.digest().hex()),
    ]))
}

/// The immutable execution evidence is visible only in its own logical namespace,
/// no earlier than both publication boundaries and through its original deadline.
/// This is not a strategy fact's freshness window or an order's send deadline.
pub(crate) fn execution_cut_visible_at(
    cut: &ExactCutRef, time: &myrmeon_core::time::LogicalTime,
) -> bool {
    cut.logical_time.timeline_id == time.timeline_id
        && cut.logical_time.ticks_ns <= time.ticks_ns
        && cut.available_at_ns <= time.ticks_ns
        && time.ticks_ns <= cut.original_deadline_ns
}

/// Typed frames can refer to an older exact cut. Their observation time is determined
/// by the delivered facts, not that cut. Use the whole frame, including facts that
/// the Worker may later classify or deduplicate, to pin execution at dispatch.
pub(crate) fn typed_observation_time(
    events: &[NormalizedMarketEvent],
) -> Option<myrmeon_core::time::LogicalTime> {
    let first = events.first()?;
    let mut at = first.available_at_ns.max(first.logical_time.ticks_ns);
    for event in &events[1..] {
        if event.logical_time.timeline_id != first.logical_time.timeline_id { return None; }
        at = at.max(event.available_at_ns).max(event.logical_time.ticks_ns);
    }
    Some(myrmeon_core::time::LogicalTime::new(first.logical_time.timeline_id.clone(), at))
}

pub const HELLO: &str = "HELLO";
pub const WELCOME: &str = "WELCOME";
pub const ERROR: &str = "ERROR";
pub const MARKET_CUT: &str = "MARKET_CUT";
/// Typed real-time market-event relay frame (MC/1 D02/MC-01).
///
/// The compact `MARKET_CUT` frame carries the exact pinned book cut and the book-channel
/// events derived from it. Every other channel (`TRADE`, `QUOTE`, `PERP_MARK`,
/// `PERP_INDEX`, `PERP_FUNDING`, `PERP_OPEN_INTEREST`, `OBSERVATION`) is relayed through
/// this dedicated typed frame so a Reader can publish the full declared channel set to
/// subscribed Workers without fabricating a cut or coalescing events. `boundary` is the
/// exact cut reference the typed fact was published against (the same identity history
/// uses), never synthesized market data.
pub const MARKET_EVENT: &str = "MARKET_EVENT";
/// Reader capability announcement sent once after the authenticated handshake, before any
/// market frame. It declares exactly which channels/depth/schema the feed provides and the
/// authorized public-data scope; the service validates it against its configured data
/// authorization and reports it in the status/report surface.
pub const READER_CAPABILITY: &str = "READER_CAPABILITY";
/// Acknowledgement that a Reader's declared capability/bindings are authorized for this
/// lane. Sent before the Reader may publish market facts.
pub const READER_AUTHORIZED: &str = "READER_AUTHORIZED";
pub const WORKER_INSTALL: &str = "WORKER_INSTALL";
pub const WORKER_INSTALLED: &str = "WORKER_INSTALLED";
pub const DECISION_PROPOSAL: &str = "DECISION_PROPOSAL";
pub const DECISION_RECEIPT: &str = "DECISION_RECEIPT";
pub const ACCOUNT_VIEW: &str = "ACCOUNT_VIEW";
pub const CONTROL_COMMAND: &str = "CONTROL_COMMAND";
pub const CONTROL_RESULT: &str = "CONTROL_RESULT";
pub const STATUS_REPORT: &str = "STATUS_REPORT";
pub const VENUE_MARKET: &str = "VENUE_MARKET";
/// Distinct envelope so a pre-interval simulator cannot execute FOK as IOC.
pub const INTERVAL_PAPER_ORDER: &str = "INTERVAL_PAPER_ORDER_V2";
pub const VENUE_ORDER: &str = "VENUE_ORDER";
pub const VENUE_REPORTS: &str = "VENUE_REPORTS";
pub const VENUE_ERROR: &str = "VENUE_ERROR";
pub const JOURNAL_STREAM_HEAD: &str = "JOURNAL_STREAM_HEAD";
pub const JOURNAL_PAPER_WRITER: &str = "JOURNAL_PAPER_WRITER";
pub const JOURNAL_PAPER_NAMESPACE: &str = "JOURNAL_PAPER_NAMESPACE";
pub const JOURNAL_ADOPT_CHAIN: &str = "JOURNAL_ADOPT_CHAIN";
pub const JOURNAL_APPEND: &str = "JOURNAL_APPEND";
pub const JOURNAL_ACK: &str = "JOURNAL_ACK";
pub const JOURNAL_VERIFY: &str = "JOURNAL_VERIFY";
pub const JOURNAL_PING: &str = "JOURNAL_PING";
pub const JOURNAL_PONG: &str = "JOURNAL_PONG";
pub const STOP_ACK: &str = "STOP_ACK";

pub fn message(kind: &str) -> Json {
    Json::object().set("type", Json::str(kind))
}

pub fn kind(value: &Json) -> Result<&str> {
    value.str_field("type")
}

pub fn expect_kind(value: &Json, expected: &str) -> Result<()> {
    let observed = kind(value)?;
    if observed != expected {
        return Err(EconError::InvalidInput(format!(
            "expected message {expected}, got {observed}"
        )));
    }
    Ok(())
}

pub fn market_cut(cut: &MarketCut, account: Option<Json>) -> Json {
    let mut message = message(MARKET_CUT).set("cut", cut.to_json());
    if let Some(view) = account {
        message = message.set("account", view);
    }
    message
}

pub fn market_cut_with_events(
    cut: &MarketCut,
    account: Option<Json>,
    events: &[myrmeon_core::market::NormalizedMarketEvent],
) -> Json {
    let mut message = market_cut(cut, account);
    if !events.is_empty() {
        message = message.set(
            "events",
            Json::array(events.iter().map(|event| event.to_json()).collect()),
        );
    }
    message
}

/// One typed-event relay frame. `events` preserves the Reader's source order; `boundary` is
/// the exact cut reference of the last published pinned cut for that source (a real
/// identity, never a fabricated cut). `account` carries the per-strategy account view so a
/// typed-only Worker step still sees the same economic revision as its cut-driven steps.
pub fn market_event(
    events: &[NormalizedMarketEvent],
    boundary: Option<&ExactCutRef>,
    account: Option<Json>,
) -> Json {
    let mut message = message(MARKET_EVENT).set(
        "events",
        Json::array(events.iter().map(NormalizedMarketEvent::to_json).collect()),
    );
    if let Some(reference) = boundary {
        message = message.set("boundary", reference.to_json());
    }
    if let Some(view) = account {
        message = message.set("account", view);
    }
    message
}

/// Decode a typed relay frame: `(events, boundary, account view)`.
pub fn market_event_from(value: &Json) -> Result<(Vec<NormalizedMarketEvent>, Option<ExactCutRef>, Option<Json>)> {
    expect_kind(value, MARKET_EVENT)?;
    let events = value
        .get("events")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("missing events".into()))?
        .iter()
        .map(NormalizedMarketEvent::from_json)
        .collect::<Result<Vec<_>>>()?;
    let boundary = match value.get("boundary") {
        Some(Json::Null) | None => None,
        Some(raw) => Some(ExactCutRef::from_json(raw)?),
    };
    Ok((events, boundary, value.get("account").cloned()))
}

/// Reader-declared market capability: exactly what the connected feed provides.
#[derive(Debug, Clone)]
pub struct MarketCapability {
    /// Feed identity, e.g. `binance-usdm-perp:wire` / `synthetic-spot:fixture`.
    pub feed: String,
    pub capability: AdapterCapability,
    pub bindings: Vec<SourceBinding>,
    /// Honest qualification status: fixtures are deterministic tests and can never be
    /// reported as live public-market qualification.
    pub qualification: Json,
}

impl MarketCapability {
    /// Whether this feed provides `binding` at its declared depth. Returns a named reason
    /// when it does not, so an unsupported declaration is reported instead of silently
    /// never being delivered.
    pub fn supports(&self, binding: &SourceBinding) -> std::result::Result<(), &'static str> {
        if binding.venue.as_str() != self.capability.venue.as_str() {
            return Err("SOURCE_VENUE_NOT_PROVIDED");
        }
        if binding.product != self.capability.product {
            return Err("SOURCE_PRODUCT_NOT_PROVIDED");
        }
        if !self.capability.channels.contains(&binding.channel) {
            return Err("CHANNEL_NOT_PROVIDED");
        }
        if binding.required_depth > self.capability.max_depth {
            return Err("DECLARED_DEPTH_NOT_PROVIDED");
        }
        if binding.schema_version != self.capability.schema_version {
            return Err("SOURCE_SCHEMA_NOT_PROVIDED");
        }
        if binding.channel == ChannelKind::Custom && (binding.validate().is_err()
            || !self.bindings.iter().any(|b| b.channel == binding.channel && b.alias == binding.alias
                && b.venue == binding.venue && b.product == binding.product && b.instrument == binding.instrument
                && b.authorized_scope == binding.authorized_scope && b.schema_version == binding.schema_version
                && b.validate().is_ok())) {
            return Err("CUSTOM_BINDING_NOT_PROVIDED");
        }
        Ok(())
    }
}

pub fn reader_capability(
    feed: &str,
    capability: &AdapterCapability,
    bindings: &[SourceBinding],
    qualification: &Json,
) -> Json {
    message(READER_CAPABILITY)
        .set("feed", Json::str(feed))
        .set("capability", capability.to_json())
        .set(
            "bindings",
            Json::array(bindings.iter().map(SourceBinding::to_json).collect()),
        )
        .set("qualification", qualification.clone())
}

pub fn reader_capability_from(value: &Json) -> Result<MarketCapability> {
    expect_kind(value, READER_CAPABILITY)?;
    let capability = value
        .get("capability")
        .ok_or_else(|| EconError::InvalidJson("missing capability".into()))?;
    let channels = capability
        .get("channels")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("missing capability channels".into()))?
        .iter()
        .map(|item| {
            item.as_str()
                .ok_or_else(|| EconError::InvalidJson("channel is not a string".into()))
                .and_then(ChannelKind::parse)
        })
        .collect::<Result<Vec<_>>>()?;
    let parsed = AdapterCapability {
        venue: myrmeon_core::ids::VenueId::new(capability.str_field("venue")?)?,
        product: myrmeon_core::ids::Product::parse(capability.str_field("product")?)?,
        channels,
        max_depth: capability.int_field("max_depth")? as u32,
        supports_history: capability.bool_field("supports_history")?,
        schema_version: capability.str_field("schema_version")?.to_string(),
    };
    let bindings = value
        .get("bindings")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("missing bindings".into()))?
        .iter()
        .map(SourceBinding::from_json)
        .collect::<Result<Vec<_>>>()?;
    Ok(MarketCapability {
        feed: value.str_field("feed")?.to_string(),
        capability: parsed,
        bindings,
        qualification: value.get("qualification").cloned().unwrap_or(Json::Null),
    })
}

pub fn account_view(
    cash_free: myrmeon_core::fixed::Cash,
    base_free: myrmeon_core::fixed::Cash,
    position: myrmeon_core::fixed::Cash,
    economic_revision: u64,
    auth_generation: u64,
) -> Json {
    Json::object()
        .set("cash_free", Json::str(cash_free.to_canonical()))
        .set("base_free", Json::str(base_free.to_canonical()))
        .set("position", Json::str(position.to_canonical()))
        .set("economic_revision", Json::int(economic_revision as i64))
        .set("auth_generation", Json::int(auth_generation as i64))
}

pub fn proposal_message(proposal: &DecisionProposal) -> Json {
    message(DECISION_PROPOSAL).set("proposal", proposal.to_json())
}

pub fn proposal_from(value: &Json) -> Result<DecisionProposal> {
    expect_kind(value, DECISION_PROPOSAL)?;
    DecisionProposal::from_json(
        value
            .get("proposal")
            .ok_or_else(|| EconError::InvalidJson("missing proposal".into()))?,
    )
}

pub fn receipt_message(receipt: &DecisionReceipt) -> Json {
    message(DECISION_RECEIPT).set("receipt", receipt.to_json())
}

pub fn receipt_from(value: &Json) -> Result<DecisionReceipt> {
    expect_kind(value, DECISION_RECEIPT)?;
    DecisionReceipt::from_json(
        value
            .get("receipt")
            .ok_or_else(|| EconError::InvalidJson("missing receipt".into()))?,
    )
}

pub fn control_message(command: &ControlCommand) -> Json {
    message(CONTROL_COMMAND).set("command", command.to_json())
}

pub fn control_from(value: &Json) -> Result<ControlCommand> {
    expect_kind(value, CONTROL_COMMAND)?;
    ControlCommand::from_json(
        value
            .get("command")
            .ok_or_else(|| EconError::InvalidJson("missing command".into()))?,
    )
}

pub fn journal_append(stream_id: &str, epoch: u64, events: &[DomainEvent]) -> Json {
    message(JOURNAL_APPEND)
        .set("stream_id", Json::str(stream_id))
        .set("epoch", Json::int(epoch as i64))
        .set(
            "events",
            Json::array(events.iter().map(DomainEvent::to_json).collect()),
        )
}

pub fn journal_append_from(value: &Json) -> Result<(String, u64, Vec<DomainEvent>)> {
    expect_kind(value, JOURNAL_APPEND)?;
    let stream_id = value.str_field("stream_id")?.to_string();
    let epoch = value.int_field("epoch")? as u64;
    let events = value
        .get("events")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("missing events".into()))?
        .iter()
        .map(DomainEvent::from_json)
        .collect::<Result<Vec<_>>>()?;
    // A feature-unified Core dependency can decode this research event.
    // Only an opt-in library test may append one, in its own disposable stream.
    let fixture = cfg!(all(test, feature = "capital-controlled-fixtures", feature = "local-covered-journal"))
        && stream_id == "domain:dated";
    if fixture && events.is_empty() {
        return Err(EconError::Unsupported("empty local delivery epoch"));
    }
    for event in &events {
        let dated = event.event_type.as_str() == "LOCAL_COVERED_TRANSITION_V1";
        if dated != fixture || (dated && (event.domain_id.as_str() != "dated"
            || event.stream_epoch != epoch || event.auth_generation != 0)) {
            return Err(EconError::Unsupported("local delivery Journal isolation"));
        }
    }
    Ok((stream_id, epoch, events))
}

pub fn journal_ack_message(ack: &JournalAck) -> Json {
    message(JOURNAL_ACK).set("ack", ack.to_json())
}

pub fn journal_ack_from(value: &Json) -> Result<JournalAck> {
    expect_kind(value, JOURNAL_ACK)?;
    JournalAck::from_json(
        value
            .get("ack")
            .ok_or_else(|| EconError::InvalidJson("missing ack".into()))?,
    )
}

pub fn venue_market(seq: u64, bids: &[myrmeon_core::event::Level], asks: &[myrmeon_core::event::Level], last_price: Option<myrmeon_core::fixed::Price>) -> Json {
    message(VENUE_MARKET)
        .set("seq", Json::int(seq as i64))
        .set(
            "bids",
            Json::array(bids.iter().map(|l| l.to_json()).collect()),
        )
        .set(
            "asks",
            Json::array(asks.iter().map(|l| l.to_json()).collect()),
        )
        .set(
            "last_price",
            match last_price {
                Some(p) => Json::str(p.to_canonical()),
                None => Json::Null,
            },
        )
}

pub fn venue_order(
    client_order_id: &str,
    logical_order_id: &str,
    side: myrmeon_core::ids::Side,
    price: myrmeon_core::fixed::Price,
    qty: myrmeon_core::fixed::Qty,
    attempt_id: &str,
) -> Json {
    message(VENUE_ORDER)
        .set("client_order_id", Json::str(client_order_id))
        .set("logical_order_id", Json::str(logical_order_id))
        .set("side", Json::str(side.as_str()))
        .set("price", Json::str(price.to_canonical()))
        .set("qty", Json::str(qty.to_canonical()))
        .set("attempt_id", Json::str(attempt_id))
}

/// Encode the constraints the economic owner actually funded.
pub fn approved_venue_order(order: &myrmeon_core::event::ApprovedOrderRef, attempt_id: &str) -> Json {
    let message = venue_order(
        order.client_order_id.as_str(),
        &order.logical_order_id.hex(),
        order.side,
        order.price,
        order.qty,
        attempt_id,
    )
    .set("instrument", Json::str(order.instrument.as_str()));
    let message = match &order.native_order {
        Some(terms) => terms.write(message),
        None => message,
    };
    let message = match &order.perp_estimate {
        Some(estimate) => estimate.write(message),
        None => message,
    };
    let message = if let Some(reference) = &order.close_authority_ref {
        message.set("close_authority_ref", Json::str(reference))
    } else { message };
    if order.product==myrmeon_core::ids::Product::PredictionClaim {
        let m=message.set("product",Json::str(order.product.as_str()));
        match order.buy_budget {Some(b)=>b.write(m),None=>m}
    } else if order.product == myrmeon_core::ids::Product::Perpetual {
        message
            .set("product", Json::str(order.product.as_str()))
            .set("perp_options", order.perp_options.to_json())
    } else {
        match order.buy_budget {
            Some(budget) => budget.write_for(order.product, message),
            None => message,
        }
    }
}

pub fn venue_reports(reports: &[VenueReport]) -> Json {
    message(VENUE_REPORTS).set(
        "reports",
        Json::array(reports.iter().map(|r| r.to_json()).collect()),
    )
}

pub fn venue_reports_from(value: &Json) -> Result<Vec<VenueReport>> {
    expect_kind(value, VENUE_REPORTS)?;
    value
        .get("reports")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("missing reports".into()))?
        .iter()
        .map(VenueReport::from_json)
        .collect()
}

pub fn error_message(code: &str, detail: &str) -> Json {
    message(ERROR)
        .set("code", Json::str(code))
        .set("detail", Json::str(detail))
}

pub fn status_report(
    mode: &str,
    stopped: bool,
    seq: u64,
    economic_revision: u64,
    open_orders: usize,
    fills: usize,
    journal_received: u64,
    journal_durable: u64,
    gateway_sent: u64,
) -> Json {
    message(STATUS_REPORT)
        .set("mode", Json::str(mode))
        .set("stopped", Json::Bool(stopped))
        .set("seq", Json::int(seq as i64))
        .set("economic_revision", Json::int(economic_revision as i64))
        .set("open_orders", Json::int(open_orders as i64))
        .set("fills", Json::int(fills as i64))
        .set("journal_received", Json::int(journal_received as i64))
        .set("journal_durable", Json::int(journal_durable as i64))
        .set("gateway_sent", Json::int(gateway_sent as i64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::fixed::{Cash, Price};
    use myrmeon_core::ids::{InstrumentId, Product};

    fn binding(alias: &str, channel: ChannelKind) -> SourceBinding {
        SourceBinding {
            alias: alias.into(),
            venue: myrmeon_core::ids::VenueId::new("binance-usdm").unwrap(),
            product: Product::Perpetual,
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            channel,
            schema_version: "binance-usdm-perp-wire/1".into(),
            required_fields: vec!["funding_rate".into()],
            required_depth: 0,
            freshness_ns: 0,
            authorized_scope: "data:controlled:read".into(),
        }
    }

    fn funding_event(sequence: u64) -> NormalizedMarketEvent {
        let binding = binding("perp-funding", ChannelKind::PerpFunding);
        NormalizedMarketEvent {
            kind: binding.channel,
            schema_version: binding.schema_version.clone(),
            binding,
            native_occurrence_id: format!("funding:{sequence}"),
            source_sequence: sequence,
            source_generation: 1,
            occurred_at_ns: Some(sequence as i64),
            received_at_ns: sequence as i64,
            available_at_ns: sequence as i64,
            logical_time: myrmeon_core::time::LogicalTime::new(
                myrmeon_core::time::TimelineId::new("tl").unwrap(),
                sequence as i64,
            ),
            provenance: "test".into(),
            rules_version: "rules/1".into(),
            continuity: myrmeon_core::market::Continuity::complete(),
            payload: myrmeon_core::market::MarketPayload::PerpFunding {
                rate: Cash::parse("0.0001").unwrap(),
                next_funding_ns: None,
            },
        }
    }

    #[test]
    fn execution_evidence_uses_original_deadline_and_actual_typed_time() {
        use myrmeon_core::time::{LogicalTime, TimelineId};
        let tl = TimelineId::new("tl").unwrap();
        let boundary = ExactCutRef {
            scope: myrmeon_core::ids::ScopeId::new("binance-usdm-BTCUSDT").unwrap(),
            source_generation: 1, apply_sequence: 2, source_identity: "snapshot:2".into(),
            schedule_digest: myrmeon_core::ids::Digest::of(b"schedule"),
            rules_version: "rules/1".into(), occurred_at_ns: Some(2), received_at_ns: 2,
            available_at_ns: 3, logical_time: LogicalTime::new(tl.clone(), 2),
            original_deadline_ns: 6,
        };
        let digest = boundary.digest();
        for (at, expected) in [(2,false),(3,true),(5,true),(6,true),(7,false)] {
            assert_eq!(execution_cut_visible_at(&boundary, &LogicalTime::new(tl.clone(),at)), expected);
        }
        assert!(!execution_cut_visible_at(&boundary, &LogicalTime::new(TimelineId::new("other").unwrap(),5)));
        let mut later = funding_event(5);
        later.available_at_ns = 7;
        let facts = vec![funding_event(4), later];
        let observed = typed_observation_time(&facts).unwrap();
        assert_eq!(observed.ticks_ns,7);
        assert!(!execution_cut_visible_at(&boundary,&observed));
        assert_eq!(boundary.digest(),digest);
        let mut mixed = facts;
        mixed[1].logical_time.timeline_id = TimelineId::new("other").unwrap();
        assert!(typed_observation_time(&mixed).is_none());
    }

    #[test]
    fn typed_relay_frame_roundtrips_with_exact_boundary_and_account() {
        let events = vec![funding_event(3), funding_event(4)];
        let boundary = ExactCutRef {
            scope: myrmeon_core::ids::ScopeId::new("binance-usdm-BTCUSDT").unwrap(),
            source_generation: 1,
            apply_sequence: 2,
            source_identity: "snapshot:1".into(),
            schedule_digest: myrmeon_core::ids::Digest::of(b"schedule"),
            rules_version: "rules/1".into(),
            occurred_at_ns: Some(1),
            received_at_ns: 1,
            available_at_ns: 1,
            logical_time: myrmeon_core::time::LogicalTime::new(
                myrmeon_core::time::TimelineId::new("tl").unwrap(),
                1,
            ),
            original_deadline_ns: 1,
        };
        let frame = market_event(
            &events,
            Some(&boundary),
            Some(account_view(
                Cash::parse("100").unwrap(),
                Cash::ZERO,
                Cash::ZERO,
                7,
                1,
            )),
        );
        let (decoded, decoded_boundary, account) = market_event_from(&frame).unwrap();
        assert_eq!(decoded, events);
        assert_eq!(decoded_boundary, Some(boundary));
        assert_eq!(
            account
                .as_ref()
                .and_then(|value| value.get("economic_revision"))
                .and_then(Json::as_i64),
            Some(7)
        );
        // A relay frame must never be confused with a cut frame.
        assert!(market_event_from(&market_cut(
            &MarketCut {
                venue: myrmeon_core::ids::VenueId::new("binance-usdm").unwrap(),
                instrument: InstrumentId::new("BTCUSDT").unwrap(),
                cut_ref: decoded_boundary.unwrap(),
                bids: Vec::new(),
                asks: Vec::new(),
                last_price: Some(Price::parse("100").unwrap()),
            },
            None,
        ))
        .is_err());
    }

    #[test]
    fn reader_capability_roundtrips_and_reports_unsupported_explicitly() {
        let capability = AdapterCapability {
            venue: myrmeon_core::ids::VenueId::new("binance-usdm").unwrap(),
            product: Product::Perpetual,
            channels: vec![
                ChannelKind::BookSnapshot,
                ChannelKind::Trade,
                ChannelKind::PerpFunding,
            ],
            max_depth: 3,
            supports_history: true,
            schema_version: "binance-usdm-perp-wire/1".into(),
        };
        let bindings = vec![
            binding("perp-book-snapshot", ChannelKind::BookSnapshot),
            binding("perp-funding", ChannelKind::PerpFunding),
        ];
        let qualification = Json::object().set("live_public_qualified", Json::Bool(false));
        let frame = reader_capability(
            "binance-usdm-perp:fixture",
            &capability,
            &bindings,
            &qualification,
        );
        let decoded = reader_capability_from(&frame).unwrap();
        assert_eq!(decoded.feed, "binance-usdm-perp:fixture");
        assert_eq!(decoded.capability, capability);
        assert_eq!(decoded.bindings, bindings);
        // Declared channels are supported only when actually provided.
        assert!(decoded.supports(&bindings[1]).is_ok());
        let mut unsupported_channel = bindings[1].clone();
        unsupported_channel.channel = ChannelKind::Observation;
        assert_eq!(
            decoded.supports(&unsupported_channel),
            Err("CHANNEL_NOT_PROVIDED")
        );
        // Declared full depth is provided or reported unsupported.
        let mut deep = bindings[0].clone();
        deep.required_depth = 10;
        assert_eq!(
            decoded.supports(&deep),
            Err("DECLARED_DEPTH_NOT_PROVIDED")
        );
        let mut wrong_scope = bindings[1].clone();
        wrong_scope.schema_version = "other/1".into();
        assert_eq!(decoded.supports(&wrong_scope), Err("SOURCE_SCHEMA_NOT_PROVIDED"));
    }
}
