use super::*;
use myrmeon_core::core::LocalNotSentReason::*;
use std::collections::BTreeMap;

// Never expose free-form provenance or exchange payloads to the desktop.
fn rejection(value: &str) -> Option<Json> {
    let mut fields = value.split(':');
    let venue = fields.next()?;
    if !matches!(venue, "binance" | "polymarket") || fields.next()? != "reject" { return None; }
    let code = fields.next()?;
    if code != "NONE" && code.parse::<i32>().is_err() { return None; }
    let category = fields.next().unwrap_or("UNKNOWN");
    if fields.next().is_some() || category.len()>48 || !category.bytes().all(|c| c.is_ascii_uppercase() || c==b'_') {return None;}
    Some(Json::object().set("source",Json::str(venue)).set("code",Json::str(code)).set("category",Json::str(category)))
}

// Preserve the venue's exact decimal identity without copying free-form
// report text. Keep IDs as strings end-to-end, including above 2^53.
fn binance_trade_id(report: &Json) -> Option<&str> {
    if report.str_field("venue").ok()? != "binance" {
        return None;
    }
    let id = report.str_field("native_trade_id").ok()?;
    if id.is_empty() || id.len() > 20 || !id.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    (id.parse::<u64>().ok()?.to_string() == id).then_some(id)
}

pub(super) fn orders_page(
    core: &EconomicCore, orders: &[(&LogicalOrderId, &OrderEntry)], events: &[&DomainEvent],
    owner: &StrategyId, offset: usize, limit: usize,
) -> (Json,Json) {
    let selected = orders.iter().skip(offset).take(limit);
    let mut index: BTreeMap<_,_> = selected.clone().map(|(id,_)| (**id,(Vec::new(),None,0))).collect();
    for e in events {
        let Some((rows,reason,omitted)) = e.order_ref.as_ref().and_then(|id|index.get_mut(id)) else {continue};
        if e.strategy_instance.as_ref()!=Some(owner)
            && !(e.event_type == DomainEventType::OrderInstalled && e.strategy_instance.is_none()
                && e.payload.str_field("personal_book") == Ok(owner.as_str())) {continue;}
        let p=&e.payload;
        let kind=if e.event_type==DomainEventType::TransportInstalled {
            let stage=p.str_field("kind").unwrap_or("TRANSPORT_INSTALLED");
            if stage=="PROVEN_NOT_SENT" {
                for cause in [WriterQueueFull,WriterChannelClosed,SealedBeforeHandoff] {
                    if p.str_field("wire_digest").ok()==Some(cause.wire_digest().hex().as_str()) {
                        *reason=Some(Json::object().set("source",Json::str("local")).set("category",Json::str(cause.as_str())));
                    }
                }
            }
            stage
        } else {e.event_type.as_str()};
        let mut row=Json::object().set("stage",Json::str(kind))
            .set("sequence",Json::str(e.sequence.to_string()))
            .set("time_ns",Json::str(e.logical_time.ticks_ns.to_string()));
        if let Some(report)=p.get("report") {
            if report.str_field("kind").ok()==Some("REJECTED") && e.event_type==DomainEventType::OrderTerminal {
                *reason=report.str_field("provenance").ok().and_then(rejection);
            }
            if let Ok(k)=report.str_field("kind"){row=row.set("report_kind",Json::str(k));}
            if e.event_type==DomainEventType::FillApplied {
                if let Some(id) = binance_trade_id(report) {
                    row = row.set("native_trade_id", Json::str(id));
                }
                for key in ["qty","price","fee","fee_asset"] {
                    if let Ok(v)=report.str_field(key){row=row.set(key,Json::str(v));}
                }
            }
        }
        if rows.len()==32 {rows.remove(1);*omitted+=1;}
        rows.push(row);
    }
    let rows=selected.map(|(id,o)|{
        let (timeline,reason,omitted)=index.remove(*id).unwrap_or_default();
        let mut row=o.to_state_json();
        if let Json::Object(fields)=&mut row {fields.remove("fills");}
        with_order_facts(row, core, o).set("timeline",Json::array(timeline)).set("omitted_events",Json::int(omitted))
            .set("failure",reason.unwrap_or(Json::Null))
    }).collect();
    let end=offset.saturating_add(limit);
    (Json::array(rows),if end<orders.len(){Json::int(end as i64)}else{Json::Null})
}

#[test]
fn order_activity_rejects_free_form_text(){
    assert!(rejection("binance:reject:-2019:INSUFFICIENT_MARGIN").is_some());
    assert!(rejection("polymarket:reject:400:BALANCE_OR_ALLOWANCE").is_some());
    assert!(rejection("binance:reject:-2019:private error text").is_none());
    assert!(rejection("arbitrary private text").is_none());
}

// Legacy events and unsupported venues omit this optional display field.
#[test]
fn order_activity_exposes_only_canonical_binance_fill_identifiers() {
    let report = Json::object().set("venue", Json::str("binance"));
    assert_eq!(binance_trade_id(&report), None);
    for id in ["0", "701", "9007199254740993", "18446744073709551615"] {
        let row = report.clone().set("native_trade_id", Json::str(id));
        assert_eq!(binance_trade_id(&row), Some(id));
        assert_eq!(binance_trade_id(&row.set("venue", Json::str("other"))), None);
    }
    for id in ["", "01", "+1", "-1", "18446744073709551616", "1.0", "free text"] {
        assert_eq!(binance_trade_id(&report.clone().set("native_trade_id", Json::str(id))), None);
    }
}
