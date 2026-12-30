//! Polygon protocol routes. Read the Gamma version before resolving any native identifier.
use super::{invalid, MarketVersion, OutcomeAsset};
use myrmeon_core::error::Result;
use myrmeon_core::json::Json;

pub const CHAIN: u64 = 137;
pub use myrmeon_core::prediction_receipt::COLLATERAL;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Route {
    pub exchange: &'static str,
    pub signing_version: &'static str,
    pub ledger: &'static str,
    pub position_operations: &'static str,
    pub allowance_asset: &'static str,
}

impl OutcomeAsset {
    /// A missing CTF risk classification can still identify a public asset but cannot
    /// choose between the two signing contracts. Version 2 uses the same exchange for both.
    pub fn route(&self) -> Result<Route> {
        let (exchange, signing_version, operations, allowance) = match self.version {
            MarketVersion::Ctf => match self.negative_risk {
                Some(false) => (
                    "0xE111180000d2663C0091e4f400237545B87B996B",
                    "2",
                    "0xAdA100Db00Ca00073811820692005400218FcE1f",
                    "CONDITIONAL",
                ),
                Some(true) => (
                    "0xe2222d279d744050d28e00520010520000310F59",
                    "2",
                    "0xadA2005600Dec949baf300f4C6120000bDB6eAab",
                    "CONDITIONAL",
                ),
                None => return Err(invalid("CTF market missing negRisk signing classification")),
            },
            MarketVersion::PositionManager => (
                "0xe3333700cA9d93003F00f0F71f8515005F6c00Aa",
                "3",
                "0x12121212006e4CD160D18e3f00711DA5c3372600",
                "CONDITIONAL-V2",
            ),
        };
        Ok(Route {
            exchange,
            signing_version,
            ledger: self.version.position_ledger(),
            position_operations: operations,
            allowance_asset: allowance,
        })
    }
}

impl Route {
    pub fn to_json(self) -> Json {
        Json::object()
            .set("chain_id", Json::int(CHAIN as i64))
            .set("exchange", Json::str(self.exchange))
            .set("eip712_domain_version", Json::str(self.signing_version))
            .set("position_ledger", Json::str(self.ledger))
            .set("position_operations", Json::str(self.position_operations))
            .set("position_allowance_type", Json::str(self.allowance_asset))
            .set("collateral", Json::str(COLLATERAL))
    }
}
