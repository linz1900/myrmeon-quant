//! Observe signed Spot order lists and reconcile every leg under the approved
//! group's durable identity. Contingent siblings share one quantity reservation.
use super::{
    conflict, invalid, spot_cancel_id, Client, FirstWrite, Method, NativeOrder, OrderTerms, RequestSpec,
    Scope, Tracker,
};
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{VenueReport, VenueReportKind as Kind};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{ClientOrderId, Digest, Product};
use myrmeon_core::json::Json;
use myrmeon_core::native_order::{NativeOrder as CoreOrder, OcoLeg};
use myrmeon_core::oms::{FillRecord, OrderEntry, OrderState};
use std::collections::BTreeMap;
use std::io;

pub(super) const OCO_PATH: &str = "/api/v3/orderList/oco";
pub(super) const LIST_PATH: &str = "/api/v3/orderList";

#[derive(Default)]
pub(super) struct ListEvidence {
    // OCO and OTO have two children, OTOCO has three. A successful lookup
    // updates only that child. Terminal status alone cannot close a page gap.
    failed: [bool; 3],
    disputed: bool,
    last_terminal_ns: Option<i64>,
    final_fill: Option<VenueReport>,
    resume: Option<Resume>,
    prior_terminal: Option<(OrderState, Option<Cash>)>,
    restore_partial: bool,
}

impl ListEvidence {
    pub(super) fn held_trade_id(&self) -> Option<&str> {
        self.final_fill.as_ref()?.native_trade_id.as_deref()
    }
}

struct Resume {
    booked: BTreeMap<i64, FillRecord>,
    matched: usize,
    quantity: Qty,
    // Cursor into the existing child histories once booked evidence verifies.
    drain: Option<(usize, Option<i64>)>,
}

fn trade_number(value: Option<&str>) -> Result<i64> {
    value
        .and_then(|s| s.parse::<i64>().ok().filter(|n| *n >= 0 && n.to_string() == s))
        .ok_or_else(|| conflict("invalid native Spot list trade identity"))
}

pub(super) fn seed_booked(tracked: &mut Tracker, order: &OrderEntry) -> Result<()> {
    let mut state = ListEvidence::default();
    if order.state.is_terminal() {
        state.prior_terminal = Some((order.state, order.terminal_cumulative_qty));
    }
    let mut booked = BTreeMap::new();
    let mut total = Cash::ZERO;
    for fill in &order.fills {
        let id = trade_number(Some(&fill.native_trade_id))?;
        if !fill.qty.is_positive()
            || order.venue_order_id.as_ref() != Some(&fill.venue_order_id)
            || booked.insert(id, fill.clone()).is_some()
        {
            return Err(conflict("invalid booked Spot list execution"));
        }
        total = total.checked_add(fill.qty)?;
    }
    if total != order.filled_qty || total > order.qty {
        return Err(conflict("invalid booked Spot list cumulative"));
    }
    if !booked.is_empty() || state.prior_terminal.is_some() {
        state.restore_partial = order.state == OrderState::Acked && total.is_positive();
        state.resume = Some(Resume {
            booked,
            matched: 0,
            quantity: myrmeon_core::ledger::cash_to_qty(total)?,
            drain: None,
        });
    }
    tracked.list_evidence = Some(Box::new(state));
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ListKind {
    Oco,
    Oto,
    Otoco,
}

impl ListKind {
    pub fn get(order_type: &str) -> Option<Self> {
        match order_type {
            "OCO" => Some(Self::Oco),
            "OTO" => Some(Self::Oto),
            "OTOCO" => Some(Self::Otoco),
            _ => None,
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Self::Oco => "oco",
            Self::Oto => "oto",
            Self::Otoco => "otoco",
        }
    }

    fn response_contingency(self) -> &'static str {
        match self {
            Self::Oco => "OCO",
            Self::Oto | Self::Otoco => "OTO",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Oco => OCO_PATH,
            Self::Oto => "/api/v3/orderList/oto",
            Self::Otoco => "/api/v3/orderList/otoco",
        }
    }
}

struct Leg<'a> {
    terms: &'a OcoLeg,
    qty: Qty,
    role: &'static str,
    fields: [&'static str; 7],
}

fn approved_legs(order: &NativeOrder) -> Result<Vec<Leg<'_>>> {
    let terms = &order.terms.approved;
    let kind = order
        .terms
        .list_kind()
        .ok_or_else(|| invalid("expected native Spot order list"))?;
    let mut legs = Vec::new();
    if kind != ListKind::Oco {
        legs.push(Leg {
            terms: terms
                .working
                .as_deref()
                .ok_or_else(|| invalid("missing working order list leg"))?,
            qty: terms
                .working_qty
                .ok_or_else(|| invalid("missing working order list quantity"))?,
            role: "working",
            fields: [
                "workingType",
                "workingClientOrderId",
                "workingPrice",
                "workingTimeInForce",
                "workingStopPrice",
                "workingTrailingDelta",
                "workingIcebergQty",
            ],
        });
    }
    let qty = if kind == ListKind::Oco {
        order.qty
    } else {
        terms
            .pending_qty
            .ok_or_else(|| invalid("missing pending order list quantity"))?
    };
    if kind == ListKind::Oto {
        legs.push(Leg {
            terms: terms
                .pending
                .as_deref()
                .ok_or_else(|| invalid("missing pending order list leg"))?,
            qty,
            role: "pending",
            fields: [
                "pendingType",
                "pendingClientOrderId",
                "pendingPrice",
                "pendingTimeInForce",
                "pendingStopPrice",
                "pendingTrailingDelta",
                "pendingIcebergQty",
            ],
        });
    } else {
        let above = terms
            .above
            .as_deref()
            .ok_or_else(|| invalid("missing above order list leg"))?;
        let below = terms
            .below
            .as_deref()
            .ok_or_else(|| invalid("missing below order list leg"))?;
        let (above_keys, below_keys) = if kind == ListKind::Oco {
            (
                [
                    "aboveType",
                    "aboveClientOrderId",
                    "abovePrice",
                    "aboveTimeInForce",
                    "aboveStopPrice",
                    "aboveTrailingDelta",
                    "aboveIcebergQty",
                ],
                [
                    "belowType",
                    "belowClientOrderId",
                    "belowPrice",
                    "belowTimeInForce",
                    "belowStopPrice",
                    "belowTrailingDelta",
                    "belowIcebergQty",
                ],
            )
        } else {
            (
                [
                    "pendingAboveType",
                    "pendingAboveClientOrderId",
                    "pendingAbovePrice",
                    "pendingAboveTimeInForce",
                    "pendingAboveStopPrice",
                    "pendingAboveTrailingDelta",
                    "pendingAboveIcebergQty",
                ],
                [
                    "pendingBelowType",
                    "pendingBelowClientOrderId",
                    "pendingBelowPrice",
                    "pendingBelowTimeInForce",
                    "pendingBelowStopPrice",
                    "pendingBelowTrailingDelta",
                    "pendingBelowIcebergQty",
                ],
            )
        };
        // Preserve the deterministic identifiers used by installed OCO lists.
        legs.push(Leg {
            terms: above,
            qty,
            role: "true",
            fields: above_keys,
        });
        legs.push(Leg {
            terms: below,
            qty,
            role: "false",
            fields: below_keys,
        });
    }
    Ok(legs)
}

fn leg_id(parent: &ClientOrderId, kind: ListKind, role: &str) -> Result<ClientOrderId> {
    let digest =
        Digest::of(format!("myrmeon:binance:{}:{}:{role}", kind.tag(), parent.as_str()).as_bytes());
    ClientOrderId::from_encoded(&format!("ol{}", &digest.hex()[..30]))
}

pub(super) fn place(order: &NativeOrder) -> Result<RequestSpec> {
    let kind = order
        .terms
        .list_kind()
        .ok_or_else(|| invalid("expected native Spot order list"))?;
    let mut fields = vec![
        ("symbol", order.instrument.as_str().into()),
        ("listClientOrderId", order.client.as_str().into()),
        ("newOrderRespType", "RESULT".into()),
    ];
    if kind == ListKind::Oco {
        fields.extend([
            ("side", order.side.as_str().into()),
            ("quantity", order.qty.to_canonical()),
        ]);
    } else {
        fields.extend([
            ("workingSide", order.side.as_str().into()),
            ("pendingSide", order.side.as_str().into()),
            (
                "workingQuantity",
                order
                    .terms
                    .approved
                    .working_qty
                    .ok_or_else(|| invalid("missing working quantity"))?
                    .to_canonical(),
            ),
            (
                "pendingQuantity",
                order
                    .terms
                    .approved
                    .pending_qty
                    .ok_or_else(|| invalid("missing pending quantity"))?
                    .to_canonical(),
            ),
        ]);
    }
    if let Some(mode) = &order.terms.approved.self_trade_prevention_mode {
        fields.push(("selfTradePreventionMode", mode.clone()));
    }
    for leg in approved_legs(order)? {
        let [order_type, client, price, tif, stop, trailing, iceberg] = leg.fields;
        let terms = leg.terms;
        fields.extend(
            [
                (order_type, Some(terms.order_type.clone())),
                (
                    client,
                    Some(leg_id(&order.client, kind, leg.role)?.as_str().to_owned()),
                ),
                (price, terms.price.map(|price| price.to_canonical())),
                (tif, terms.time_in_force.clone()),
                (stop, terms.trigger_price.map(|price| price.to_canonical())),
                (
                    trailing,
                    terms.trailing_delta.map(|delta| delta.to_string()),
                ),
                (iceberg, terms.iceberg_qty.map(Qty::to_canonical)),
            ]
            .into_iter()
            .filter_map(|(name, value)| value.map(|v| (name, v))),
        );
    }
    Ok(RequestSpec {
        method: Method::POST,
        path: kind.path(),
        fields,
    })
}

pub(super) fn child_orders(order: &NativeOrder) -> Result<Vec<NativeOrder>> {
    let kind = order
        .terms
        .list_kind()
        .ok_or_else(|| invalid("expected native Spot order list"))?;
    approved_legs(order)?
        .into_iter()
        .map(|leg| {
            let terms = OrderTerms::new(
                Product::Spot,
                order.side,
                false,
                Some(CoreOrder {
                    order_type: leg.terms.order_type.clone(),
                    time_in_force: leg.terms.time_in_force.clone(),
                    trigger_price: leg.terms.trigger_price,
                    trailing_delta: leg.terms.trailing_delta,
                    iceberg_qty: leg.terms.iceberg_qty,
                    self_trade_prevention_mode: order
                        .terms
                        .approved
                        .self_trade_prevention_mode
                        .clone(),
                    ..CoreOrder::default()
                }),
            )?;
            if leg
                .terms
                .iceberg_qty
                .is_some_and(|iceberg| iceberg > leg.qty)
            {
                return Err(invalid("iceberg exceeds approved leg quantity"));
            }
            Ok(NativeOrder {
                instrument: order.instrument.clone(),
                client: leg_id(&order.client, kind, leg.role)?,
                side: order.side,
                price: leg.terms.price.unwrap_or(order.price),
                qty: leg.qty,
                reduce_only: false,
                terms,
            })
        })
        .collect()
}

fn link(order: &NativeOrder, body: &Json, alias: bool, known: Option<i64>) -> Result<i64> {
    let list_id = body.int_field("orderListId")?;
    let client = body.str_field("listClientOrderId")?;
    let client_matches = if alias {
        client == spot_cancel_id(&order.client)
    } else {
        client == order.client.as_str()
    };
    if list_id < 0
        || known.is_some_and(|id| id != list_id)
        || body.str_field("symbol")? != order.instrument.as_str()
        || body.str_field("contingencyType")?
            != order
                .terms
                .list_kind()
                .ok_or_else(|| invalid("expected native Spot order list"))?
                .response_contingency()
        || !client_matches
    {
        return Err(invalid("Binance Spot order list list identity mismatch"));
    }
    Ok(list_id)
}

pub(super) fn observe_list(
    tracked: &mut Tracker,
    scope: &Scope,
    body: &Json,
    alias: bool,
    reports: &mut Vec<VenueReport>,
) -> Result<()> {
    let list_id = link(&tracked.order, body, alias, tracked.list_id)?;
    let orders = body
        .get("orders")
        .and_then(Json::as_array)
        .ok_or_else(|| invalid("missing Spot order list legs in list"))?;
    let approved = child_orders(&tracked.order)?;
    if orders.len() != approved.len() {
        return Err(invalid("wrong number of Binance order list legs"));
    }
    let mut children = Vec::with_capacity(approved.len());
    for order in approved {
        let row = orders
            .iter()
            .find(|row| row.str_field("clientOrderId") == Ok(order.client.as_str()))
            .ok_or_else(|| invalid("missing scoped OCO leg"))?;
        let child = row.int_field("orderId")?;
        if child <= 0
            || row.str_field("symbol")? != order.instrument.as_str()
            || children
                .iter()
                .any(|prior: &Tracker| prior.native_id == Some(child))
        {
            return Err(invalid("Binance Spot order list leg identity mismatch"));
        }
        let mut leg = Tracker::new(order);
        leg.native_id = Some(child);
        leg.list_id = Some(list_id);
        children.push(leg);
    }
    let ns = super::reports::time_ns(body.int_field("transactionTime")?)?;
    let first = tracked.list_id.is_none();
    tracked.list_id = Some(list_id);
    if tracked.children.is_empty() {
        tracked.children = children;
    } else if tracked.children.len() != children.len()
        || tracked.children.iter().zip(&children).any(|(a, b)| {
            a.native_id != b.native_id || a.order.client != b.order.client || a.list_id != b.list_id
        })
    {
        return Err(conflict("signed Spot list child identity changed"));
    }
    if first && !tracked.unknown_reported {
        reports.push(tracked.report(scope, Kind::Accepted, ns, "binance:order-list"));
    }
    Ok(())
}

impl Client {
    pub(super) fn cancel_order_list(
        &self,
        tracked: &Tracker,
        first: &mut FirstWrite<'_>,
    ) -> io::Result<()> {
        let alias = spot_cancel_id(&tracked.order.client);
        let mut fields = vec![
            ("symbol", tracked.order.instrument.as_str().into()),
            ("listClientOrderId", tracked.order.client.as_str().into()),
            ("newClientOrderId", alias),
        ];
        if let Some(id) = tracked.list_id {
            fields.push(("orderListId", id.to_string()));
        }
        let spec = RequestSpec {
            method: Method::DELETE,
            path: LIST_PATH,
            fields,
        };
        let response = self.start(&spec, Some(first))?.read()?;
        self.rate_response(&response);
        if (200..300).contains(&response.status)
            && link(&tracked.order, &response.body, true, tracked.list_id).is_ok()
            && response.body.str_field("listOrderStatus") == Ok("ALL_DONE")
        {
            return Ok(());
        }
        Err(io::Error::other(
            "Binance Spot order list cancel outcome unknown; leg observation remains active",
        ))
    }

    pub(super) fn poll_order_list(
        &self,
        tracked: &mut Tracker,
        reports: &mut Vec<VenueReport>,
    ) -> Result<()> {
        tracked.signed_list_open = false;
        if tracked.children.is_empty() {
            let original = RequestSpec {
                method: Method::GET,
                path: LIST_PATH,
                fields: vec![("origClientOrderId", tracked.order.client.as_str().into())],
            };
            let lookup = self.query_response(original)?;
            if (200..300).contains(&lookup.status) {
                observe_list(tracked, &self.scope, &lookup.body, false, reports)?;
            } else if lookup.body.int_field("code") == Ok(-2013) {
                let key = tracked
                    .list_id
                    .map(|id| ("orderListId", id.to_string()))
                    .unwrap_or_else(|| ("origClientOrderId", spot_cancel_id(&tracked.order.client)));
                let body = self.read_query(RequestSpec {
                    method: Method::GET,
                    path: LIST_PATH,
                    fields: vec![key],
                })?;
                observe_list(tracked, &self.scope, &body, true, reports)?;
            } else {
                return Err(invalid("Binance Spot order list list lookup unresolved"));
            }
        }
        let mut evidence = tracked.list_evidence.take().unwrap_or_default();
        let result = self.poll_list_turn(tracked, &mut evidence, reports);
        if matches!(result, Err(EconError::Conflict { .. } | EconError::Overflow(_))) {
            // A fresh recovery pass can adjudicate conflicting bindings. A
            // sibling lookup cannot choose a winner in the current monitor.
            evidence.disputed = true;
        }
        tracked.list_evidence = Some(evidence);
        result
    }

    fn poll_list_turn(
        &self,
        tracked: &mut Tracker,
        evidence: &mut ListEvidence,
        reports: &mut Vec<VenueReport>,
    ) -> Result<()> {
        let count = tracked.children.len();
        let kind = tracked
            .order
            .terms
            .list_kind()
            .ok_or_else(|| conflict("missing Spot list type"))?;
        let expected = if kind == ListKind::Otoco { 3 } else { 2 };
        if count != expected || evidence.disputed {
            return Err(conflict("invalid or disputed Spot list history"));
        }
        if tracked.terminal {
            return Ok(());
        }
        let list_id = tracked
            .list_id
            .ok_or_else(|| conflict("missing Spot list identity"))?;
        let draining = evidence.resume.as_ref().and_then(|r| r.drain);
        let mut leg_reports = Vec::new();
        let index;
        if let Some((leg, after)) = draining {
            // Once every booked fill is independently matched, drain rows held
            // in the children's own maps before another network observation.
            index = leg;
            leg_reports = tracked.children[leg].list_trade_page(&self.scope, after);
        } else {
            index = tracked.child_cursor % count;
            tracked.child_cursor = (index + 1) % count;
            let child = &mut tracked.children[index];
            let result = self.poll(child, &mut leg_reports);
            if let Some(ns) = leg_reports
                .iter()
                .filter(|r| r.kind.is_terminal())
                .map(|r| r.time.ticks_ns)
                .max()
            {
                evidence.last_terminal_ns = Some(evidence.last_terminal_ns.unwrap_or(0).max(ns));
            }
            evidence.failed[index] =
                result.is_err() || (child.needs_trade_page() && child.trade_cursor.is_none());
            if evidence.failed[index] {
                child.retry_list_history();
            }
            result?;
        }
        tracked.cumulative = list_cumulative(tracked, kind)?;
        let all_terminal = tracked.children.iter().all(Tracker::complete);
        // A pending execution may race an earlier observation of the working
        // order. Re-read that order before treating the list as reconciled.
        let waiting_for_working = kind != ListKind::Oco
            && !tracked.children[0].terminal
            && tracked.children[1..]
                .iter()
                .any(|child| child.cumulative.is_positive());
        let no_gaps = !waiting_for_working
            && !evidence.failed.contains(&true)
            && tracked
                .children
                .iter()
                .all(|child| child.complete() || (child.signed_list_open && !child.needs_trade_page()));
        // An attached terminal with an outstanding obligation must not
        // publish a contradictory partial before its final reason is known.
        let terminal = if tracked.cumulative == tracked.order.qty {
            OrderState::Filled
        } else if tracked
            .children
            .iter()
            .any(|c| matches!(c.terminal_status, Some((Kind::Expired, _))))
        {
            OrderState::Expired
        } else {
            OrderState::Canceled
        };
        if no_gaps
            && evidence.prior_terminal.is_some_and(|(prior, qty)| {
                !all_terminal || prior != terminal || qty.is_some_and(|q| q != Cash::from(tracked.cumulative))
            })
        {
            return Err(conflict("Spot list differs from the prior terminal"));
        }
        let parent = format!("{}:{list_id}", kind.tag());
        let delivered = evidence.consume_page(tracked, index, leg_reports, parent, no_gaps, reports)?;
        if waiting_for_working || evidence.failed.contains(&true) {
            return Err(invalid("Spot list leg or trade page unavailable"));
        }
        if evidence.resume.is_some() || !no_gaps {
            if tracked.unknown_reported {
                return Err(invalid("Spot list evidence still incomplete"));
            }
            // Cold collection can advance to the next child or trade page.
            return Ok(());
        }
        if !all_terminal && evidence.final_fill.is_some() {
            return Err(invalid(
                "Spot list shared quantity exhausted with a working sibling",
            ));
        }
        let total = match &evidence.final_fill {
            Some(last) => tracked.accounted.checked_add(last.qty)?,
            None => tracked.accounted,
        };
        if total != tracked.cumulative {
            return Err(conflict("Spot list trades do not cover the signed execution"));
        }
        if all_terminal {
            if let Some(last) = evidence.final_fill.take() {
                tracked.accounted = total;
                reports.push(last);
            } else if total < tracked.order.qty {
                let kind = if terminal == OrderState::Expired {
                    Kind::Expired
                } else {
                    Kind::Canceled
                };
                let time = evidence
                    .last_terminal_ns
                    .ok_or_else(|| conflict("missing Spot list terminal time"))?;
                let mut report = tracked.report(&self.scope, kind, time, "binance:order-list");
                report.qty = total;
                reports.push(report);
            }
            tracked.terminal = true;
        } else if (tracked.unknown_reported || evidence.restore_partial) && total.is_positive() {
            // The generic identity ACK would turn an UNKNOWN booked partial
            // into ACKED. Only verified evidence may restore its partial state.
            if !delivered {
                let mut report = tracked.report(
                    &self.scope,
                    Kind::Accepted,
                    crate::jsonutil::now_ns(),
                    myrmeon_core::oms::RECOVERED_PARTIAL_OPEN,
                );
                report.price = Price::ZERO;
                reports.push(report);
            }
            tracked.unknown_reported = false;
            evidence.restore_partial = false;
        }
        tracked.signed_list_open = !all_terminal;
        Ok(())
    }
}

impl ListEvidence {
    /// Consume one independently observed child page. Only executions new
    /// to the economic owner count as progress toward the shared quantity.
    fn consume_page(
        &mut self,
        tracked: &mut Tracker,
        index: usize,
        leg_reports: Vec<VenueReport>,
        parent: String,
        no_gaps: bool,
        reports: &mut Vec<VenueReport>,
    ) -> Result<bool> {
        let draining = self.resume.as_ref().is_some_and(|r| r.drain.is_some());
        let mut delivered = false;
        let mut after = None;
        let page_full = leg_reports.len() == 1000;
        for mut report in leg_reports {
            if !matches!(report.kind, Kind::PartiallyFilled | Kind::Filled) {
                continue;
            }
            // FULL and myTrades may describe the same fill in one poll. Use
            // only myTrades, including the actual time and any gross amount.
            if report.provenance == "binance:spot-full:order-transact-time" {
                continue;
            }
            let id = trade_number(report.native_trade_id.as_deref())?;
            let child = &tracked.children[index];
            if report.provenance != "binance:myTrades:trade-time"
                || child.native_id.map(|n| n.to_string()).as_ref() != Some(&report.venue_order_id)
                || report.client_order_id != child.order.client.as_str()
                || !child.has_list_trade(id)
                || tracked
                    .children
                    .iter()
                    .enumerate()
                    .any(|(i, other)| i != index && other.has_list_trade(id))
            {
                return Err(conflict("ambiguous Spot list trade ownership"));
            }
            after = Some(id);
            report.venue_order_id = parent.clone();
            report.client_order_id = tracked.order.client.as_str().into();
            if let Some(resume) = self.resume.as_mut() {
                if let Some(booked) = resume.booked.get(&id) {
                    if !matches_booked(booked, &report) {
                        return Err(conflict("booked Spot list trade changed"));
                    }
                    if !draining {
                        resume.matched += 1;
                    } else if booked.trade_occurrence_ns.is_none() {
                        // Upgrade only the clock of a posted execution. Core
                        // requires its original settled principal unchanged.
                        report.gross_quote = booked.gross_quote;
                        report.kind = Kind::PartiallyFilled;
                        reports.push(report);
                    }
                    continue;
                }
                if !draining {
                    continue;
                }
            }
            let next = tracked.accounted.checked_add(report.qty)?;
            if next > tracked.order.qty || next > tracked.cumulative || self.final_fill.is_some() {
                return Err(conflict("Spot list fills exceed the observed group execution"));
            }
            if next == tracked.order.qty {
                // Even a PARTIALLY_FILLED report at the funded total closes
                // the OMS. Hold this one exact trade until every child settles.
                report.kind = Kind::Filled;
                self.final_fill = Some(report);
            } else {
                tracked.accounted = next;
                report.kind = Kind::PartiallyFilled;
                reports.push(report);
                self.restore_partial = false;
                delivered = true;
            }
        }
        if let Some(resume) = self.resume.as_mut() {
            if !draining {
                if resume.matched == resume.booked.len() && (self.prior_terminal.is_none() || no_gaps) {
                    tracked.accounted = resume.quantity;
                    resume.drain = Some((0, None));
                } else if no_gaps {
                    return Err(conflict("booked Spot list trade missing"));
                }
            } else if page_full {
                resume.drain = Some((index, after));
            } else if index + 1 < tracked.children.len() {
                resume.drain = Some((index + 1, None));
            } else {
                self.resume = None;
            }
        }
        Ok(delivered)
    }
}

fn matches_booked(booked: &FillRecord, report: &VenueReport) -> bool {
    booked.venue_order_id == report.venue_order_id
        && booked.qty == Cash::from(report.qty)
        && booked.price == report.price
        && booked.fee == report.fee
        && booked.fee_asset == report.fee_asset
        && booked
            .gross_quote
            .is_none_or(|amount| report.gross_quote == Some(amount))
        && booked
            .trade_occurrence_ns
            .is_none_or(|time| time == report.time.ticks_ns)
}

fn list_cumulative(tracked: &Tracker, kind: ListKind) -> Result<Qty> {
    let mut total = Qty::ZERO;
    for child in &tracked.children {
        if child.cumulative > child.order.qty
            || child.terminal_status.is_some_and(|(status, qty)| {
                qty != child.cumulative
                    || match status {
                        Kind::Filled => qty != child.order.qty,
                        Kind::Canceled | Kind::Expired => qty == child.order.qty,
                        _ => true,
                    }
            })
        {
            return Err(conflict("Spot list terminal and leg quantities disagree"));
        }
        total = total.checked_add(child.cumulative)?;
    }
    if total > tracked.order.qty {
        return Err(conflict("Spot list executions exceed the shared reservation"));
    }
    if kind != ListKind::Oco {
        let working = &tracked.children[0];
        let pending = &tracked.children[1];
        let mut pending_total = pending.cumulative;
        if kind == ListKind::Otoco {
            pending_total = pending_total.checked_add(tracked.children[2].cumulative)?;
        }
        if working.order.qty.checked_add(pending.order.qty)? != tracked.order.qty
            || pending_total > pending.order.qty
            || (pending_total.is_positive() && working.terminal && working.cumulative != working.order.qty)
        {
            return Err(conflict(
                "invalid Spot list pending execution or working quantity",
            ));
        }
    }
    Ok(total)
}
