//! Encode only the order terms funded and approved by Core.
use super::{invalid, NativeOrder};
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{Product, Side, VenueId};
use myrmeon_core::json::Json;
use myrmeon_core::native_order::NativeOrder as CoreOrder;
use myrmeon_core::perp::PositionSide;

pub(super) const ALGO_PATH: &str = "/fapi/v1/algoOrder";

#[derive(Clone)]
pub(super) struct OrderTerms {
    pub approved: CoreOrder,
    pub algo: bool,
    pub priced: bool,
    pub position_side: PositionSide,
    pub limit_type: bool,
    pub fields: Vec<(&'static str, String)>,
}

impl OrderTerms {
    pub fn new(
        product: Product,
        side: Side,
        reduce_only: bool,
        value: Option<CoreOrder>,
    ) -> Result<Self> {
        let venue = match product {
            Product::Spot => "binance-spot",
            Product::Perpetual => "binance-usdm",
            _ => return Err(invalid("unsupported Binance product")),
        };
        let approved = value.unwrap_or_else(|| CoreOrder {
            order_type: "LIMIT".into(),
            time_in_force: Some("IOC".into()),
            ..CoreOrder::default()
        });
        // Explicit pUSD proposals are unrelated to the Spot quote budget,
        // which is added by Core after validation and checked on the adapter wire.
        approved.validate(&VenueId::new(venue)?, product, side, false, reduce_only)?;
        let position_side = approved
            .position_side
            .as_deref()
            .map(PositionSide::parse)
            .transpose()?
            .unwrap_or_default();
        let spot = product == Product::Spot;
        let algo = !spot && !matches!(approved.order_type.as_str(), "LIMIT" | "MARKET");
        let priced = approved.has_limit_price(product);
        let limit_type = approved.is_limit_type(product);
        let mut fields = vec![("type", approved.order_type.clone())];
        fields.extend(
            [
                ("timeInForce", approved.time_in_force.clone()),
                (
                    if spot { "stopPrice" } else { "triggerPrice" },
                    approved.trigger_price.map(Price::to_canonical),
                ),
                (
                    "trailingDelta",
                    approved.trailing_delta.map(|delta| delta.to_string()),
                ),
                ("icebergQty", approved.iceberg_qty.map(Qty::to_canonical)),
                (
                    "activatePrice",
                    approved.activation_price.map(Price::to_canonical),
                ),
                (
                    "callbackRate",
                    approved.callback_rate.map(|rate| rate.to_canonical()),
                ),
                ("workingType", approved.working_type.clone()),
                ("priceMatch", approved.price_match.clone()),
                ("pegPriceType", approved.peg_price_type.clone()),
                ("pegOffsetType", approved.peg_offset_type.clone()),
                (
                    "pegOffsetValue",
                    approved.peg_offset_value.map(|offset| offset.to_string()),
                ),
                (
                    "priceProtect",
                    approved.price_protect.map(|protect| protect.to_string()),
                ),
                (
                    "selfTradePreventionMode",
                    approved.self_trade_prevention_mode.clone(),
                ),
                (
                    "goodTillDate",
                    approved.good_till_date.map(|date| date.to_string()),
                ),
                (
                    "quoteOrderQty",
                    approved.quote_order_qty.map(Cash::to_canonical),
                ),
                (
                    "quoteNotionalLimit",
                    approved.quote_notional_limit.map(Cash::to_canonical),
                ),
                ("strategyId", approved.strategy_id.map(|id| id.to_string())),
                (
                    "strategyType",
                    approved.strategy_type.map(|kind| kind.to_string()),
                ),
            ]
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key, value))),
        );
        Ok(Self {
            approved,
            algo,
            priced,
            position_side,
            limit_type,
            fields,
        })
    }

    pub fn close_position(&self) -> bool {
        self.approved.close_position == Some(true)
    }

    pub fn validate_close_binding(
        &self,
        product: Product,
        reduce_only: bool,
        close_only: bool,
    ) -> Result<()> {
        if self.close_position() != close_only
            || close_only
                && (product != Product::Perpetual
                    || !reduce_only
                    || !matches!(
                        self.approved.order_type.as_str(),
                        "STOP_MARKET" | "TAKE_PROFIT_MARKET"
                    ))
        {
            return Err(invalid(
                "Binance closePosition does not match approved conditional close",
            ));
        }
        Ok(())
    }

    pub fn validate_position_mode(&self, hedge: bool, side: Side, reduce_only: bool) -> Result<()> {
        let scoped_hedge = self.position_side != PositionSide::Both;
        if scoped_hedge != hedge {
            return Err(invalid(
                "approved order side does not match USD-M account position mode",
            ));
        }
        if scoped_hedge && self.position_side.reduces(side) != reduce_only {
            return Err(invalid(
                "approved USD-M hedge side does not match reduce-only intent",
            ));
        }
        Ok(())
    }

    pub fn matches_position_intent(&self, report: &Json, reduce_only: bool) -> bool {
        report.str_field("positionSide") == Ok(self.position_side.as_str())
            && (self.position_side != PositionSide::Both
                || report.bool_field("reduceOnly") == Ok(reduce_only))
    }

    pub fn list_kind(&self) -> Option<super::order_list::ListKind> {
        super::order_list::ListKind::get(&self.approved.order_type)
    }

    pub fn place_path(&self, product: Product) -> Result<&'static str> {
        if self.algo {
            Ok(ALGO_PATH)
        } else if self.approved.sor == Some(true) {
            Ok("/api/v3/sor/order")
        } else {
            super::order_path(product)
        }
    }

    pub fn validate_at_send(&self, product: Product, order: &NativeOrder) -> Result<()> {
        if self
            .approved
            .iceberg_quantities()
            .any(|size| size > order.qty)
        {
            return Err(invalid("iceberg quantity exceeds authorized quantity"));
        }

        if let Some(working) = self.approved.working_qty {
            let pending = self
                .approved
                .pending_qty
                .ok_or_else(|| invalid("missing pending order list quantity"))?;
            if working.checked_add(pending)? != order.qty {
                return Err(invalid(
                    "approved Binance list quantity must cover working and pending legs",
                ));
            }
        }
        if let Some(expiry) = self.approved.good_till_date {
            if expiry % 1000 != 0 || expiry >= 253_402_300_799_000 {
                return Err(invalid(
                    "USD-M GTD timestamp must be a whole second expressed in milliseconds",
                ));
            }
            if expiry <= crate::jsonutil::now_ns() / 1_000_000 + 600_000 {
                return Err(invalid(
                    "USD-M GTD expiry must be more than 600 seconds from send",
                ));
            }
        }
        if self.approved.price_protect.is_some()
            && !matches!(
                self.approved.order_type.as_str(),
                "STOP_MARKET" | "TAKE_PROFIT_MARKET"
            )
        {
            return Err(invalid(
                "USD-M price protection requires stop-market or take-profit-market",
            ));
        }
        if self
            .approved
            .callback_rate
            .is_some_and(|rate| !(10_000_000..=2_000_000_000).contains(&rate.raw()))
        {
            return Err(invalid(
                "USD-M trailing callback rate must be 0.1 to 20 percent",
            ));
        }
        if product == Product::Perpetual
            && self
                .approved
                .self_trade_prevention_mode
                .as_deref()
                .is_some_and(|mode| mode != "NONE")
            && self
                .approved
                .time_in_force
                .as_deref()
                .is_some_and(|tif| !matches!(tif, "GTC" | "IOC" | "GTD"))
        {
            return Err(EconError::Unsupported(
                "USD-M self-trade prevention is unavailable for the chosen time-in-force",
            ));
        }
        if self
            .approved
            .self_trade_prevention_mode
            .as_deref()
            .is_some_and(|mode| {
                !matches!(
                    mode,
                    "NONE" | "EXPIRE_TAKER" | "EXPIRE_MAKER" | "EXPIRE_BOTH"
                ) && !(product == Product::Spot && mode == "DECREMENT")
            })
        {
            return Err(EconError::Unsupported("Binance self-trade prevention mode"));
        }
        Ok(())
    }

    pub fn check_echoes(&self, body: &Json, spot: bool) -> Result<()> {
        let approved = &self.approved;
        if approved
            .peg_price_type
            .as_deref()
            .is_some_and(|value| body.str_field("pegPriceType") != Ok(value))
            || approved
                .peg_offset_type
                .as_deref()
                .is_some_and(|value| body.str_field("pegOffsetType") != Ok(value))
            || approved
                .peg_offset_value
                .is_some_and(|value| body.int_field("pegOffsetValue") != Ok(value))
            || approved
                .price_match
                .as_deref()
                .is_some_and(|value| body.str_field("priceMatch") != Ok(value))
        {
            return Err(invalid(
                "Binance reported dynamic price terms differ from approval",
            ));
        }
        if let Some(cap) = approved.quote_notional_limit {
            if Cash::parse(super::reports::decimal(body, "quoteNotionalLimit")?)? != cap {
                return Err(invalid(
                    "Binance reported quote limit differs from approved cap",
                ));
            }
        }
        let matches = match approved.iceberg_qty {
            Some(expected) if spot && body.get("icebergQty").is_some() => {
                Qty::parse(super::reports::decimal(body, "icebergQty")?)? == expected
            }
            _ => true,
        } && match approved.callback_rate {
            Some(expected) if body.get("callbackRate").is_some() => {
                Cash::parse(super::reports::decimal(body, "callbackRate")?)? == expected
            }
            _ => true,
        } && match approved.activation_price {
            Some(expected) if body.get("activatePrice").is_some() => {
                Price::parse(super::reports::decimal(body, "activatePrice")?)? == expected
            }
            _ => true,
        } && approved
            .trailing_delta
            .is_none_or(|value| body.int_field("trailingDelta") == Ok(value))
            && approved
                .good_till_date
                .is_none_or(|value| body.int_field("goodTillDate") == Ok(value))
            && approved
                .working_type
                .as_deref()
                .is_none_or(|value| body.str_field("workingType") == Ok(value))
            && approved
                .price_protect
                .is_none_or(|value| body.bool_field("priceProtect") == Ok(value))
            && approved
                .self_trade_prevention_mode
                .as_deref()
                .is_none_or(|value| {
                    body.get("selfTradePreventionMode").is_none()
                        || body.str_field("selfTradePreventionMode") == Ok(value)
                });
        if !matches {
            return Err(invalid(
                "Binance reported order options differ from approved terms",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(super) struct TradingRules {
    pub precision: Option<std::result::Result<super::precision::Limits, String>>,
    pub grid: crate::market_adapter::SymbolRules,
    pub order_types: Vec<String>,
    pub time_in_force: Option<Vec<String>>,
    pub stp_modes: Option<Vec<String>>,
    pub spot_iceberg: bool,
    pub spot_trailing: bool,
    pub maker_fee_supported: bool,
    pub rpi_fee_supported: bool,
    pub market_quote_limit_supported: bool,
    pub limit_quote_limit_supported: bool,
    pub spot_oco: bool,
    pub spot_oto: bool,
    pub quote_qty_market_allowed: bool,
    pub spot_sor: bool,
    pub spot_peg: bool,
}

impl TradingRules {
    pub fn validate(&self, order: &NativeOrder) -> Result<()> {
        if let Some(Err(reason)) = &self.precision {
            return Err(EconError::InvalidInput(reason.clone()));
        }
        let terms = &order.terms;
        let approved = &terms.approved;
        if let Some(kind) = terms.list_kind() {
            use super::order_list::ListKind;
            let allowed = match kind {
                ListKind::Oco => self.spot_oco,
                ListKind::Oto => self.spot_oto,
                ListKind::Otoco => self.spot_oto && self.spot_oco,
            };
            if !allowed {
                return Err(EconError::Unsupported(
                    "exchange symbol does not advertise the approved order list",
                ));
            }
            for child in super::order_list::child_orders(order)? {
                self.validate(&child)?;
            }
            return Ok(());
        }
        if !self.order_types.contains(&approved.order_type)
            || approved.time_in_force.as_ref().is_some_and(|tif| {
                self.time_in_force
                    .as_ref()
                    .is_some_and(|allowed| !allowed.contains(tif))
            })
            || approved
                .self_trade_prevention_mode
                .as_ref()
                .is_some_and(|mode| {
                    self.stp_modes
                        .as_ref()
                        .is_some_and(|allowed| !allowed.contains(mode))
                })
            || approved.iceberg_qty.is_some() && !self.spot_iceberg
            || approved.trailing_delta.is_some() && !self.spot_trailing
        {
            return Err(EconError::Unsupported(
                "exchange symbol does not advertise the approved order terms",
            ));
        }
        if approved.peg_price_type.is_some() && !self.spot_peg {
            return Err(EconError::Unsupported(
                "exchange spot symbol does not advertise pegged orders",
            ));
        }
        if approved.sor == Some(true) && !self.spot_sor {
            return Err(EconError::Unsupported(
                "exchange spot symbol does not advertise SOR",
            ));
        }
        if approved.quote_order_qty.is_some() && !self.quote_qty_market_allowed {
            return Err(EconError::Unsupported(
                "symbol does not advertise quote-sized market orders",
            ));
        }
        if approved.quote_notional_limit.is_some() {
            let allowed = if terms.limit_type {
                self.limit_quote_limit_supported
            } else {
                self.market_quote_limit_supported
            };
            if !allowed {
                return Err(EconError::Unsupported(
                    "symbol does not advertise a quote notional limit for this order family",
                ));
            }
            if let Some(minimum) = self
                .grid
                .min_notional
                .as_deref()
                .map(Cash::parse)
                .transpose()?
            {
                if terms.priced
                    && approved
                        .quote_notional_limit
                        .is_some_and(|cap| cap < minimum)
                {
                    return Err(invalid(
                        "approved quote cap is below exchange minimum notional",
                    ));
                }
            }
        }
        let tif = approved.time_in_force.as_deref();
        if (tif == Some("RPI") && !self.rpi_fee_supported)
            || ((matches!(tif, Some("GTC" | "GTD" | "GTX"))
                || approved.order_type == "LIMIT_MAKER")
                && !self.maker_fee_supported)
        {
            return Err(EconError::Unsupported(
                "venue maker or RPI commission is outside fee accounting",
            ));
        }
        if let Some(Ok(limits)) = &self.precision {
            limits.validate(order)?;
            if terms.priced {
                if let Some(minimum) = self.grid.min_notional.as_deref().map(Cash::parse).transpose()? {
                    if order.price.mul_qty_floor(order.qty)? < minimum {
                        return Err(invalid("approved order outside exchange grid"));
                    }
                }
            }
            return Ok(());
        }
        if terms.priced && self.grid.order_violation(order.price, order.qty)?.is_some() {
            return Err(invalid("approved order outside exchange grid"));
        }
        let tick = self
            .grid
            .price_tick
            .as_deref()
            .map(Price::parse)
            .transpose()?;
        if let Some(tick) = tick.filter(|tick| tick.is_positive()) {
            if approved
                .trigger_price
                .is_some_and(|trigger| trigger.raw() % tick.raw() != 0)
            {
                return Err(invalid("approved stop price outside exchange grid"));
            }
        }
        Ok(())
    }
}
