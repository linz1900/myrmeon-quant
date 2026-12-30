//! Read-only attribution for a single local cash IOC. The caller must get
//! the original response commitment from the independent simulator owner.
//! This checks origin only. It cannot settle a trade or prove account coverage.
use myrmeon_core::{
    core::EconomicCore,
    event::{ApprovedOrderRef, VenueReport, VenueReportKind},
    ids::Product,
    listing::SpotTerms,
    Digest, Json,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    External,
    Disputed,
    Matched,
}

/// At the point of simulated submission, bind the exact pre-reply image,
/// approved order, historical terms and entire returned native response.
/// A reader must never use a locally recomputed value as the trusted pin.
pub fn commitment(
    admission: &EconomicCore,
    terms: &SpotTerms,
    order: &ApprovedOrderRef,
    reports: &[VenueReport],
) -> Option<Digest> {
    let cfg = admission.config();
    let scope = &cfg.descriptor;
    let entry = admission.order(&order.logical_order_id)?;
    let mut receipts = admission
        .accepted_receipts()
        .flat_map(|receipt| &receipt.order_refs)
        .filter(|candidate| candidate.logical_order_id == order.logical_order_id);
    if receipts.next()? != order
        || receipts.next().is_some()
        || order.mode != scope.mode
        || order.mode.uses_native_venue()
        || order.product != Product::Spot
        || scope.product != order.product
        || order.domain != scope.risk_domain
        || order.venue != scope.venue
        || order.instrument != scope.instrument
        || terms.id().venue != order.venue
        || terms.id().listing != order.instrument
        || terms.assets() != (&cfg.base, &cfg.quote)
        || terms.fee_bps() != cfg.fee_bps
        || order.client_order_id != entry.client_order_id
        || entry.venue_order_id.is_some()
        || entry.strategy != order.strategy_instance
        || !entry.handed_off
        || !entry.fills.is_empty()
        || !admission.order_obligation_open(entry)
        || order.buy_budget.is_some()
        || order.native_order.is_some()
    {
        return None;
    }
    terms.check_order(order.mode, order.price, order.qty).ok()?;
    let (ack, tail) = reports.split_first()?;
    if ack.kind != VenueReportKind::Accepted
        || ack.venue_order_id.is_empty()
        || ack.native_trade_id.is_some()
        || ack.price != order.price
        || !ack.qty.is_zero()
        || !ack.fee.is_zero()
        || ack.gross_quote.is_some()
        || !matches!(
            tail.last()?.kind,
            VenueReportKind::Filled | VenueReportKind::Canceled
        )
        || tail[..tail.len() - 1]
            .iter()
            .any(|r| r.kind != VenueReportKind::PartiallyFilled)
        || reports.iter().any(|r| {
            r.venue != scope.venue
                || r.instrument != scope.instrument
                || r.account != scope.account
                || r.venue_order_id != ack.venue_order_id
                || r.client_order_id != order.client_order_id.as_str()
                || r.claim_position.is_some()
                || r.fee_asset != cfg.quote
                || r.time.timeline_id != *admission.timeline()
        })
    {
        return None;
    }
    Some(Digest::of_json(
        &Json::object()
            .set("schema", Json::str("local-cash-placement/1"))
            .set("terms", Json::str(terms.digest().hex()))
            .set(
                "admission",
                Json::str(Digest::of_json(&admission.recovery_image().ok()?).hex()),
            )
            .set("order", order.to_json())
            .set(
                "response",
                Json::array(reports.iter().map(VenueReport::to_json).collect()),
            ),
    ))
}

/// A client ID, the accepted strategy action and a matching trade are all
/// insufficient without the pre-loss commitment and original native receipt.
pub fn classify(
    retained: Option<Digest>,
    admission: &EconomicCore,
    terms: &SpotTerms,
    order: &ApprovedOrderRef,
    reports: &[VenueReport],
    observed: &[VenueReport],
) -> Origin {
    let Some(pin) = retained else {
        return Origin::External;
    };
    if reports.first().map(|r| r.kind) != Some(VenueReportKind::Accepted) {
        return Origin::External;
    }
    // This adapter retains the full ordered simulator tail, without a
    // transport timestamp rewrite. Never discard earlier contrary evidence.
    if &reports[1..] == observed && commitment(admission, terms, order, reports) == Some(pin) {
        Origin::Matched
    } else {
        Origin::Disputed
    }
}
