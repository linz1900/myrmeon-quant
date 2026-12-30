//! Read-only valuations and order projections for native historical replay reports.
use super::report_rows::{Array, Capture, Rows};
use myrmeon_core::{core::EconomicCore, error::Result};
use myrmeon_core::event::ApprovedOrderRef;
use myrmeon_core::fixed::{scale_ratio, Cash, Price, SCALE};
use myrmeon_core::ids::{AssetId, InstrumentId, Product, StrategyId};
use myrmeon_core::json::Json;
use myrmeon_core::ledger::cash_to_qty;

fn amount(value: Option<Cash>) -> Json {
    value
        .map(|v| Json::str(v.to_canonical()))
        .unwrap_or(Json::Null)
}

pub(super) struct Equity {
    strategy: StrategyId,
    instrument: InstrumentId,
    base: AssetId,
    quote: AssetId,
    product: Product,
    start: Option<Cash>,
    end: Option<Cash>,
    peak: Option<Cash>,
    worst: Option<Cash>,
    samples: Rows,
    missing: usize,
}

impl Equity {
    pub(super) fn new(
        core: &EconomicCore,
        strategy: StrategyId,
        capture: Capture,
    ) -> Self {
        let config = core.config();
        Self {
            strategy,
            instrument: config.descriptor.instrument.clone(),
            base: config.base.clone(),
            quote: config.quote.clone(),
            product: config.descriptor.product,
            start: None,
            end: None,
            peak: None,
            worst: None,
            samples: Rows::new(capture),
            missing: 0,
        }
    }

    fn value(&self, core: &EconomicCore, mark: Option<Price>) -> Option<Cash> {
        let book = core.ledger().strategy(&self.strategy)?;
        for (asset, balance) in book.assets.assets() {
            if asset != &self.quote
                && (self.product == Product::Perpetual || asset != &self.base)
                && !balance.total().ok()?.is_zero()
            {
                return None;
            }
        }
        let cash = book.assets.total(&self.quote).ok()?;
        let position_value = if self.product == Product::Perpetual {
            match core.perp().position(&self.strategy, &self.instrument) {
                Some(position) if !position.is_flat() => position.equity(mark?).ok()?,
                _ => Cash::ZERO,
            }
        } else {
            let shares = book.assets.total(&self.base).ok()?;
            if shares.is_zero() {
                Cash::ZERO
            } else if shares.is_positive() {
                mark?.mul_qty_floor(cash_to_qty(shares).ok()?).ok()?
            } else {
                // A long inventory uses the bid. A negative asset cannot be valued at it.
                return None;
            }
        };
        cash.checked_add(position_value).ok()
    }

    pub(super) fn start(&mut self, core: &EconomicCore, mark: Option<Price>, at_ns: i64) -> Result<()> {
        let start = self.value(core, mark);
        self.start = start;
        self.peak = start;
        self.worst = start.filter(|v| v.is_positive()).map(|_| Cash::ZERO);
        self.samples.push(
            Json::object()
                .set("at_ns", Json::int(at_ns))
                .set("equity", amount(start))
                .set("stage", Json::str("OPENING")),
        )
    }

    pub(super) fn observe(&mut self, core: &EconomicCore, mark: Option<Price>, at_ns: i64) -> Result<()> {
        self.end = self.value(core, mark);
        if let Some(value) = self.end {
            self.peak = Some(self.peak.map_or(value, |peak| peak.max(value)));
            if let (Some(peak), Some(worst)) = (self.peak, self.worst) {
                let drawdown = peak
                    .checked_sub(value)
                    .ok()
                    .and_then(|loss| scale_ratio(loss, SCALE, peak.raw(), false).ok());
                self.worst = drawdown.map(|current| worst.max(current));
            }
        } else {
            self.missing += 1;
        }
        self.samples.push(
            Json::object()
                .set("at_ns", Json::int(at_ns))
                .set("equity", amount(self.end))
                .set("stage", Json::str("AFTER_EVENT")),
        )
    }

    pub(super) fn finish(self) -> Result<(Json, Array)> {
        let change = self
            .end
            .zip(self.start)
            .and_then(|(end, start)| end.checked_sub(start).ok());
        let observations = self.samples.len().saturating_sub(1);
        let complete = self.missing == 0 && observations > 0 && self.start.is_some();
        let returns = change.zip(self.start).and_then(|(change, start)| {
            start
                .is_positive()
                .then(|| scale_ratio(change, SCALE, start.raw(), false).ok())
                .flatten()
        });
        let summary = Json::object()
            .set("quote_asset", Json::str(self.quote.as_str()))
            .set(
                "valuation",
                Json::str(if self.product == Product::Perpetual {
                    "SETTLEMENT_CASH_PLUS_POSTED_MARGIN_AND_VISIBLE_MARK_PNL"
                } else {
                    "NET_QUOTE_BALANCE_PLUS_INVENTORY_AT_VISIBLE_BEST_BID"
                }),
            )
            .set(
                "basis",
                Json::str("STRATEGY_LEDGER_OVER_OBSERVED_REPLAY_EVENTS"),
            )
            .set("opening_equity", amount(self.start))
            .set("closing_equity", amount(self.end))
            .set("net_change", amount(change))
            .set("return_fraction", amount(returns))
            .set(
                "max_drawdown_fraction",
                amount(if complete { self.worst } else { None }),
            )
            .set("observations", Json::int(observations as i64))
            .set("unvalued_observations", Json::int(self.missing as i64));
        Ok((summary, self.samples.finish()?))
    }
}

pub(super) fn order(
    core: &EconomicCore,
    approved: &ApprovedOrderRef,
    report_visible_at_ns: Option<i64>,
) -> myrmeon_core::error::Result<Json> {
    let row =
        core.order(&approved.logical_order_id)
            .ok_or(myrmeon_core::error::EconError::NotFound {
                what: "approved replay order",
            })?;
    Ok(Json::object()
        .set("logical_order_id", Json::str(row.id.hex()))
        .set("client_order_id", Json::str(row.client_order_id.as_str()))
        .set(
            "venue_order_id",
            row.venue_order_id
                .as_ref()
                .map(Json::str)
                .unwrap_or(Json::Null),
        )
        .set("venue", Json::str(row.venue.as_str()))
        .set("product", Json::str(row.product.as_str()))
        .set("instrument", Json::str(row.instrument.as_str()))
        .set("side", Json::str(row.side.as_str()))
        .set("limit_price", Json::str(row.price.to_canonical()))
        .set(
            "qty",
            if row.buy_budget.is_none() {
                Json::str(row.qty.to_canonical())
            } else {
                Json::Null
            },
        )
        .set(
            "buy_budget",
            row.buy_budget
                .as_ref()
                .map(|budget| {
                    Json::object()
                        .set(
                            "max_principal",
                            Json::str(budget.max_principal.to_canonical()),
                        )
                        .set("max_total", Json::str(budget.total.to_canonical()))
                })
                .unwrap_or(Json::Null),
        )
        .set("filled_qty", Json::str(row.filled_qty.to_canonical()))
        .set("state", Json::str(row.state.as_str()))
        .set("created_at_ns", Json::int(row.created_logical_ns))
        .set(
            "venue_observed_at_ns",
            report_visible_at_ns.map(Json::int).unwrap_or(Json::Null),
        ))
}
