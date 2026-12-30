//! Controlled redemption follows the same single-writer inventory and Journal as orders.
//! Chain reads and transaction submission run outside the Service event loop.
use super::*;
use crate::polymarket::{
    market_outcomes, redemption_tx::{Approval, BroadcastError, Delivery, GasPolicy, Recovery, Sender},
    transport::Transport, MarketVersion, OutcomeAsset,
};
use alloy_primitives::{Address, B256};
use std::sync::mpsc::{Receiver, TryRecvError};

struct Plan {
    transport: Arc<Transport>,
    sender: Option<Sender>,
    observed_transaction: Option<B256>,
    outcomes: Vec<OutcomeAsset>,
    asset: OutcomeAsset,
    amount_1e6: u128,
    gas: GasPolicy,
    wallet: Address,
    ownership: Json,
}

impl Plan {
    fn approval(&self) -> Approval<'_> {
        Approval {
            intent: self.id(), wallet: self.wallet, outcomes: &self.outcomes, asset: &self.asset,
            amount_1e6: self.amount_1e6, gas: self.gas,
        }
    }

    fn id(&self) -> Digest { Digest::of_json(&self.ownership) }
}

enum Observation {
    Resolution(Json),
    Delivery(Delivery),
    ProvenUnsent(u64,u64),
    Receipt(Json),
    Waiting,
}

pub(super) struct ManagedRedemption {
    plan: Arc<Plan>,
    owners: Vec<StrategyId>,
    work: Option<Receiver<Result<Observation>>>,
    ready_to_send: Option<(u64, u64)>,
    local_receipt: Option<Json>,
    next_poll: Instant,
    awaiting_durability: Option<u64>,
    finished: bool,
}

fn invalid_redemption(message: &str) -> EconError {
    EconError::InvalidInput(format!("Polymarket redemption: {message}"))
}

impl ManagedRedemption {
    pub(super) fn prepare(
        config: &ServiceConfig, section: &Json, transport: Arc<Transport>,
    ) -> Result<Option<Self>> {
        let (value, external) = match (section.get("controlled_redemption"), section.get("redemption_reconcile")) {
            (Some(value), None) => (value, false),
            (None, Some(value)) => (value, true),
            (None, None) => return Ok(None),
            _ => return Err(invalid_redemption("choose either controlled submission or observed transaction reconciliation")),
        };
        if !external && config.mode != Mode::LiveControlled {
            return Err(invalid_redemption("redemption is currently enabled only for a controlled lane"));
        }
        let instrument = InstrumentId::new(value.str_field("instrument")?)?;
        let asset = transport.redemption_outcome(&instrument)?.clone();
        let outcomes = market_outcomes(value.get("market").ok_or_else(|| invalid_redemption("missing market"))?)?;
        if !external && asset.version != MarketVersion::PositionManager || outcomes.len() != 2
            || !outcomes.contains(&asset)
        {
            return Err(invalid_redemption("controlled redemption requires a registered PositionManager outcome"));
        }
        let encoded: &[Json] = match value.get("legs") {
            Some(rows) if external => rows.as_array().ok_or_else(|| invalid_redemption("invalid redemption legs"))?,
            Some(_) => return Err(invalid_redemption("controlled exact-quantity redemption requires one outcome")),
            None => std::slice::from_ref(value),
        };
        let mut instruments = BTreeSet::new();
        let mut owners = BTreeSet::new();
        let mut total = Cash::ZERO;
        let mut legs = Vec::new();
        for leg in encoded {
            let leg_instrument = InstrumentId::new(leg.str_field("instrument")?)?;
            if !instruments.insert(leg_instrument.clone()) || !outcomes.contains(transport.redemption_outcome(&leg_instrument)?) {
                return Err(invalid_redemption("invalid or repeated redemption outcome"));
            }
            let mut shares = BTreeMap::new();
            for entry in leg.get("owners").and_then(Json::as_array)
                .ok_or_else(|| invalid_redemption("missing authorized owners"))? {
                let owner = StrategyId::new(entry.str_field("strategy")?)?;
                let count = Cash::parse(entry.str_field("shares")?)?;
                if !count.is_positive() || count.raw() % 100 != 0 || shares.insert(owner.clone(), count).is_some() {
                    return Err(invalid_redemption("invalid amount or duplicate authorized owner"));
                }
                total = total.checked_add(count)?;
                owners.insert(owner);
            }
            legs.push(Json::object().set("instrument", Json::str(leg_instrument.as_str()))
                .set("owners", Json::array(shares.iter().map(|(owner, count)| Json::object()
                    .set("strategy", Json::str(owner.as_str()))
                    .set("shares", Json::str(count.to_canonical()))).collect())));
        }
        if !total.is_positive() {
            return Err(invalid_redemption("empty authorized redemption"));
        }
        let gas = if external {
            GasPolicy {gas_limit: 0, max_fee_per_gas_wei: 0, priority_fee_per_gas_wei: 0, max_total_fee_wei: 0}
        } else {
            GasPolicy {
            gas_limit: u64::try_from(value.int_field("gas_limit")?).map_err(|_| invalid_redemption("gas limit"))?,
            max_fee_per_gas_wei: decimal_u128(value, "max_fee_per_gas_wei")?,
            priority_fee_per_gas_wei: decimal_u128(value, "priority_fee_per_gas_wei")?,
            max_total_fee_wei: decimal_u128(value, "max_total_fee_wei")?,
            }
        };
        let wallet = transport.redemption_wallet();
        let ownership = Json::object().set("wallet", Json::str(format!("{wallet:#x}")))
            .set("asset_id", Json::str(&asset.asset_id)).set("config", Json::str(Digest::of_json(value).hex()))
            .set("legs", Json::array(legs));
        let (sender, observed_transaction) = if external {
            let transaction = value.str_field("tx")?.parse().map_err(|_| invalid_redemption("invalid observed transaction hash"))?;
            (None, Some(transaction))
        } else {
            let identity_root = PathBuf::from(value.str_field("identity_root")?);
            if !identity_root.is_absolute() {
                return Err(invalid_redemption("absolute wallet identity root required"));
            }
            (Some(transport.controlled_redemption_sender(value, &identity_root)?), None)
        };
        Ok(Some(Self {
            plan: Arc::new(Plan {transport, sender, observed_transaction, outcomes, asset, amount_1e6: (total.raw() / 100) as u128,
                gas, wallet, ownership}),
            owners: owners.into_iter().collect(),
            work: None, ready_to_send: None, local_receipt: None, next_poll: Instant::now(),
            awaiting_durability: None, finished: false,
        }))
    }

    pub(super) fn drain_pending(&self) -> bool {
        self.work.is_some() || self.ready_to_send.is_some()
            || self.local_receipt.is_some() && !self.finished
    }

    pub(super) fn tick(&mut self, runtime: &mut Runtime) {
        // An authenticated chain receipt can settle an already replayed inventory
        // hold even when general account reconciliation still bars new sends.
        let restored_hold = runtime.restore.durable_digest.is_some()
            && runtime.core().pending_prediction_redemption(self.plan.id());
        if self.finished || (!runtime.economic_restore_complete && !restored_hold)
            || Instant::now() < self.next_poll
        {
            return;
        }
        self.next_poll = Instant::now() + Duration::from_secs(1);
        if let Err(error) = self.advance(runtime) {
            if runtime.shutdown.active() { runtime.shutdown.delivery.reject(); }
            write_fault(runtime, runtime.faults.observe("GATEWAY", "POLYMARKET_REDEMPTION",
                "BLOCKED", faults::reason(&error)));
        }
    }

    fn advance(&mut self, runtime: &mut Runtime) -> Result<()> {
        if let Some(end) = self.awaiting_durability {
            self.finished = runtime.journal.durable_prefix() >= end;
            return Ok(());
        }
        if runtime.core().completed_prediction_redemption(self.plan.id()) {
            self.finished = true;
            return Ok(());
        }
        if let Some(inbox) = &self.work {
            let observation = match inbox.try_recv() {
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => Err(invalid_redemption("observer exited")),
                Ok(observation) => observation,
            };
            self.work = None;
            match observation? {
                Observation::Resolution(observed) => {
                    if observed.str_field("status")? == "PAYOUT_DETERMINED" && !runtime.stopped && !runtime.protection.uncertain(runtime)
                        && order_isolation::disposition_dependency(runtime, &self.plan.asset.instrument).is_none() {
                        let mono = runtime.authority.now();
                        let logical = runtime.visible_time(&mono, None);
                        let generation = runtime.core().auth_generation();
                        let reserve = runtime.core_mut().reserve_prediction_redemption(&self.plan.ownership, &logical, &mono)?;
                        debug_assert_eq!(reserve, self.plan.id());
                        self.ready_to_send = Some((runtime.core().seq(), generation));
                        // This process alone can prove the hold has never reached the sender.
                        runtime.protection.unbroadcast = Some(reserve);
                        flush_core_events(runtime);
                    }
                }
                Observation::Receipt(observed) => {
                    if Self::finalized(&observed)? {
                        self.local_receipt = Some(observed);
                    } else if observed.str_field("status")? == "TRANSACTION_REVERTED" {
                        // No burn, payment to a strategy or release of a reservation.
                        // An observed transaction alone cannot identify the responsible book.
                        let reason = if Self::wallet_paid_revert(&observed, self.plan.wallet)? {
                            self.local_receipt = Some(observed);
                            "REVERTED_REDEMPTION_FEE_UNATTRIBUTED"
                        } else {
                            self.finished = true;
                            "REDEMPTION_REVERTED"
                        };
                        write_fault(runtime, runtime.faults.observe("GATEWAY", "POLYMARKET_REDEMPTION",
                            "BLOCKED", reason));
                        if self.finished { return Ok(()); }
                    }
                }
                Observation::ProvenUnsent(end, generation) => {
                    // Never refresh the original authority. A stale generation
                    // cannot acquire the replacement contract's send right.
                    self.ready_to_send = Some((end, generation));
                    runtime.protection.unbroadcast = Some(self.plan.id());
                    return Ok(());
                }
                Observation::Delivery(delivery) => {
                    let state = match delivery {
                        Delivery::Acknowledged(_) => "POLYGON_HASH_ACKNOWLEDGED",
                        Delivery::Ambiguous(_) => "POLYGON_SEND_UNCERTAIN",
                        Delivery::PreviouslyPrepared(_) => "POLYGON_HASH_ALREADY_PREPARED",
                    };
                    write_fault(runtime, runtime.faults.observe("GATEWAY", "POLYMARKET_REDEMPTION", "OBSERVED", state));
                }
                Observation::Waiting => {}
            }
        }
        if let Some(receipt) = &self.local_receipt {
            let mono = runtime.authority.now();
            let logical = runtime.visible_time(&mono, None);
            if Self::wallet_paid_revert(receipt, self.plan.wallet)? {
                runtime.core_mut().observe_reverted_redemption_fee(receipt, &logical, &mono)?;
            } else {
                let fact = self.fact(receipt)?;
                runtime.core_mut().apply_finalized_prediction_redemption(&fact, &logical, &mono)?;
            }
            self.awaiting_durability = Some(runtime.core().seq());
            flush_core_events(runtime);
            return Ok(());
        }
        if runtime.shutdown.active() { return Ok(()); }
        let plan = self.plan.clone();
        if let Some(observed) = plan.observed_transaction {
            self.launch(move || plan.transport.redemption_receipt(&plan.outcomes, &plan.asset, observed).map(Observation::Receipt))?;
        } else if let Some((end, generation)) = self.ready_to_send {
            if runtime.protection.uncertain(runtime) || runtime.journal.durable_prefix() < end
                || order_isolation::disposition_dependency(runtime, &plan.asset.instrument).is_some() {
                return Ok(());
            }
            let deadline = runtime.authority.now().ticks_ns.saturating_add(10_000_000_000);
            let mut first = runtime.gateway.redemption_write_fence(&self.owners, generation, deadline)
                .map_err(|_| invalid_redemption("sending authority is closed"))?;
            self.launch(move || match plan.sender.as_ref().expect("controlled sender")
                .broadcast(&plan.approval(), &mut first) {
                Ok(result) => Ok(Observation::Delivery(result)),
                Err(BroadcastError::ProvenUnsent) => Ok(Observation::ProvenUnsent(end,generation)),
                Err(BroadcastError::Unverified(error)) => Err(error),
            })?;
            self.ready_to_send = None;
            runtime.protection.unbroadcast = None;
        } else if runtime.core().pending_prediction_redemption(plan.id()) {
            self.launch(move || match plan.sender.as_ref().expect("controlled sender").recover(&plan.approval())? {
                Recovery::Receipt {identity, ..} => plan.transport.redemption_receipt(&plan.outcomes, &plan.asset, identity.hash)
                    .map(Observation::Receipt),
                Recovery::NoPreparedIdentity | Recovery::Unobserved(_) => Ok(Observation::Waiting),
            })?;
        } else if !runtime.stopped && !runtime.gateway.is_stopped() && !runtime.protection.uncertain(runtime)
            && self.owners.iter().all(|owner| runtime.gateway.strategy_authorized(owner.as_str()))
        {
            self.launch(move || plan.transport.redemption_resolution(&plan.outcomes).map(Observation::Resolution))?;
        }
        Ok(())
    }

    fn launch(&mut self, f: impl FnOnce() -> Result<Observation> + Send + 'static) -> Result<()> {
        let (out, input) = mpsc::sync_channel(1);
        std::thread::Builder::new().name("polymarket-redemption".into())
            .spawn(move || { let _ = out.send(f()); })
            .map_err(|_| invalid_redemption("cannot launch chain observer"))?;
        self.work = Some(input);
        Ok(())
    }

    fn finalized(receipt: &Json) -> Result<bool> {
        Ok(receipt.str_field("status")? == "FINALIZED_REDEMPTION")
    }

    fn wallet_paid_revert(receipt: &Json, wallet: Address) -> Result<bool> {
        if receipt.str_field("status")? != "TRANSACTION_REVERTED" { return Ok(false); }
        if receipt.str_field("wallet")? != format!("{wallet:#x}") {
            return Err(invalid_redemption("wrong reverted transaction wallet"));
        }
        Ok(receipt.str_field("fee_payer")? == format!("{wallet:#x}") && decimal_u128(receipt, "fee_wei")? > 0)
    }

    fn fact(&self, receipt: &Json) -> Result<Json> {
        Self::project_fact(
            receipt, self.plan.wallet, &self.plan.ownership, self.plan.amount_1e6,
            self.plan.observed_transaction.is_none().then(|| self.plan.id()),
        )
    }

    // Both observed and managed receipts use the same exact unit conversions.
    fn project_fact(
        receipt: &Json, wallet: Address, ownership: &Json, amount_1e6: u128,
        reservation: Option<Digest>,
    ) -> Result<Json> {
        myrmeon_core::prediction_receipt::project_fact(
            receipt, &format!("{wallet:#x}"), ownership, amount_1e6, reservation,
        )
    }
}

#[cfg(test)]
#[path = "ctf_resolution_tests.rs"]
mod ctf_resolution_tests;

fn decimal_u128(value: &Json, key: &str) -> Result<u128> {
    value.str_field(key)?.parse().map_err(|_| invalid_redemption("invalid integer amount"))
}
