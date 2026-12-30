//! Point-in-time valuation of disjoint, already posted Replay/Paper books.
//! The caller resolves custody aliases, selects one run and supplies the
//! complete book set. This projection grants no spending or trading authority.

use crate::fixed::{scale_ratio, SCALE};
use crate::ids::{AccountId, AssetId};
use crate::{Cash, EconError, Price, Result, StrategyId, VenueId};
use std::collections::BTreeMap;

/// Use the canonical custodian and wallet of the underlying pool. Never add
/// a wallet balance alongside the strategy allocations of that same balance.
pub type AccountKey = (VenueId, AccountId);
pub type BookKey = (VenueId, AccountId, StrategyId);

#[derive(Clone, Debug)]
pub struct Book {
    pub venue: VenueId,
    pub account: AccountId,
    pub strategy: StrategyId,
    /// Snapshot cut, independent of the time of the last balance change.
    pub as_of_ns: i64,
    /// One net economic amount per asset, including pending legs and posted
    /// fees exactly once. Holds and internal earmarks are not extra assets.
    pub exposures: Vec<(AssetId, Cash)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quote {
    pub base: AssetId,
    pub quote: AssetId,
    /// Units of quote per unit of base. Never pre-round the reciprocal.
    pub rate: Price,
    pub source: String,
    pub observed_ns: i64,
    pub available_ns: i64,
    pub max_age_ns: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Direct,
    Inverse,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub direction: Direction,
    pub quote: Quote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Omission {
    Missing,
    NotVisible,
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub book: BookKey,
    pub asset: AssetId,
    pub economic: Cash,
    /// A missing conversion is never represented by a zero value.
    pub value: std::result::Result<Cash, Omission>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Includes all native assets, even those without a usable conversion.
    pub native: BTreeMap<AssetId, Cash>,
    /// Sum of covered lines only. This can omit liabilities.
    pub covered: Cash,
    /// Number of omitted book/asset rows, before any portfolio netting.
    pub omitted: usize,
}

impl Totals {
    pub fn total(&self) -> Option<Cash> {
        (self.omitted == 0).then_some(self.covered)
    }

    fn include(&mut self, line: &Line) -> Result<()> {
        self.native
            .entry(line.asset.clone())
            .or_default()
            .add_assign(line.economic)?;
        match line.value {
            Ok(amount) => self.covered.add_assign(amount)?,
            Err(_) => self.omitted += 1,
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub currency: AssetId,
    pub cutoff_ns: i64,
    /// Visible marks keyed by the exposure asset, including stale evidence.
    /// Future rates and sources are never copied into this report.
    pub marks: BTreeMap<AssetId, Mark>,
    pub lines: Vec<Line>,
    pub by_book: BTreeMap<BookKey, Totals>,
    pub by_account: BTreeMap<AccountKey, Totals>,
    pub by_strategy: BTreeMap<StrategyId, Totals>,
    pub by_venue: BTreeMap<VenueId, Totals>,
    pub portfolio: Totals,
}

fn select<'a>(
    currency: &AssetId,
    quotes: &'a [Quote],
) -> Result<BTreeMap<&'a AssetId, (Direction, &'a Quote)>> {
    let mut selected = BTreeMap::new();
    for q in quotes {
        if q.base == q.quote
            || !q.rate.is_positive()
            || q.source.is_empty()
            || q.source.len() > 256
            || q.source.trim() != q.source
            || q.source.chars().any(char::is_control)
            || q.observed_ns > q.available_ns
            || q.max_age_ns < 0
        {
            return Err(EconError::InvalidInput("invalid valuation quote".into()));
        }
        let (asset, direction) = if &q.quote == currency {
            (&q.base, Direction::Direct)
        } else if &q.base == currency {
            (&q.quote, Direction::Inverse)
        } else {
            return Err(EconError::InvalidInput(
                "quote outside reporting currency".into(),
            ));
        };
        if selected.insert(asset, (direction, q)).is_some() {
            return Err(EconError::Conflict {
                what: "ambiguous valuation quote",
            });
        }
    }
    Ok(selected)
}

/// Floor the *signed* result to one reporting atom. Splitting off the
/// integer quotient keeps the intermediate remainder product within i128
/// even at i128::MIN. Both terms have the same sign, so overflow is final.
fn convert(amount: Cash, direction: Direction, rate: Price) -> Result<Cash> {
    let raw = i128::from(rate.raw());
    let (num, den) = match direction {
        Direction::Direct => (raw, SCALE),
        Direction::Inverse => (SCALE, raw),
    };
    let whole = (amount.raw() / den)
        .checked_mul(num)
        .ok_or(EconError::Overflow("valuation"))?;
    let fraction = scale_ratio(Cash::from_raw(amount.raw() % den), num, den, false)?;
    Cash::from_raw(whole).checked_add(fraction)
}

/// Price each book asset once, then sum those same rounded values at every
/// level. Input quotes are a resolved single-hop set, not a stream of ticks.
/// The age limit is inclusive and measured from observation, never arrival.
pub fn value(
    currency: &AssetId,
    cutoff_ns: i64,
    books: &[Book],
    quotes: &[Quote],
) -> Result<Report> {
    if books.is_empty() {
        return Err(EconError::InvalidInput("empty valuation scope".into()));
    }
    let selected = select(currency, quotes)?;
    let mut snapshots = BTreeMap::new();
    for book in books {
        if book.as_of_ns != cutoff_ns || book.exposures.is_empty() {
            return Err(EconError::InvalidInput(
                "missing or mismatched valuation snapshot".into(),
            ));
        }
        let key = (
            book.venue.clone(),
            book.account.clone(),
            book.strategy.clone(),
        );
        let assets: BTreeMap<_, _> = book.exposures.iter().map(|(id, n)| (id, *n)).collect();
        if assets.len() != book.exposures.len() || snapshots.insert(key, assets).is_some() {
            return Err(EconError::Conflict {
                what: "duplicate valuation book or asset",
            });
        }
    }
    let mut report = Report {
        currency: currency.clone(),
        cutoff_ns,
        marks: BTreeMap::new(),
        lines: Vec::new(),
        by_book: BTreeMap::new(),
        by_account: BTreeMap::new(),
        by_strategy: BTreeMap::new(),
        by_venue: BTreeMap::new(),
        portfolio: Totals::default(),
    };
    for (key, assets) in snapshots {
        let (venue, account, strategy) = &key;
        let mut book = Totals::default();
        let wallet = report
            .by_account
            .entry((venue.clone(), account.clone()))
            .or_default();
        let owner = report.by_strategy.entry(strategy.clone()).or_default();
        let market = report.by_venue.entry(venue.clone()).or_default();
        for (asset, economic) in assets {
            let value = if asset == currency || economic.is_zero() {
                Ok(economic)
            } else if let Some(&(direction, quote)) = selected.get(asset) {
                if quote.available_ns > cutoff_ns {
                    Err(Omission::NotVisible)
                } else {
                    report.marks.entry(asset.clone()).or_insert_with(|| Mark {
                        direction,
                        quote: quote.clone(),
                    });
                    if cutoff_ns.abs_diff(quote.observed_ns) > quote.max_age_ns as u64 {
                        Err(Omission::Stale)
                    } else {
                        Ok(convert(economic, direction, quote.rate)?)
                    }
                }
            } else {
                Err(Omission::Missing)
            };
            let line = Line {
                book: key.clone(),
                asset: asset.clone(),
                economic,
                value,
            };
            book.include(&line)?;
            wallet.include(&line)?;
            owner.include(&line)?;
            market.include(&line)?;
            report.portfolio.include(&line)?;
            report.lines.push(line);
        }
        report.by_book.insert(key, book);
    }
    Ok(report)
}
