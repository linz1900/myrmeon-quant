//! Durable economic state: canonical snapshot/restore records and replay outcomes.
//!
//! The Recovery path reloads an `EconomicCore` from a canonical JSON snapshot and then
//! folds the durable journal prefix through `EconomicCore::replay_event`. Both operations
//! are exact fixed-point and deterministic: no floats, no locale, sorted keys, and every
//! encoded record is validated on decode. The snapshot embeds the immutable domain
//! configuration and the logical timeline so a restore needs no side channel.

use crate::core::EconomicCoreConfig;
use crate::error::{EconError, Result};
use crate::event::DomainDescriptor;
use crate::fixed::{Bps, Cash};
use crate::ids::{
    AccountId, AssetId, Digest, DomainId, InstrumentId, LogicalRunId, Mode, Product, RiskDomainId,
    VenueId,
};
use crate::json::Json;
use crate::risk::{CapitalAuthorization, RiskLimits};

pub const CORE_STATE_SCHEMA: &str = "myrmeon-core-state/2";

/// Replay result for one durable domain event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayDisposition {
    /// The event advanced live state exactly as it did when first emitted.
    Applied,
    /// The identical event was already applied (idempotent re-delivery).
    Duplicate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayOutcome {
    pub event_id: Digest,
    pub sequence: u64,
    pub stream_epoch: u64,
    pub disposition: ReplayDisposition,
}

impl ReplayOutcome {
    pub fn is_applied(&self) -> bool {
        self.disposition == ReplayDisposition::Applied
    }
}

/// Aggregate result of folding a durable event prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReplaySummary {
    pub applied: u64,
    pub duplicates: u64,
}

impl ReplaySummary {
    pub fn record(&mut self, outcome: ReplayOutcome) {
        match outcome.disposition {
            ReplayDisposition::Applied => self.applied += 1,
            ReplayDisposition::Duplicate => self.duplicates += 1,
        }
    }

    pub fn total(&self) -> u64 {
        self.applied + self.duplicates
    }
}

fn cash_to_json(value: Cash) -> Json {
    Json::str(value.to_canonical())
}

fn cash_from_json(value: &Json, key: &str) -> Result<Cash> {
    Cash::parse(value.str_field(key)?)
}

fn descriptor_to_json(descriptor: &DomainDescriptor) -> Json {
    descriptor.to_json()
}

fn descriptor_from_json(value: &Json) -> Result<DomainDescriptor> {
    if value.str_field("schema")? != "myrmeon-domain-descriptor/1" {
        return Err(EconError::Unsupported("domain descriptor schema"));
    }
    let settlement_assets = value
        .get("settlement_assets")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("missing settlement_assets".into()))?
        .iter()
        .map(|asset| {
            AssetId::new(
                asset
                    .as_str()
                    .ok_or_else(|| EconError::InvalidJson("asset not a string".into()))?,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(DomainDescriptor {
        spot_fees: crate::event::SpotFeePolicy::read(value.get("spot_fees"))?,
        domain_id: DomainId::new(value.str_field("domain_id")?)?,
        risk_domain: RiskDomainId::new(value.str_field("risk_domain")?)?,
        mode: Mode::parse(value.str_field("mode")?)?,
        product: Product::parse(value.str_field("product")?)?,
        venue: VenueId::new(value.str_field("venue")?)?,
        instrument: InstrumentId::new(value.str_field("instrument")?)?,
        account: AccountId::new(value.str_field("account")?)?,
        settlement_assets,
        contract_revision: value.str_field("contract_revision")?.to_string(),
        stream_epoch: value.int_field("stream_epoch")? as u64,
    })
}

pub fn limits_to_json(limits: &RiskLimits) -> Json {
    let mut value=Json::object();
    if !limits.max_account_position_notional.is_zero() {
        value=value.set("max_account_position_notional", cash_to_json(limits.max_account_position_notional));
    }
    value
        .set("max_order_notional", cash_to_json(limits.max_order_notional))
        .set("min_order_notional", cash_to_json(limits.min_order_notional))
        .set(
            "max_in_flight_notional",
            cash_to_json(limits.max_in_flight_notional),
        )
        .set(
            "max_open_orders",
            // An unrepresentable programmatic limit must never encode as a wrapped count.
            i64::try_from(limits.max_open_orders).map_or(Json::Null, Json::int),
        )
        .set(
            "max_position_notional",
            cash_to_json(limits.max_position_notional),
        )
        .set("price_band_bps", limits.price_band_bps.map_or(Json::Null, |b| Json::int(b.raw())))
}

fn limits_from_json(value: &Json) -> Result<RiskLimits> {
    let price_band_bps = match value.get("price_band_bps") {
        Some(Json::Null) => None,
        _ => Some(Bps::new(value.int_field("price_band_bps")?)?),
    };
    Ok(RiskLimits {
        max_order_notional: cash_from_json(value, "max_order_notional")?,
        min_order_notional: cash_from_json(value, "min_order_notional")?,
        max_in_flight_notional: cash_from_json(value, "max_in_flight_notional")?,
        max_open_orders: value.uint_field("max_open_orders")?,
        max_position_notional: cash_from_json(value, "max_position_notional")?,
        max_account_position_notional: value.get("max_account_position_notional")
            .map(|_| cash_from_json(value, "max_account_position_notional")).transpose()?.unwrap_or_default(),
        price_band_bps,
    })
}

#[test]
fn account_count_limits_parser_is_exact_and_rejects_invalid_counts() {
    let limits = limits_to_json(&RiskLimits::default());
    for raw in [Json::int(-1), Json::Null, Json::Bool(false), Json::str("2")] {
        assert!(limits_from_json(&limits.clone().set("max_open_orders", raw)).is_err());
    }
    for count in [0, 2, 9_007_199_254_740_993, i64::MAX] {
        let source = limits.clone().set("max_open_orders", Json::int(count));
        let parsed = limits_from_json(&source);
        if let Ok(expected) = usize::try_from(count) {
            let parsed = parsed.unwrap();
            assert_eq!(parsed.max_open_orders, expected);
            assert_eq!(limits_to_json(&parsed), source);
        } else {
            assert!(parsed.is_err());
        }
    }
    if i64::try_from(usize::MAX).is_err() {
        let invalid = RiskLimits { max_open_orders: usize::MAX, ..RiskLimits::default() };
        assert_eq!(limits_to_json(&invalid).get("max_open_orders"), Some(&Json::Null));
    }
}

pub fn capital_to_json(capital: &CapitalAuthorization) -> Json {
    let mut row = Json::object();
    if let Some(max) = capital.max_cumulative_notional {
        row = row.set("max_cumulative_notional", cash_to_json(max));
    }
    row.set("policy", Json::str("FIXED_CAPITAL"))
        .set("cap", cash_to_json(capital.cap))
}

pub fn capital_from_json(value: &Json) -> Result<CapitalAuthorization> {
    if value.str_field("policy")? != "FIXED_CAPITAL"
        || value.get("reinvest_realized_approved").is_some()
    {
        return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: account-level reinvestment is not supported"));
    }
    Ok(CapitalAuthorization {
        max_cumulative_notional: value
            .get("max_cumulative_notional")
            .map(|_| cash_from_json(value, "max_cumulative_notional"))
            .transpose()?,
        cap: cash_from_json(value, "cap")?,
    })
}

impl EconomicCoreConfig {
    /// Canonical encoding embedded in the durable snapshot.
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(CORE_STATE_SCHEMA))
            .set("descriptor", descriptor_to_json(&self.descriptor))
            .set("base", Json::str(self.base.as_str()))
            .set("quote", Json::str(self.quote.as_str()))
            .set("fee_bps", Json::int(self.fee_bps.raw()))
            .set("limits", limits_to_json(&self.limits))
            .set("capital", capital_to_json(&self.capital))
            .set(
                "client_namespace",
                Json::str(self.client_namespace.clone()),
            )
            .set("logical_run", Json::str(self.logical_run.as_str()))
            .set(
                "next_client_ordinal",
                Json::int(self.next_client_ordinal as i64),
            )
            .set("order_deadline_ns", Json::int(self.order_deadline_ns))
            .set(
                "risk_contract_version",
                Json::str(self.risk_contract_version.clone()),
            )
    }

    pub fn from_json(value: &Json) -> Result<EconomicCoreConfig> {
        if value.str_field("schema")? != CORE_STATE_SCHEMA {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: incompatible core config schema"));
        }
        let fee_raw = value.int_field("fee_bps")?;
        if !(0..=10_000).contains(&fee_raw) {
            return Err(EconError::InvalidJson("fee bps out of range".into()));
        }
        let config = EconomicCoreConfig {
            descriptor: descriptor_from_json(
                value
                    .get("descriptor")
                    .ok_or_else(|| EconError::InvalidJson("missing descriptor".into()))?,
            )?,
            base: AssetId::new(value.str_field("base")?)?,
            quote: AssetId::new(value.str_field("quote")?)?,
            fee_bps: Bps(fee_raw),
            limits: limits_from_json(
                value
                    .get("limits")
                    .ok_or_else(|| EconError::InvalidJson("missing limits".into()))?,
            )?,
            capital: capital_from_json(
                value
                    .get("capital")
                    .ok_or_else(|| EconError::InvalidJson("missing capital".into()))?,
            )?,
            client_namespace: value.str_field("client_namespace")?.to_string(),
            logical_run: LogicalRunId::new(value.str_field("logical_run")?)?,
            next_client_ordinal: value.uint_field("next_client_ordinal")?,
            order_deadline_ns: value.int_field("order_deadline_ns")?,
            risk_contract_version: value.str_field("risk_contract_version")?.to_string(),
        };
        if config.descriptor.contract_revision != crate::CONTRACT_REVISION {
            return Err(EconError::Unsupported("contract revision"));
        }
        Ok(config)
    }
}

#[test]
fn account_cap_rejects_retired_profit_flag_even_when_false() {
    let raw = Json::object().set("policy", Json::str("FIXED_CAPITAL")).set("cap", Json::str("10"));
    assert_eq!(capital_to_json(&capital_from_json(&raw).unwrap()), raw);
    for value in [false, true] {
        let old = raw.clone().set("reinvest_realized_approved", Json::Bool(value));
        assert!(capital_from_json(&old).unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
    }
}
