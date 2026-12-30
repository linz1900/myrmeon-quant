//! Independent custody inputs for a read-only rehearsal. No balance is held
//! here. A route names a lane, never a new copy of its spendable assets.

use super::{ListingId, SpotTerms};
use crate::core::EconomicCoreConfig;
use crate::event::SpotFeePolicy;
use crate::ids::AccountId;
use crate::multidomain::{DomainRoute, MultiDomain};
use crate::{Digest, EconError, Json, Mode, Result, RiskDomainId, VenueId};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PoolId {
    mode: Mode,
    custodian: VenueId,
    wallet: AccountId,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NativeTrade<'a> {
    pool: &'a PoolId,
    listing: &'a ListingId,
    trade: &'a str,
}

/// The trusted pin must cover every alias and the domain that owns the
/// authenticated wallet. A domain cannot claim two pools or vice versa.
#[derive(Debug)]
pub struct CustodyMap {
    routes: BTreeMap<DomainRoute, PoolId>,
    owners: BTreeMap<PoolId, RiskDomainId>,
    pin: Digest,
}

impl CustodyMap {
    pub fn read(input: &Json, pin: Digest) -> Result<Self> {
        input.config_fields("custody", &["schema", "bindings"])?;
        if input.str_field("schema")? != "myrmeon-custody-map/1" || Digest::of_json(input) != pin {
            return Err(EconError::Conflict {
                what: "custody history differs from independent pin",
            });
        }
        let rows = input
            .get("bindings")
            .and_then(Json::as_array)
            .filter(|rows| !rows.is_empty() && rows.len() <= 65_536)
            .ok_or(EconError::Unsupported("custody bindings"))?;
        let mut owners = BTreeMap::new();
        let mut domains = BTreeMap::new();
        let mut routes = BTreeMap::new();
        for row in rows {
            row.config_fields(
                "pool binding",
                &["route", "custodian", "wallet", "risk_domain"],
            )?;
            let route = row
                .get("route")
                .ok_or(EconError::NotFound { what: "pool route" })?;
            route.config_fields("pool route", &["venue", "product", "mode", "account"])?;
            let route = DomainRoute::from_json(route)?;
            let domain = RiskDomainId::new(row.str_field("risk_domain")?)?;
            let pool = PoolId {
                mode: route.mode,
                custodian: VenueId::new(row.str_field("custodian")?)?,
                wallet: AccountId::new(row.str_field("wallet")?)?,
            };
            if owners
                .insert(pool.clone(), domain.clone())
                .is_some_and(|prior| prior != domain)
                || domains
                    .insert(domain, pool.clone())
                    .is_some_and(|prior| prior != pool)
                || routes.insert(route, pool).is_some()
            {
                return Err(EconError::Conflict {
                    what: "ambiguous custody or duplicate economic writer",
                });
            }
        }
        Ok(Self {
            routes,
            owners,
            pin,
        })
    }

    pub fn digest(&self) -> Digest {
        self.pin
    }

    fn pool(&self, cfg: &EconomicCoreConfig) -> Result<&PoolId> {
        let pool = self
            .routes
            .get(&DomainRoute::of(cfg))
            .ok_or(EconError::NotFound {
                what: "authenticated custody binding",
            })?;
        if self.owners.get(pool) != Some(&cfg.descriptor.risk_domain) {
            return Err(EconError::Conflict {
                what: "account belongs to another economic writer",
            });
        }
        Ok(pool)
    }

    /// Inspect the actual restored lanes without copying or installing balances.
    pub fn audit(&self, lanes: &MultiDomain) -> Result<()> {
        let mut seen = BTreeSet::new();
        for (_, lane) in lanes.lanes() {
            if !seen.insert(self.pool(lane.core().config())?) {
                return Err(EconError::Conflict {
                    what: "duplicate custody owner",
                });
            }
        }
        if seen.len() != self.owners.len() {
            return Err(EconError::Conflict {
                what: "missing custody owner",
            });
        }
        Ok(())
    }

    /// Bind a local *stable* listing, independent of native symbol spelling.
    /// An alias cannot establish a new owner. This does not issue authority.
    pub fn bind<'a>(&'a self, cfg: &EconomicCoreConfig, terms: &SpotTerms) -> Result<&'a PoolId> {
        let d = &cfg.descriptor;
        let pool = self.pool(cfg)?;
        if d.mode.uses_native_venue()
            || d.venue != terms.id.venue
            || d.product != terms.id.product
            || d.instrument != terms.id.listing
            || cfg.base != terms.base
            || cfg.quote != terms.quote
            || d.spot_fees != SpotFeePolicy::Quote
            || cfg.fee_bps != terms.fee_bps
            || d.settlement_assets.as_slice() != [cfg.base.clone(), cfg.quote.clone()]
        {
            return Err(EconError::Conflict {
                what: "local listing does not match economic lane",
            });
        }
        Ok(pool)
    }

    pub fn native_trade<'a>(
        &'a self,
        cfg: &EconomicCoreConfig,
        terms: &'a SpotTerms,
        trade: &'a str,
    ) -> Result<NativeTrade<'a>> {
        if trade.is_empty() || trade.len() > 128 || !trade.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(EconError::InvalidInput(
                "unusable native trade identity".into(),
            ));
        }
        Ok(NativeTrade {
            pool: self.bind(cfg, terms)?,
            listing: terms.id(),
            trade,
        })
    }
}
