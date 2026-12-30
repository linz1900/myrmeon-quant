//! Reconstruct the first Paper maintenance STOP at its original economic cut.
use super::*;
use crate::market::{ChannelKind, MarketPayload, NormalizedMarketEvent, QualityStatus};

const STOP: &str = "PAPER_PERP_MAINTENANCE_BREACH";

fn conflict() -> EconError {
    EconError::Conflict {
        what: "inconsistent Paper maintenance breach",
    }
}

struct Observation<'a> {
    mark: &'a NormalizedMarketEvent,
    price: Price,
    report: Option<Digest>,
    checked: i64,
    params: PerpMarginParams,
}

impl Observation<'_> {
    fn detail(
        &self,
        strategy: &StrategyId,
        qty: Cash,
        margin: Cash,
        equity: Cash,
        requirement: Cash,
    ) -> Json {
        Json::object()
            .set(
                "basis",
                Json::str("POSTED_POSITION_MARGIN_PLUS_UNREALIZED_AT_AUTHORIZED_MARK"),
            )
            .set("strategy", Json::str(strategy.as_str()))
            .set("mark", self.mark.to_json())
            .set("mark_price", Json::str(self.price.to_canonical()))
            .set("checked_at_ns", Json::int(self.checked))
            .set(
                "trigger",
                Json::str(if self.report.is_some() {
                    "INSTALLED_VENUE_FILL"
                } else {
                    "AUTHORIZED_PERP_MARK"
                }),
            )
            .set(
                "report_digest",
                self.report
                    .map_or(Json::Null, |digest| Json::str(digest.hex())),
            )
            .set("position_qty", Json::str(qty.to_canonical()))
            .set("position_equity", Json::str(equity.to_canonical()))
            .set("posted_margin", Json::str(margin.to_canonical()))
            .set(
                "maintenance_requirement",
                Json::str(requirement.to_canonical()),
            )
            .set("margin_params", self.params.to_json())
    }
}

impl EconomicCore {
    fn paper_mark_price(&self, mark: &NormalizedMarketEvent) -> Option<Price> {
        let domain = &self.config.descriptor;
        let MarketPayload::PerpMark { price } = mark.payload else {
            return None;
        };
        (domain.mode == Mode::Paper
            && domain.product == Product::Perpetual
            && mark.binding.product == domain.product
            && mark.binding.venue == domain.venue
            && mark.binding.instrument == domain.instrument
            && mark.kind == ChannelKind::PerpMark
            && mark.binding.channel == mark.kind
            && mark.continuity.status == QualityStatus::Complete
            && mark.logical_time.timeline_id == self.timeline
            && price.is_positive())
        .then_some(price)
    }

    pub(super) fn first_paper_breach(
        &self,
        mark: &NormalizedMarketEvent,
        report: Option<Digest>,
        checked: i64,
        params: PerpMarginParams,
    ) -> Result<Option<Json>> {
        let Some(price) = self.paper_mark_price(mark) else {
            return Ok(None);
        };
        for (strategy, position) in self
            .perp
            .open_positions()
            .filter(|(_, pos)| pos.instrument == mark.binding.instrument)
        {
            let equity = position.equity(price)?;
            let requirement = position.maintenance_requirement(price, params)?;
            if equity < requirement {
                let observation = Observation {
                    mark,
                    price,
                    report,
                    checked,
                    params,
                };
                return Ok(Some(observation.detail(
                    strategy,
                    position.qty,
                    position.margin,
                    equity,
                    requirement,
                )));
            }
        }
        Ok(None)
    }

    fn recorded_trigger(
        &self,
        detail: &Json,
    ) -> Result<(NormalizedMarketEvent, Option<Digest>, i64)> {
        let mark = NormalizedMarketEvent::from_json(detail.get("mark").ok_or_else(conflict)?)?;
        mark.validate()?;
        let checked = detail.int_field("checked_at_ns")?;
        if mark.logical_time.ticks_ns > checked {
            return Err(conflict());
        }
        let report = match detail.get("report_digest") {
            Some(Json::Null) => None,
            _ => {
                let digest = Digest::parse_hex(detail.str_field("report_digest")?)?;
                if !self.orders.values().any(|order| {
                    order.instrument == mark.binding.instrument
                        && order
                            .fills
                            .iter()
                            .any(|fill| fill.source_report_digest == digest)
                }) {
                    return Err(conflict());
                }
                Some(digest)
            }
        };
        Ok((mark, report, checked))
    }

    pub(super) fn replay_paper_breach(
        &self,
        event: &DomainEvent,
        detail: &Json,
    ) -> Result<PerpMarginParams> {
        if self.paper_maintenance_breach.is_some()
            || event.order_ref.is_some()
            || event.attempt_ref.is_some()
            || event.fill_ref.is_some()
            || event.strategy_instance.is_some()
            || event.logical_time.timeline_id != self.timeline
        {
            return Err(conflict());
        }
        let params =
            PerpMarginParams::from_json(detail.get("margin_params").ok_or_else(conflict)?)?;
        if self.paper_margin_policy_recorded && params != self.perp_params {
            return Err(EconError::Conflict {
                what: "Paper breach disagrees with opening margin policy",
            });
        }
        let (mark, report, _) = self.recorded_trigger(detail)?;
        let computed = self
            .first_paper_breach(&mark, report, event.logical_time.ticks_ns, params)?
            .ok_or_else(conflict)?;
        let reason = if self.stopped {
            self.stop_reason().ok_or_else(conflict)?
        } else {
            STOP
        };
        let expected = Json::object()
            .set("reason", Json::str(reason))
            .set("auth_generation", Json::int(event.auth_generation as i64))
            .set("paper_perp_maintenance_breach", computed);
        if event.payload != expected {
            return Err(conflict());
        }
        Ok(params)
    }

    pub(super) fn check_paper_maintenance_state(&self) -> Result<()> {
        if self.paper_margin_policy_recorded
            && (self.seq == 0 || self.config.descriptor.mode != Mode::Paper || !self.is_perp())
        {
            return Err(conflict());
        }
        let Some(detail) = &self.paper_maintenance_breach else {
            return Ok(());
        };
        if !self.stopped
            || !self
                .stop_effective_event
                .is_some_and(|seq| seq > 0 && seq <= self.seq)
        {
            return Err(conflict());
        }
        // Outstanding fills may already have changed or closed this position. Only
        // Journal replay has the original entry basis to independently price equity.
        let (mark, report, checked) = self.recorded_trigger(detail)?;
        let price = self.paper_mark_price(&mark).ok_or_else(conflict)?;
        let strategy = StrategyId::new(detail.str_field("strategy")?)?;
        let qty = Cash::parse(detail.str_field("position_qty")?)?;
        let margin = Cash::parse(detail.str_field("posted_margin")?)?;
        let equity = Cash::parse(detail.str_field("position_equity")?)?;
        let requirement = self.perp_params.maintenance_margin(price, qty.abs()?)?;
        let observation = Observation {
            mark: &mark,
            price,
            report,
            checked,
            params: self.perp_params,
        };
        if qty.is_zero()
            || margin.is_negative()
            || equity >= requirement
            || !self.perp.strategies().any(|(owner, positions)| {
                owner == &strategy
                    && positions
                        .values()
                        .any(|p| p.instrument == mark.binding.instrument)
            })
            || observation.detail(&strategy, qty, margin, equity, requirement) != *detail
        {
            return Err(conflict());
        }
        Ok(())
    }
}
