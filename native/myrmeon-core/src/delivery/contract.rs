use crate::fee_rules::FeePolicy;
use crate::ids::{AccountId, AssetId, Side};
use crate::ledger::DomainLedger;
use crate::local_series::MarketTerms;
pub(super) use crate::local_series::Model;
use crate::trading_calendar::TradingCalendar;
use crate::{
    Cash, Digest, EconError, InstrumentId, Json, Mode, Price, Qty, Result, StrategyId, VenueId,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(super) const TIER_BASIS: &str = "local-listing-turnover/1";

pub(super) struct Terms {
    pub market: MarketTerms,
    pub calendar: Arc<TradingCalendar>,
    pub days: u32,
    pub fees: FeePolicy,
    pub tiered: bool,
}

pub(super) struct Contract {
    pub pin: Digest,
    pub venue: VenueId,
    pub wallet: AccountId,
    pub quote: AssetId,
    calendars: Vec<Arc<TradingCalendar>>,
    pub(super) mode: Mode,
    pub listings: BTreeMap<InstrumentId, Terms>,
    pub max_age: i64,
}

pub(super) struct Execution<'a> {
    pub terms: &'a Terms,
    pub listing: InstrumentId,
    pub strategy: StrategyId,
    pub id: Digest,
    pub time: i64,
    pub price: Price,
    pub qty: Qty,
    pub side: Side,
}

fn invalid(s: &'static str) -> EconError {
    EconError::InvalidInput(s.into())
}
fn rows<'a>(doc: &'a Json, key: &str) -> Result<&'a Vec<Json>> {
    doc.config_array(key)?
        .filter(|v| (1..=128).contains(&v.len()))
        .ok_or(invalid("delivery rows"))
}

impl Terms {
    fn read(j: &Json, quote: &AssetId, calendar: Arc<TradingCalendar>) -> Result<Self> {
        j.config_fields(
            "delivery terms",
            &[
                "listing",
                "revision",
                "from_ns",
                "until_ns",
                "available_ns",
                "base",
                "tick",
                "step",
                "model",
                "days",
                "fee",
                "tier_basis",
                "calendar",
            ],
        )?;
        let days = j.int_field("days")?;
        let market = MarketTerms::read(j, quote)?;
        if !matches!(
            (market.model, days),
            (Model::Security, 1) | (Model::Currency, 0..=2)
        ) {
            return Err(EconError::Unsupported("delivery model or delay"));
        }
        let fee = j.get("fee").ok_or(invalid("missing delivery fee"))?;
        let fees = FeePolicy::from_json(fee)?;
        // Only this explicitly selected, closed history starts at zero. An
        // unqualified schedule could require pre-session or rolling volume.
        let tiered = rows(fee, "tiers")?.len() > 1;
        match (tiered, j.get("tier_basis")) {
            (false, None) => {}
            (true, Some(basis)) if basis.as_str() == Some(TIER_BASIS) => {}
            _ => return Err(EconError::Unsupported("delivery tier history required")),
        }
        if fees.notional_asset() != quote || fee.str_field("asset")? != quote.as_str() {
            return Err(invalid("invalid delivery fee currency"));
        }
        Ok(Self {
            market,
            calendar,
            days: days as u32,
            fees,
            tiered,
        })
    }
}

impl Contract {
    // Every clock is in the common evidence window. A closed or halted
    // listing has coverage and does not close its siblings.
    pub fn check_clock(&self, ns: i64) -> Result<()> {
        for calendar in &self.calendars {
            calendar.at(ns)?;
        }
        Ok(())
    }

    pub fn read(j: &Json, pin: Digest) -> Result<(Self, DomainLedger)> {
        j.config_fields(
            "delivery account",
            &[
                "schema",
                "mode",
                "venue",
                "wallet",
                "quote",
                "calendar",
                "listings",
                "funds",
                "allocations",
                "max_age_ns",
            ],
        )?;
        if Digest::of_json(j) != pin {
            return Err(invalid("delivery contract mismatch"));
        }
        let mode = Mode::parse(j.str_field("mode")?)?;
        let max_age = j.int_field("max_age_ns")?;
        if !matches!(mode, Mode::Paper | Mode::Backtest) || max_age < 0 {
            return Err(EconError::Unsupported("local delivery mode or depth age"));
        }
        let venue = VenueId::new(j.str_field("venue")?)?;
        let wallet = AccountId::new(j.str_field("wallet")?)?;
        let quote = AssetId::new(j.str_field("quote")?)?;
        let common = match (j.str_field("schema")?, j.get("calendar")) {
            ("local-delivery/1", Some(doc)) => Some(doc),
            ("local-delivery/2", None) => None,
            _ => return Err(invalid("delivery calendar scope")),
        };
        let mut calendars: BTreeMap<(&str, &str), Arc<TradingCalendar>> = BTreeMap::new();
        let mut assets = BTreeSet::from([quote.clone()]);
        let mut currencies = assets.clone();
        let mut listings = BTreeMap::new();
        for row in rows(j, "listings")? {
            let listing = InstrumentId::new(row.str_field("listing")?)?;
            let doc = match (common, row.get("calendar")) {
                (Some(doc), None) | (None, Some(doc)) => doc,
                _ => return Err(invalid("missing or ambiguous listing calendar")),
            };
            let key = (doc.str_field("id")?, doc.str_field("revision")?);
            let digest = Digest::of_json(doc);
            let calendar = if let Some(known) = calendars.get(&key) {
                if known.digest() != digest {
                    return Err(invalid("conflicting calendar revision"));
                }
                Arc::clone(known)
            } else {
                let parsed = Arc::new(TradingCalendar::read(doc, digest)?);
                calendars.insert(key, Arc::clone(&parsed));
                parsed
            };
            let terms = Terms::read(row, &quote, calendar)?;
            if terms.market.model == Model::Currency {
                currencies.insert(terms.market.base.clone());
            }
            if !assets.insert(terms.market.base.clone())
                || listings.insert(listing, terms).is_some()
            {
                return Err(invalid("ambiguous asset or listing"));
            }
        }
        // Closed allocation: one independently specified total per currency.
        // Security inventory originates only in delivered buys in this profile.
        let mut ledger = DomainLedger::new();
        let mut funding = BTreeMap::new();
        for row in rows(j, "funds")? {
            row.config_fields("opening cash", &["asset", "amount"])?;
            let asset = AssetId::new(row.str_field("asset")?)?;
            let amount = Cash::parse(row.str_field("amount")?)?;
            if !currencies.contains(&asset)
                || !amount.is_positive()
                || funding.insert(asset.clone(), amount).is_some()
            {
                return Err(invalid("invalid opening cash"));
            }
            ledger.install_unallocated(&asset, amount)?;
        }
        let mut assigned = BTreeSet::new();
        for row in rows(j, "allocations")? {
            row.config_fields("cash allocation", &["strategy", "asset", "amount"])?;
            let asset = AssetId::new(row.str_field("asset")?)?;
            let owner = StrategyId::new(row.str_field("strategy")?)?;
            let amount = Cash::parse(row.str_field("amount")?)?;
            if !amount.is_positive() || !assigned.insert((owner.clone(), asset.clone())) {
                return Err(invalid("invalid delivery allocation"));
            }
            ledger.allocate(&owner, &asset, amount)?;
        }
        if funding.keys().any(|a| !ledger.unallocated(a).is_zero()) {
            return Err(invalid("unassigned opening capital"));
        }
        ledger.check_conservation(&funding)?;
        ledger.check_invariants()?;
        Ok((
            Self {
                pin,
                venue,
                wallet,
                quote,
                calendars: calendars.into_values().collect(),
                mode,
                listings,
                max_age,
            },
            ledger,
        ))
    }
}

impl<'a> Execution<'a> {
    pub fn read(j: &Json, c: &'a Contract) -> Result<Self> {
        j.config_fields(
            "local trade",
            &[
                "venue",
                "wallet",
                "listing",
                "trade",
                "strategy",
                "side",
                "qty",
                "price",
                "traded_ns",
                "depth_ns",
                "visible_ns",
            ],
        )?;
        if j.str_field("venue")? != c.venue.as_str() || j.str_field("wallet")? != c.wallet.as_str()
        {
            return Err(invalid("trade outside funded account"));
        }
        let listing = InstrumentId::new(j.str_field("listing")?)?;
        let native = InstrumentId::new(j.str_field("trade")?)?;
        // A different owner, side, time, revision or quantity cannot rename a trade.
        let id = Digest::of_json(&Json::array(vec![
            Json::str("delivery/1"),
            Json::str(c.mode.as_str()),
            Json::str(c.venue.as_str()),
            Json::str(c.wallet.as_str()),
            Json::str(listing.as_str()),
            Json::str(native.as_str()),
        ]));
        let terms = c
            .listings
            .get(&listing)
            .ok_or(invalid("unknown delivery listing"))?;
        let time = j.int_field("traded_ns")?;
        let depth = j.int_field("depth_ns")?;
        let visible = j.int_field("visible_ns")?;
        terms.calendar.at(time)?.require_depth(depth)?;
        let qty = Qty::parse(j.str_field("qty")?)?;
        let price = Price::parse(j.str_field("price")?)?;
        terms.market.check_time(depth, visible, time, c.max_age)?;
        terms.market.check_level(price, qty)?;
        if qty.to_canonical() != j.str_field("qty")?
            || price.to_canonical() != j.str_field("price")?
        {
            return Err(invalid("trade outside visible terms or grid"));
        }
        Ok(Self {
            terms,
            listing,
            id,
            time,
            price,
            qty,
            side: Side::parse(j.str_field("side")?)?,
            strategy: StrategyId::new(j.str_field("strategy")?)?,
        })
    }
}
