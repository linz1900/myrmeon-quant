//! Placement scope is a property of the ledger, never of a venue error.
//! Neither a failed lookup nor an unknown status changes authority.
use super::*;
use crate::native_order::NativeOrder;
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub enum OrderScope {
    Clear,
    Retained {
        clients: BTreeSet<String>,
        owners: BTreeSet<StrategyId>,
    },
    SharedEvidenceRequired,
}

impl OrderScope {
    pub fn independent_of(&self, strategy: &StrategyId) -> bool {
        matches!(self, Self::Retained { owners, .. } if !owners.contains(strategy))
    }

    pub fn allows_fresh_request(&self, id: &str) -> bool {
        match self {
            Self::Clear => true,
            Self::Retained { clients, .. } => !clients.contains(id),
            Self::SharedEvidenceRequired => false,
        }
    }
}

// Use the original economic identity even if an adapter has no current row.
// Aggregate proof comes from Core and the account observation. The adapter
// supplies facts only. No error code, venue name or message enters the rule.
fn classify<'a>(
    bounded: bool,
    obligations: impl IntoIterator<Item = (&'a str, &'a StrategyId, bool)>,
) -> OrderScope {
    if !bounded {
        return OrderScope::SharedEvidenceRequired;
    }
    let mut clients = BTreeSet::new();
    let mut owners = BTreeSet::new();
    for (client, owner, reserved) in obligations {
        if !reserved || client.is_empty() || !clients.insert(client.to_owned()) {
            return OrderScope::SharedEvidenceRequired;
        }
        owners.insert(owner.clone());
    }
    if clients.is_empty() {
        OrderScope::Clear
    } else {
        OrderScope::Retained { clients, owners }
    }
}

/// Immutable terms needed to recheck FIFO and crossing at first write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacementPredecessor {
    instrument: InstrumentId,
    owner: StrategyId,
    product: Product,
    side: Side,
    limit: Option<Price>,
    claims: bool,
}

fn placement_limit(product: Product, price: Price, native: Option<&NativeOrder>) -> Option<Price> {
    (price.is_positive() && native.is_none_or(|n| {
        n.has_limit_price(product) && n.exchange_order_count() == 1
    })).then_some(price)
}

impl PlacementPredecessor {
    pub fn dependency(
        &self,
        owner: &StrategyId,
        instrument: &InstrumentId,
        side: Side,
        price: Price,
        native: Option<&NativeOrder>,
    ) -> Option<&'static str> {
        if &self.instrument != instrument || self.side == side {
            return None;
        }
        let limits = placement_limit(self.product, price, native).zip(self.limit);
        if limits.is_none_or(|(new, old)| match side {
            Side::Buy => new >= old,
            Side::Sell => new <= old,
        }) {
            return Some(if self.product == Product::Spot {
                "INDEPENDENT_SPOT_CROSSING_ORDER"
            } else {
                "POTENTIAL_SELF_MATCH"
            });
        }
        // Even a noncrossing sale can consume basis changed by an earlier
        // missing purchase, but only within the same owner's claim book.
        (self.claims && side == Side::Sell && &self.owner == owner)
            .then_some("CLAIM_FIFO_PREDECESSOR_UNRESOLVED")
    }
}

impl OrderEntry {
    pub(super) fn ambiguous_open_cancel(&self) -> bool {
        self.is_open() && self.cancel_transport == Some(crate::event::TransportKind::CancelPossiblySent)
    }
}

impl EconomicCore {
    // A replayed negative observation can only remove eligibility. The
    // Service also retains it while a later resolution is awaiting durability.
    pub(super) fn history_dependency(
        &self,
        disposition: Option<&InstrumentId>,
    ) -> Option<&'static str> {
        let row = self.risk_record("polymarket-history")?;
        let Some(rows) = row.get("value").and_then(risk_records::local_claim_positions)
        else { return Some("RECOVERY_SHARED_CONFLICT"); };
        let instrument = disposition?;
        rows.iter().any(|row| row.as_str() == Some(instrument.as_str()))
            .then_some("CLAIM_FIFO_PREDECESSOR_UNRESOLVED")
    }

    // Authorization and financial capacity are checked separately. A lookup
    // miss may leave an ACK in the replayed OMS, so the Service also supplies
    // the actual missing-client set. A market valuation is never a price cap.
    pub fn placement_dependency(
        &self,
        owner: &StrategyId,
        instrument: &InstrumentId,
        side: Side,
        price: Price,
        native: Option<&NativeOrder>,
        missing: &BTreeSet<String>,
    ) -> Option<&'static str> {
        let domain = &self.config.descriptor;
        if !domain.mode.uses_native_venue() {
            return None;
        }
        if self.live_claims() {
            if let Some(reason) = self.history_dependency((side == Side::Sell).then_some(instrument)) {
                return Some(reason);
            }
        }
        let retained = self.orders.has_unknown() || missing.iter().any(|id| {
            self.order_by_client_id(id).is_some_and(OrderEntry::is_open)
        });
        // Unpositioned controlled simulation still supports its original event
        // order. It cannot establish FIFO for a retained native recovery cut.
        if side == Side::Sell && self.live_claims()
            && (domain.mode == Mode::Live || retained || self.mixed_claim_book(owner, instrument))
            && self.legacy_claim_book(owner, instrument)
        {
            return Some("CLAIM_FIFO_POSITION_REQUIRED");
        }
        // A lost DELETE reply leaves an ACKED or partially filled row
        // open without setting the account's unknown-placement flag.
        if !retained && self.orders.changes.ambiguous_open_cancels == 0 {
            return None;
        }
        self.placement_predecessors(missing)
            .find_map(|old| old.dependency(owner, instrument, side, price, native))
    }

    /// Only open, unconfirmed obligations. Keep this projection free of any
    /// grants, balances, or references into the single writer's mutable OMS.
    pub fn placement_predecessors<'a>(
        &'a self,
        missing: &'a BTreeSet<String>,
    ) -> impl Iterator<Item = PlacementPredecessor> + 'a {
        let domain = &self.config.descriptor;
        self.active_orders().filter(move |o| {
            domain.mode.uses_native_venue() && o.is_open()
                && (o.state == OrderState::Unknown || missing.contains(o.client_order_id.as_str())
                    || o.ambiguous_open_cancel())
        }).map(move |o| PlacementPredecessor {
            instrument: o.instrument.clone(),
            owner: o.strategy.clone(),
            product: domain.product,
            side: o.side,
            limit: placement_limit(domain.product, o.price, o.native_order.as_ref()),
            claims: self.live_claims(),
        })
    }

    // A zero-fee reduction holds position quantity. The account projection
    // also checks the sum of competing reductions before a new write.
    fn position_only_hold(&self, order: &OrderEntry) -> bool {
        order.product == Product::Perpetual
            && order.reduce_only
            && order.price.is_positive()
            && self.perp_books().get(&order.instrument) == Some(&order.strategy)
            && order.outstanding_qty().is_ok_and(|qty| {
                qty.is_positive()
                    && self.perp().order_requirement(
                        &order.strategy,
                        &order.instrument,
                        self.perp_params(),
                        order.side,
                        order.price,
                        qty,
                        order.reduce_only,
                        order.close_only,
                        self.config.fee_bps,
                    ) == Ok(Cash::ZERO)
            })
    }

    /// An ordinary authority is still required. This decision never authorizes
    /// a dispatch, starts a worker, or spends an unconfirmed incoming credit.
    pub fn order_scope(&self, observed_missing: &BTreeSet<String>) -> OrderScope {
        self.checked_order_scope(observed_missing)
            .unwrap_or(OrderScope::SharedEvidenceRequired)
    }

    /// The current complete wallet and margin proofs cannot bound unsettled
    /// postings or unowned venue liabilities. A lookup miss alone is absent
    /// from this list. Never derive an asset reservation from account totals.
    pub fn shared_order_evidence(&self) -> std::result::Result<(), &'static str> {
        if self.held_historical_input().is_some() {
            return Err("HISTORICAL_FINANCIAL_INPUT_PENDING");
        }
        if self.pending_installations() != 0 {
            return Err("PENDING_ORDER_INSTALL");
        }
        if self.has_pending_prediction_redemptions() {
            return Err("PREDICTION_REDEMPTION_PENDING");
        }
        if self.external_order_obligations().len() != 0 {
            return Err("EXTERNAL_ORDER_RECONCILIATION_REQUIRED");
        }
        if self.paper_fees.unresolved() || !self.pending_fills.is_empty() {
            return Err("FILL_RECONCILIATION_REQUIRED");
        }
        if self.orders.discrepancy_orders().next().is_some() {
            return Err("ORDER_DISCREPANCY_UNRESOLVED");
        }
        if self.account_observations.unresolved() {
            return Err("ACCOUNT_OBSERVATION_UNRESOLVED");
        }
        if self.capital_shared_uncertainty() || self.has_unresolved_settlement() {
            return Err("SETTLEMENT_EVIDENCE_REQUIRED");
        }
        Ok(())
    }

    /// Preserve the first blocking dependency without exposing order identities.
    /// Empty and bounded cuts still require an independent current account proof.
    pub fn checked_order_scope(
        &self,
        observed_missing: &BTreeSet<String>,
    ) -> std::result::Result<OrderScope, &'static str> {
        self.shared_order_evidence()?;
        if !self.orders.has_unknown() && observed_missing.is_empty() {
            return Ok(OrderScope::Clear);
        }
        if self.account_observations.unattributed_cost_count() != 0 {
            return Err("UNATTRIBUTED_COST");
        }
        if observed_missing.iter().any(|id| self.order_by_client_id(id).is_none()) {
            return Err("RETAINED_ORDER_BINDING_MISSING");
        }
        self.ledger.check_invariants().map_err(|_| "ACCOUNT_LEDGER_INCONSISTENT")?;
        self.check_reservation_consistency().map_err(|_| "ORDER_RESERVATION_INCONSISTENT")?;
        self.check_capital_state().map_err(|_| "CAPITAL_BINDING_INCONSISTENT")?;
        let result = classify(
            true,
            self.recovery_obligations()
                .filter(|o| {
                    o.is_open()
                        && (o.state == OrderState::Unknown
                            || observed_missing.contains(o.client_order_id.as_str()))
                })
                .map(|o| {
                    (
                        o.client_order_id.as_str(),
                        &o.strategy,
                        (o.reserved_cash.is_positive()
                            || o.reserved_qty.is_positive()
                            || self.position_only_hold(o))
                            && self
                                .order_by_client_id(o.client_order_id.as_str())
                                .is_some_and(|r| r.id == o.id),
                    )
                }),
        );
        match result {
            OrderScope::Clear if self.orders.has_unknown() => Err("UNKNOWN_ORDER_HOLD_MISSING"),
            OrderScope::SharedEvidenceRequired => Err("RETAINED_ORDER_HOLD_UNVERIFIED"),
            bounded => Ok(bounded),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_isolation_is_independent_of_error_vocabulary_and_owner() {
        let a = StrategyId::new("alpha").unwrap();
        let b = StrategyId::new("beta").unwrap();
        // The integration contract accepts a failed observation of any type.
        // The reason does not select, narrow or widen the financial scope.
        fn observe<T>(failure: std::result::Result<(), T>, owner: &StrategyId) -> OrderScope {
            classify(true, failure.err().map(|_| ("original", owner, true)))
        }
        struct PreviouslyUnseenResponse;
        let scope = observe(Err(PreviouslyUnseenResponse), &a);
        assert_eq!(scope, observe(Err(917u32), &a));
        assert!(!scope.allows_fresh_request("original"));
        assert!(scope.allows_fresh_request("distinct"));
        assert!(scope.independent_of(&b));
        assert!(!scope.independent_of(&a));
        assert!(!classify(false, [("original", &a, true)]).allows_fresh_request("distinct"));
        assert!(!classify(true, [("original", &a, false)]).independent_of(&b));
        assert!(!classify(true, [("same", &a, true), ("same", &b, true)]).independent_of(&b));
    }
}
