//! Compare one separate account watch with the counted history on both sides
//! of C's reservation. The owner must separately verify consent and custody.
//! This projection never updates account-wide synchronization or sends.
use super::*;
use crate::account_watch::{resource_current, ResourceStamp, ResourceView, Snapshot};
use myrmeon_core::core::EconomicCore;
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{AssetId, LogicalOrderId};
use std::collections::BTreeMap;

pub(in crate::service) struct Projection {
    evidence: IndependentSpotEvidence,
    stamp: ResourceStamp,
    snapshot: Snapshot,
    reflected: BTreeMap<LogicalOrderId, Cash>,
}

impl Projection {
    pub(in crate::service) fn before(
        core: &EconomicCore,
        sale: &DecisionProposal,
        evidence: &IndependentSpotEvidence,
        mut snapshot: Snapshot,
        sequence: u64,
        now: &MonoTime,
    ) -> Result<Self> {
        if sequence != core.evidence_sequence()
            || !snapshot.positions.is_empty()
            || !snapshot.retired.is_empty()
            || snapshot.margin.is_some()
        {
            return Err(denied());
        }
        core.check_counted_spot_sale_resources(sale, evidence, now)?;
        evidence.check_counted_watch(&snapshot.balances, &snapshot.locked, &snapshot.orders)?;
        snapshot.derive_spot_available()?;
        let seed = core
            .orders()
            .find(|(_, order)| order.strategy == sale.strategy_instance)
            .ok_or_else(denied)?
            .0;
        let inputs = resource_current(None, core).map_err(|_| denied())?;
        let purchase = inputs.current.get(seed).ok_or_else(denied)?;
        let projection = Self {
            evidence: evidence.clone(),
            snapshot,
            // Only C's settled purchase was proven. Never net A or B against
            // either of the anonymous native bids.
            reflected: BTreeMap::from([(*seed, purchase.worst)]),
            stamp: ResourceStamp {
                epoch: core.stream_epoch(),
                generation: core.auth_generation(),
                start_sequence: sequence,
                end_sequence: sequence,
                observed_ns: evidence.observed_mono().ticks_ns,
                observed_wall_ns: evidence
                    .observed_ms()
                    .checked_mul(1_000_000)
                    .ok_or_else(denied)?,
                valid_until_ns: evidence.valid_until_mono_ns(),
            },
        };
        let view = projection.project(core)?;
        let [myrmeon_core::event::Action::PlaceNative { qty, .. }] = sale.actions.as_slice() else {
            return Err(denied());
        };
        if !view.allows_new(
            &sale.strategy_instance,
            &AssetId::new("ETH")?,
            Cash::from(*qty),
            now.ticks_ns,
            core.auth_generation(),
        ) {
            return Err(denied());
        }
        Ok(projection)
    }

    fn project(&self, core: &EconomicCore) -> Result<ResourceView> {
        if core.stream_epoch() != self.stamp.epoch
            || core.auth_generation() != self.stamp.generation
        {
            return Err(denied());
        }
        let inputs = resource_current(None, core).map_err(|_| denied())?;
        let view = ResourceView::from_observation(
            self.stamp,
            &self.snapshot,
            inputs.owner_free,
            &inputs.owned_claims,
            &self.reflected,
            &inputs.current,
            &BTreeMap::new(),
        )?;
        if view.conflict.is_some() || !view.shortages.is_empty() {
            return Err(denied());
        }
        Ok(view)
    }

    pub(in crate::service) fn after(
        &self,
        core: &EconomicCore,
        order: &ApprovedOrderRef,
        now: &MonoTime,
    ) -> Result<ResourceView> {
        core.verify_independent_spot_sale(order, &self.evidence, now)?;
        let view = self.project(core)?;
        if !view.order_allows(
            &order.logical_order_id,
            now.ticks_ns,
            core.auth_generation(),
        ) || view.ceiling_for_new(&order.strategy_instance, &AssetId::new("ETH")?)
            != Some(Cash::ZERO)
        {
            return Err(denied());
        }
        Ok(view)
    }
}
