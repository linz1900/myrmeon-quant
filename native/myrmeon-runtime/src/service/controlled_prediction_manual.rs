//! Eligibility for the private Manual book on the local prediction simulator.
//! No bearer delegation is issued here. The transport independently acquires the
//! controlled credential lease and checks the wallet before the first opening.

use super::{Mode, Product, ServiceConfig};
use std::net::{IpAddr, SocketAddr};

fn local(address: &str) -> bool {
    address.parse::<SocketAddr>().is_ok_and(|a| a.ip().is_loopback() && a.port() != 0)
}

impl ServiceConfig {
    pub(super) fn controlled_prediction_manual(&self) -> bool {
        #[cfg(feature = "capital-controlled-fixtures")]
        if self.capital_fixture.is_some() {
            return false;
        }
        let Some(venue) = &self.polymarket else { return false };
        let Some(recovery) = &self.recovery else { return false };
        self.mode == Mode::LiveControlled
            && self.product == Product::PredictionClaim
            && self.venue_name == "polymarket"
            && self.binance.is_none()
            && self.live_config_digest.is_none()
            && self.live_opening_digest.is_none()
            && self.execution_authorizations.is_empty()
            && self.strategy_management.is_none()
            && !self.allow_auto_recovery
            && self.execution_risk.as_ref().is_some_and(|r| {
                r.str_field("manual_operator") == Ok("private-operator")
                    && r.bool_field("account_watch") == Ok(true)
            })
            && venue.str_field("adapter") == Ok("POLYMARKET_NATIVE_LOOPBACK")
            && venue.get("fixture_credentials").is_none()
            && venue.get("polygon_rpc_url").is_none()
            && venue.str_field("credential_ref") == Ok(self.account.as_str())
            && self.live_credential_ref().is_some()
            && local(&self.bind)
            && local(&self.journal_addr)
            && local(&self.venue_addr)
            && venue.str_field("polygon_rpc_addr").is_ok_and(local)
            && recovery.get("pg").is_some_and(|pg| {
                pg.str_field("host")
                    .is_ok_and(|host| host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()))
            })
            && !self.token.is_empty()
            && !self.control_token.is_empty()
            && !self.journal_token.is_empty()
            && self.control_token != self.token
            && self.control_token != self.journal_token
    }
}
