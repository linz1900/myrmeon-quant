//! One prepared client across read-only collection and Service attachment.
//! The independent tape path validates the same prefix without opening a socket.
use super::*;
use crate::polymarket::transport::{MarketCheck, MarketRegistry, PreparedPolymarket, Transport};

#[derive(Default)]
pub(super) struct Startup {
    registry: Option<MarketRegistry>,
    check: Option<Result<MarketCheck>>,
    prepared: Option<Result<PreparedPolymarket>>,
    // Preserve signed quantities and receipt requirements across attachment
    // without letting an incomplete startup read become a financial report.
    pub(super) resting: crate::polymarket::transport::RestingRecovery,
    #[cfg(feature = "interval")]
    pub(super) rolling: Option<controlled_series::rolling::Replay>,
}

impl Startup {
    fn restore(&mut self, config: &ServiceConfig, native: &Json, core: &EconomicCore) -> Result<()> {
        self.check = Some((|| {
            let mut markets = MarketRegistry::new(config, native)?;
            markets.restore_tickets(config, core)?;
            #[cfg(feature = "interval")]
            {
                self.rolling = controlled_series::rolling::replay(config, core, &mut markets)?;
            }
            let check = markets.check(core)?;
            self.registry = Some(markets);
            Ok(check)
        })());
        self.checked().map(|_| ())
    }

    fn checked(&self) -> Result<&MarketCheck> {
        self.check.as_ref().ok_or(EconError::Unsupported("unverified Polymarket registry"))?
            .as_ref().map_err(Clone::clone)
    }

    pub(super) fn validate_tape(&mut self, config: &ServiceConfig, native: &Json, core: &EconomicCore) -> Result<()> {
        self.restore(config, native, core)?;
        self.checked()?.require_complete()?;
        crate::polymarket::transport::validate_tape_order_ids(core)
    }

    fn prepare(&mut self, config: &ServiceConfig, native: &Json) -> Result<PreparedPolymarket> {
        let registry = self.registry.take().ok_or(EconError::Unsupported("missing Polymarket registry"))?;
        Transport::prepare(config, native, registry)
    }

    pub(super) fn collect(&mut self, config: &ServiceConfig, native: &Json, core: &EconomicCore) -> Result<recovery::NativeRecoveryReport> {
        self.restore(config, native, core)?;
        self.prepared = Some(self.prepare(config, native));
        // Isolate a bad binding before the first GET. Other orders may still
        // produce independent observations, but a partial map cannot go live.
        let prepared = self.prepared.as_ref().expect("prepared above").as_ref().map_err(Clone::clone)?;
        let (report, resting) = prepared.collect(core, self.checked()?)?;
        self.resting = resting;
        Ok(report)
    }

    pub(super) fn take_client(&mut self, config: &ServiceConfig, native: &Json, core: &EconomicCore) -> Result<PreparedPolymarket> {
        if self.check.is_none() {
            self.restore(config, native, core)?;
        }
        self.checked()?.require_complete()?;
        match self.prepared.take() {
            Some(client) => client,
            None => self.prepare(config, native),
        }
    }

    pub(super) fn diagnostics(&self) -> Option<Json> {
        self.check.as_ref().map(|result| match result {
            Ok(check) => check.diagnostics(),
            Err(error) => Json::object().set("status", Json::str("BLOCKED"))
                .set("issues", Json::array(vec![Json::str(error.to_string())])),
        })
    }
}

impl RestoreState {
    pub(super) fn block_prediction_monitors(&mut self, pending: &[String]) {
        self.restore_complete = false;
        self.reconciled_in_memory = false;
        self.reason = "POLYMARKET_MONITOR_REGISTRATION_INCOMPLETE".into();
        let detail = self.diagnostics.take().unwrap_or_else(Json::object);
        self.diagnostics = Some(self.with_proof(detail)
            .set("status", Json::str(self.recovery_status()))
            .set("reason", Json::str(&self.reason))
            .set("polymarket_pending_monitors", Json::array(pending.iter().map(Json::str).collect())));
    }
}
