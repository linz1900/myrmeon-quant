//! Account-scoped external evidence and replayable postings. Only the lane's trusted
//! report/recovery adapters call these transitions, under the same single writer as fills.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct AccountObservations {
    pub(super) unclaimed: BTreeMap<Digest, Json>,
    /// Account-level responsibility, keyed by full native identity, never an alias.
    pub(super) external_orders: BTreeMap<Digest, DomainEvent>,
    pub(super) spot_inventory: Option<Box<spot_inventory::Inventory>>,
    /// First contradiction for each proven native binding. No automatic release.
    pub(super) terminal_disputes: BTreeMap<LogicalOrderId, DomainEvent>,
    // Derived from the unresolved facts. Preserve the original full identity
    // predicate within a native trade-number bucket, including legacy nulls.
    unclaimed_by_trade: BTreeMap<Option<String>, BTreeSet<Digest>>,
    // Derived report fields in client order. The digest points to the original
    // fact and allows reconciliation to recover its original traversal order.
    unclaimed_by_client: BTreeMap<(Option<String>, Digest), Option<String>>,
    conflicts: BTreeMap<Digest, Json>,
    // Receipt evidence only. Gas paid by the wallet is not a strategy attribution.
    pub(super) reverted_fees: BTreeMap<Digest, Json>,
    pub(super) decision_conflicts: BTreeMap<Digest, Json>,
    settlements: BTreeMap<String, Json>,
    transfers: BTreeMap<AssetId,(Cash,u64,i64)>,
    // Funding can arrive without a strategy field. Retain the actual cash recipient
    // separately from the unmodified venue witness, including across later allocations.
    funding_owners: BTreeMap<String, StrategyId>,
    // Rebuilt from signed settlement facts on restore and advanced once per posted fact.
    funding_totals: BTreeMap<Option<StrategyId>, Cash>,
    pub(super) usdm_origin_ms: Option<u64>,
    usdm_through_ms: Option<u64>,
    usdm_economic_sequence: u64,
    usdm_profit_proof: Option<(u64, u64)>,
    unattributed_cost_count: u64,
    external_due: BTreeMap<AssetId, Cash>,
    differences: Vec<String>,
    last_witness: Option<Json>,
}

fn rows<'a>(doc: &'a Json, name: &str) -> Result<&'a [Json]> {
    doc.get(name)
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| EconError::InvalidJson(format!("missing array {name}")))
}

impl AccountObservations {
    fn unclaimed_trade_number(fact: &Json) -> Option<String> {
        field(fact, "native_trade_id").map(str::to_owned)
    }

    fn unclaimed_client_key(key: Digest, fact: &Json) -> (Option<String>, Digest) {
        (field(fact, "client_order_id").map(str::to_owned), key)
    }

    fn insert_unclaimed(&mut self, key: Digest, fact: Json) {
        self.remove_unclaimed(key);
        let trade = Self::unclaimed_trade_number(&fact);
        self.unclaimed_by_client.insert(Self::unclaimed_client_key(key, &fact), trade.clone());
        self.unclaimed_by_trade.entry(trade).or_default().insert(key);
        self.unclaimed.insert(key, fact);
    }

    fn extend_unclaimed_for_client(&self, client: Option<&str>, keys: &mut Vec<Digest>) {
        let start = (client.map(str::to_owned), Digest::ZERO);
        keys.extend(self.unclaimed_by_client.range(start..)
            .take_while(|((indexed, _), _)| indexed.as_deref() == client)
            .map(|((_, key), _)| *key));
    }

    pub(super) fn remove_unclaimed(&mut self, key: Digest) {
        if let Some(fact) = self.unclaimed.remove(&key) {
            self.unclaimed_by_client.remove(&Self::unclaimed_client_key(key, &fact));
            let trade = Self::unclaimed_trade_number(&fact);
            if let Some(keys) = self.unclaimed_by_trade.get_mut(&trade) {
                keys.remove(&key);
                if keys.is_empty() {
                    self.unclaimed_by_trade.remove(&trade);
                }
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        !self.unresolved()
            && self.spot_inventory.is_none()
            && self.settlements.is_empty()
            && self.decision_conflicts.is_empty()
            && self.last_witness.is_none()
            && self.usdm_origin_ms.is_none()
    }

    pub(super) fn inventory_restricted(&self) -> bool {
        !self.external_orders.is_empty() || self.spot_inventory.as_deref()
            .is_some_and(|inventory| inventory.restricted())
    }

    pub(super) fn unresolved(&self) -> bool {
        !(self.unclaimed.is_empty()
            && !self.inventory_restricted()
            && self.terminal_disputes.is_empty()
            && self.conflicts.is_empty()
            && self.reverted_fees.is_empty()
            && self.differences.is_empty()
            && self.external_due.is_empty())
    }

    pub(super) fn disputed_fill(&self, key: Digest) -> bool {
        self.conflicts
            .values()
            .any(|c| field(c, "fill") == Some(key.hex().as_str()))
    }

    // No settled sale can consume a lot while an earlier claim on that
    // instrument might still take its place. Unknown scope or ordering blocks.
    pub(super) fn claim_predecessor_unresolved(
        &self, key: Digest, instrument: &InstrumentId, at: crate::event::ClaimPosition,
    ) -> bool {
        let could_precede = |fact: &Json| {
            let row = fact.get("competing_claim").unwrap_or(fact);
            if field(row, "instrument").is_some_and(|id| id != instrument.as_str()) {
                return false;
            }
            crate::event::ClaimPosition::read(row).ok().flatten().is_none_or(|p| {
                (p.height, p.log_index) <= (at.height, at.log_index)
                    || (p.height == at.height) != (p.block_hash == at.block_hash)
            })
        };
        self.unclaimed.iter().any(|(id, row)| *id != key && could_precede(row))
            || self.conflicts.values().any(|entry| {
                entry.get("original").is_none_or(could_precede)
                    || entry.get("observed").is_none_or(could_precede)
            })
    }

    /// An unassigned or disputed execution is a veto, never proof of ownership.
    pub(super) fn conflicts_with_zero_rejection(&self, order: &OrderEntry, report: &VenueReport) -> bool {
        self.conflicts_with_order_identity(order, &report.client_order_id, &report.venue_order_id)
    }

    pub(super) fn conflicts_with_order_identity(&self, order: &OrderEntry, client: &str, native: &str) -> bool {
        let overlaps = |fact: &Json| {
            field(fact, "client_order_id") == Some(client)
                || field(fact, "venue_order_id") == Some(native)
                    && field(fact, "instrument").is_none_or(|name| name == order.instrument.as_str())
        };
        let id = order.id.hex();
        self.unclaimed.values().any(overlaps) || self.conflicts.values().any(|conflict| {
            field(conflict, "order") == Some(id.as_str())
                || conflict.get("original").is_some_and(overlaps)
                || conflict.get("observed").is_some_and(overlaps)
        })
    }

    pub(super) fn blocks_strategy(
        &self,
        strategy: &StrategyId,
        orders: &BTreeMap<LogicalOrderId, OrderEntry>,
        client_index: &BTreeMap<String, LogicalOrderId>,
    ) -> bool {
        !self.differences.is_empty()
            || !self.reverted_fees.is_empty()
            || self.inventory_restricted()
            || self.terminal_disputes.keys().any(|id| orders.get(id)
                .is_none_or(|order| &order.strategy == strategy))
            || !self.external_due.is_empty()
            || self.unclaimed.values().any(|fact| {
                field(fact, "client_order_id").is_some_and(|client| {
                    client_index.get(client).and_then(|id| orders.get(id))
                        .is_some_and(|order| &order.strategy == strategy)
                })
            })
            || self.conflicts.values().any(|fact| {
                fact.get("order")
                    .and_then(Json::as_str)
                    .and_then(|s| Digest::parse_hex(s).ok())
                    .and_then(|id| orders.get(&LogicalOrderId(id)))
                    .is_none_or(|order| &order.strategy == strategy)
            })
    }

    pub(super) fn to_json(&self) -> Json {
        let entries = |map: &BTreeMap<Digest, Json>| {
            Json::Object(map.iter().map(|(k, v)| (k.hex(), v.clone())).collect())
        };
        let mut state = Json::object();
        if let Some(inventory) = &self.spot_inventory {
            state = state.set("spot_inventory_v2", inventory.to_json());
        }
        if !self.terminal_disputes.is_empty() {
            state = state.set("terminal_disputes_v1", Json::Object(self.terminal_disputes.iter()
                .map(|(id, event)| (id.hex(), event.to_json())).collect()));
        }
        if !self.external_orders.is_empty() {
            state = state.set("external_orders_v1", Json::Object(self.external_orders.iter()
                .map(|(key, event)| (key.hex(), event.to_json())).collect()));
        }
        if !self.reverted_fees.is_empty() {
            state = state.set("reverted_fees_v1", entries(&self.reverted_fees));
        }
        if let Some(origin) = self.usdm_origin_ms {
            state = state.set("usdm_funding", Json::object()
                .set("origin_ms", Json::int(origin as i64))
                .set("through_ms", self.usdm_through_ms.map_or(Json::Null, |ms| Json::int(ms as i64)))
                .set("economic_sequence", Json::int(self.usdm_economic_sequence as i64))
                .set("proof", self.usdm_profit_proof.map_or(Json::Null, |(sequence, economic_sequence)|
                    Json::array(vec![Json::int(sequence as i64), Json::int(economic_sequence as i64)]))));
        }
        if !self.funding_owners.is_empty() {
            state = state.set("funding_owners", Json::Object(self.funding_owners.iter()
                .map(|(key, owner)| (key.clone(), Json::str(owner.as_str()))).collect()));
        }
        state
            .set("unclaimed", entries(&self.unclaimed))
            .set("conflicts", entries(&self.conflicts))
            .set("decision_conflicts", entries(&self.decision_conflicts))
            .set(
                "last_witness",
                self.last_witness.clone().unwrap_or(Json::Null),
            )
            .set("settlements", Json::Object(self.settlements.clone()))
            .set(
                "external_due",
                Json::Object(
                    self.external_due
                        .iter()
                        .map(|(asset, n)| (asset.as_str().into(), Json::str(n.to_canonical())))
                        .collect(),
                ),
            )
            .set(
                "differences",
                Json::array(self.differences.iter().map(Json::str).collect()),
            )
    }

    pub(super) fn from_json(value: &Json) -> Result<Self> {
        if value.get("legacy_releases").is_some() {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: old terminal reservation state"));
        }
        let map = |name| {
            value
                .get(name)
                .and_then(Json::as_object)
                .ok_or_else(|| EconError::InvalidJson(format!("missing {name}")))
        };
        let entries = |name| {
            map(name)?
                .iter()
                .map(|(k, v)| Ok((Digest::parse_hex(k)?, v.clone())))
                .collect::<Result<_>>()
        };
        let unclaimed: BTreeMap<Digest, Json> = entries("unclaimed")?;
        let mut unclaimed_by_trade = BTreeMap::<_, BTreeSet<_>>::new();
        let mut unclaimed_by_client = BTreeMap::new();
        for (key, fact) in &unclaimed {
            let trade = Self::unclaimed_trade_number(fact);
            unclaimed_by_client.insert(Self::unclaimed_client_key(*key, fact), trade.clone());
            unclaimed_by_trade.entry(trade).or_default().insert(*key);
        }
        let native = value.get("usdm_funding");
        let usdm_origin_ms = native.map(|row| row.uint_field("origin_ms")).transpose()?;
        let usdm_economic_sequence = native.map(|row| row.uint_field("economic_sequence"))
            .transpose()?.unwrap_or_default();
        let usdm_through_ms = native.and_then(|row| row.get("through_ms"))
            .filter(|v| **v != Json::Null).map(|v| v.as_i64().and_then(|n| u64::try_from(n).ok())
                .ok_or_else(|| EconError::InvalidJson("USD-M funding cutoff".into()))).transpose()?;
        let usdm_profit_proof = native.and_then(|row| row.get("proof")).filter(|v| **v != Json::Null)
            .map(|v| -> Result<_> {
                let [sequence, revision] = v.as_array().map(Vec::as_slice).unwrap_or(&[]) else {
                    return Err(EconError::InvalidJson("USD-M funding proof".into()));
                };
                let read = |n: &Json| n.as_i64().and_then(|n| u64::try_from(n).ok())
                    .ok_or_else(|| EconError::InvalidJson("USD-M funding proof number".into()));
                Ok((read(sequence)?, read(revision)?))
            }).transpose()?;
        if usdm_profit_proof.is_some_and(|(seq, change)| {
            seq == 0 || change > seq || change > usdm_economic_sequence || usdm_through_ms.is_none()
        }) || usdm_through_ms.zip(usdm_origin_ms).is_some_and(|(end, origin)| end < origin) {
            return Err(EconError::Conflict { what: "invalid USD-M funding evidence" });
        }
        let mut state = Self {
            unclaimed, unclaimed_by_trade, unclaimed_by_client,
            spot_inventory: value.get("spot_inventory_v2")
                .map(spot_inventory::Inventory::from_json).transpose()?.map(Box::new),
            terminal_disputes: if value.get("terminal_disputes_v1").is_some() {
                map("terminal_disputes_v1")?.iter().map(|(id, row)| {
                    let event = DomainEvent::from_json(row)?;
                    if event.to_json() != *row {
                        return Err(EconError::InvalidJson("terminal dispute envelope".into()));
                    }
                    Ok((LogicalOrderId(Digest::parse_hex(id)?), event))
                }).collect::<Result<_>>()?
            } else { BTreeMap::new() },
            external_orders: if value.get("external_orders_v1").is_some() {
                map("external_orders_v1")?.iter().map(|(key, value)| {
                    let event = DomainEvent::from_json(value)?;
                    if event.to_json() != *value {
                        return Err(EconError::InvalidJson("external order event envelope".into()));
                    }
                    Ok((Digest::parse_hex(key)?, event))
                }).collect::<Result<_>>()?
            } else { BTreeMap::new() },
            conflicts: map("conflicts")?.iter().map(|(id, row)| {
                // Both the original writer and Journal replay use the full
                // conflict payload as the resolution key.
                let identity = Digest::of_json(row);
                if *id != identity.hex() {
                    return Err(EconError::Conflict { what: "fill conflict snapshot identity" });
                }
                Ok((identity, row.clone()))
            }).collect::<Result<_>>()?,
            reverted_fees: match value.get("reverted_fees_v1") {
                Some(_) => entries("reverted_fees_v1")?,
                None => BTreeMap::new(),
            },
            decision_conflicts: entries("decision_conflicts")?,
            settlements: map("settlements")?.clone(),
            transfers:BTreeMap::new(),
            funding_owners: match value.get("funding_owners") {
                None => BTreeMap::new(),
                Some(_) => map("funding_owners")?.iter().map(|(key, owner)| {
                    Ok((key.clone(), StrategyId::new(owner.as_str().ok_or_else(|| EconError::InvalidJson("funding owner".into()))?)?))
                }).collect::<Result<_>>()?,
            },
            funding_totals: BTreeMap::new(),
            usdm_origin_ms,
            usdm_through_ms,
            usdm_economic_sequence,
            usdm_profit_proof,
            unattributed_cost_count: 0,
            last_witness: value
                .get("last_witness")
                .filter(|v| **v != Json::Null)
                .cloned(),
            external_due: map("external_due")?
                .iter()
                .map(|(asset, v)| {
                    Ok((
                        AssetId::new(asset)?,
                        Cash::parse(
                            v.as_str()
                                .ok_or_else(|| EconError::InvalidJson("external due".into()))?,
                        )?,
                    ))
                })
                .collect::<Result<_>>()?,
            differences: rows(value, "differences")?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| EconError::InvalidJson("account difference".into()))
                })
                .collect::<Result<_>>()?,
        };
        for (key, row) in &state.settlements {
            let kind = row.str_field("kind")?;
            if kind=="TRANSFER" {
                let amount=state.transfers.entry(AssetId::new(row.str_field("asset")?)?).or_default();
                amount.0=amount.0.checked_add(Cash::parse(row.str_field("amount")?)?)?;
                amount.1+=1; amount.2=amount.2.max(row.int_field("at_ns")?);
            }
            if kind == "ACCOUNT_FEE" && !Cash::parse(row.str_field("amount")?)?.is_zero() {
                state.unattributed_cost_count += 1;
            }
            if kind != "FUNDING" { continue; }
            let owner = field(row, "strategy").map(StrategyId::new).transpose()?
                .or_else(|| state.funding_owners.get(key).cloned());
            let total = state.funding_totals.entry(owner).or_default();
            *total = total.checked_add(Cash::parse(row.str_field("amount")?)?)?;
        }
        Ok(state)
    }

    pub(super) fn settled_funding(&self, strategy: &StrategyId, sole_owner: bool) -> Result<Option<Cash>> {
        let attributed = self.funding_totals.get(&Some(strategy.clone())).copied().unwrap_or_default();
        match self.funding_totals.get(&None) {
            Some(amount) if sole_owner => attributed.checked_add(*amount).map(Some),
            Some(_) => Ok(None),
            None => Ok(Some(attributed)),
        }
    }

    pub(super) fn unattributed_cost_count(&self) -> u64 { self.unattributed_cost_count }
}

fn field<'a>(doc: &'a Json, name: &str) -> Option<&'a str> {
    doc.get(name).and_then(Json::as_str)
}

/// A later source may add the unknown instrument, side, or fee currency.
/// Neither observation time nor transport provenance changes an execution's economics.
pub(super) fn compatible(a: &Json, b: &Json) -> bool {
    // Later evidence can add a missing chain position, never replace one already observed.
    if a.get("claim_position_v1").zip(b.get("claim_position_v1")).is_some_and(|(x, y)| x != y) {
        return false;
    }
    [
        "venue",
        "account",
        "risk_domain",
        "product",
        "venue_order_id",
        "client_order_id",
        "native_trade_id",
        "instrument",
        "side",
        "qty",
        "price",
        "gross_quote",
        "fee",
        "fee_asset",
    ]
    .iter()
    .all(|k| {
        if *k == "fee_asset" && a.get("fee").and_then(Json::as_str) == Some("0") {
            return true;
        }
        field(a, k).zip(field(b, k)).is_none_or(|(x, y)| x == y)
    })
}

#[test]
fn c8_observation_can_add_but_never_replace_a_claim_position() {
    let row = Json::object().set("native_trade_id", Json::str(format!("137:0x{}:2", "aa".repeat(32))));
    let qualified = |height| crate::event::ClaimPosition::attach(row.clone(), Some(crate::event::ClaimPosition {
        height, log_index: 2, block_hash: Digest::of(b"block"),
    }));
    assert!(compatible(&row, &qualified(8)));
    assert!(compatible(&qualified(8), &qualified(8)));
    assert!(!compatible(&qualified(8), &qualified(9)));
}

fn accumulated(map: &mut BTreeMap<AssetId, Cash>, asset: &AssetId, delta: Cash) -> Result<()> {
    let old = map.get(asset).copied().unwrap_or_default();
    map.insert(asset.clone(), old.checked_add(delta)?);
    Ok(())
}

impl EconomicCore {
    /// Observation token for the managed USD-M account. Journal decisions keep their
    /// public financial revisions even when they made no economic change.
    pub fn external_transfers(&self,asset:&AssetId)->Cash{
        self.account_observations.transfers.get(asset).copied().unwrap_or_default().0
    }
    pub fn transfer_cuts(&self)->impl Iterator<Item=(&AssetId,&(Cash,u64,i64))>{
        self.account_observations.transfers.iter()
    }
    /// Iterate the deduplicated postings with their recorded book, if known.
    pub fn posted_funding(&self) -> impl Iterator<Item = (Option<&str>, &Json)> {
        self.account_observations.settlements.iter().filter_map(move |(key, row)| {
            (field(row, "kind") == Some("FUNDING")).then(|| {
                let strategy = field(row, "strategy").or_else(|| {
                    self.account_observations.funding_owners.get(key).map(|id| id.as_str())
                });
                (strategy, row)
            })
        })
    }

    pub fn usdm_funding_economic_sequence(&self) -> u64 {
        self.account_observations.usdm_economic_sequence
    }

    /// Signed posted cash only. An unattributed transfer across owners is unknown.
    pub(crate) fn booked_funding(&self, strategy: &StrategyId) -> Option<Cash> {
        if !self.is_perp() { return None; }
        self.account_observations.settled_funding(strategy, self.ledger().strategies().nth(1).is_none())
            .ok().flatten()
    }

    pub(super) fn record_usdm_economic_transition(&mut self, event: &DomainEvent) {
        use DomainEventType::*;
        let changes_economics = match event.event_type {
            #[cfg(feature = "local-covered-journal")]
            LocalCoveredTransition => true,
            DecisionAccepted => ["orders", "cancellations"].iter().any(|key| event.payload.get(key)
                .and_then(Json::as_array).is_some_and(|rows| !rows.is_empty())),
            PersonalRequestChanged => event.payload.get("approved").is_some(),
            ClientRangeReserved => false,
            PersonalMarketRegistered | IntervalPairRegistered | RiskProtectionChanged | DecisionRejected | NoOrderRecorded | ShutdownBoundaryRecorded | PaperPerpMarginPolicyInstalled => false,
            RecoveryObserved => event.payload.str_field("disposition") != Ok("USD_M_FUNDING_WINDOW"),
            OrderInstalled | ReservationReleased | TransportInstalled | OrderSent | OrderAcknowledged
            | FillApplied | OrderTerminal | ReconciliationInstalled | ConflictObserved | StopEffective | PersonalMaintenanceEnded => true,
            CapitalManagementInstalled => event.changes_valuation(),
        };
        if let Some(records)=self.risk_records.as_mut(){
            if event.changes_valuation() {
                records.pnl_cut=event.sequence;
            }
        }
        if changes_economics || event.event_type==RecoveryObserved { self.evidence_sequence=event.sequence; }
        if changes_economics && self.account_observations.usdm_origin_ms.is_some() { self.account_observations.usdm_economic_sequence = event.sequence; }
    }

    /// Bounded status summary. Complete originals and postings remain in the Journal.
    pub fn financial_reconciliation_view(&self) -> Json {
        const LIMIT: usize = 32;
        let observations = &self.account_observations;
        let terminal: Vec<_> = self
            .orders
            .obligations()
            .filter(|o| o.state.is_terminal() && !o.terminal_fills_complete())
            .collect();
        let native_closes = self.orders.discrepancy_orders()
            .take(LIMIT).map(|order| Json::object()
                .set("client_order_id", Json::str(order.client_order_id.as_str()))
                .set("placement_position_qty", Json::str(order.qty.to_canonical()))
                .set("triggered_order_qty", Json::str(order.close_activation_qty.unwrap_or_default().to_canonical())))
            .collect::<Vec<_>>();
        let mut view = Json::object()
            .set("native_close_position_differences", Json::array(native_closes))
            .set(
                "unclaimed_count",
                Json::int(observations.unclaimed.len() as i64),
            )
            .set(
                "unclaimed",
                Json::array(
                    observations
                        .unclaimed
                        .values()
                        .take(LIMIT)
                        .cloned()
                        .collect(),
                ),
            )
            .set(
                "terminal_missing_detail_count",
                Json::int(terminal.len() as i64),
            )
            .set(
                "terminal_missing_details",
                Json::array(
                    terminal
                        .into_iter()
                        .take(LIMIT)
                        .map(|o| {
                            Json::object()
                                .set("client_order_id", Json::str(o.client_order_id.as_str()))
                                .set(
                                    "executed_lower_bound",
                                    Json::str(
                                        o.terminal_cumulative_qty
                                            .unwrap_or_default()
                                            .to_canonical(),
                                    ),
                                )
                                .set("installed_qty", Json::str(o.filled_qty.to_canonical()))
                        })
                        .collect(),
                ),
            )
            .set(
                "settled_external_events",
                Json::int(observations.settlements.len() as i64),
            )
            .set(
                "account_cutoff_ns",
                observations
                    .last_witness
                    .as_ref()
                    .and_then(|w| w.get("cutoff_ns"))
                    .cloned()
                    .unwrap_or(Json::Null),
            )
            .set(
                "account_differences",
                Json::array(
                    observations
                        .differences
                        .iter()
                        .take(LIMIT)
                        .map(Json::str)
                        .collect(),
                ),
            )
            .set(
                "fill_conflict_count",
                Json::int(observations.conflicts.len() as i64),
            )
            .set(
                "decision_conflict_count",
                Json::int(observations.decision_conflicts.len() as i64),
            )
            .set("unresolved", Json::Bool(self.has_unresolved_settlement()));
        if !observations.reverted_fees.is_empty() {
            view = view
                .set("reverted_fee_count", Json::int(observations.reverted_fees.len() as i64))
                .set("reverted_fees", Json::array(observations.reverted_fees.values()
                    .take(LIMIT).cloned().collect()));
        }
        if !observations.terminal_disputes.is_empty() {
            view = view
                .set("terminal_dispute_count", Json::int(observations.terminal_disputes.len() as i64))
                .set("terminal_disputes", Json::array(observations.terminal_disputes.values()
                    .take(LIMIT).map(|event| event.payload.clone()).collect()));
        }
        view
    }

    pub fn strategy_identity_conflicted(&self, strategy: &StrategyId) -> bool {
        self.account_observations
            .decision_conflicts
            .values()
            .any(|fact| {
                field(fact, "decision_key")
                    .and_then(|key| self.decisions.get(key))
                    .and_then(|record| record.strategy.as_ref())
                    .is_none_or(|owner| owner == strategy)
            })
    }

    /// Called only by the trusted recovery authority, after reviewing the recorded originals.
    /// Confirming the original decision cannot submit an order or restore any sending grant.
    pub fn resolve_decision_conflict(
        &mut self,
        conflict: Digest,
        original: Digest,
        verification: Digest,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        self.confirm_conflicted_decision(conflict, original)?;
        let payload = Json::object()
            .set("disposition", Json::str("DECISION_CONFLICT_RESOLVED"))
            .set("conflict", Json::str(conflict.hex()))
            .set("original", Json::str(original.hex()))
            .set("verification", Json::str(verification.hex()));
        self.issue_account_observation(payload, None, None, logical, mono);
        Ok(())
    }

    fn confirm_conflicted_decision(&mut self, conflict: Digest, original: Digest) -> Result<()> {
        let fact = self
            .account_observations
            .decision_conflicts
            .get(&conflict)
            .ok_or(EconError::NotFound {
                what: "decision conflict",
            })?;
        if self
            .decisions
            .get(fact.str_field("decision_key")?)
            .is_none_or(|d| d.payload_digest != original)
        {
            return Err(EconError::Conflict {
                what: "reviewed decision differs from installed original",
            });
        }
        self.account_observations
            .decision_conflicts
            .remove(&conflict);
        Ok(())
    }

    pub(super) fn scoped_fill_id(&self, instrument: &InstrumentId, native: &str) -> Json {
        let scope = &self.config.descriptor;
        Json::object()
            .set("risk_domain", Json::str(scope.risk_domain.as_str()))
            .set("product", Json::str(scope.product.as_str()))
            .set("venue", Json::str(scope.venue.as_str()))
            .set("account", Json::str(scope.account.as_str()))
            .set("instrument", Json::str(instrument.as_str()))
            .set("native_trade_id", Json::str(native))
    }

    pub(super) fn report_observation(&self, report: &VenueReport, side: Option<Side>) -> Json {
        let fact = self.scoped_fill_id(
            &report.instrument,
            report.native_trade_id.as_deref().unwrap_or(""),
        )
        .set(
            "side",
            side.map(|s| Json::str(s.as_str())).unwrap_or(Json::Null),
        )
        .set("venue_order_id", Json::str(&report.venue_order_id))
        .set("client_order_id", Json::str(&report.client_order_id))
        .set("qty", Json::str(report.qty.to_canonical()))
        .set("price", Json::str(report.price.to_canonical()))
        .set("fee", Json::str(report.fee.to_canonical()))
        .set("fee_asset", Json::str(report.fee_asset.as_str()))
        .set("at_ns", Json::int(report.time.ticks_ns))
        .set("source", Json::str(&report.provenance))
        .set("source_report", report.to_json());
        let fact = crate::event::ClaimPosition::attach(fact, report.claim_position);
        match report.gross_quote {Some(n)=>fact.set("gross_quote",Json::str(n.to_canonical())),None=>fact}
    }

    pub(super) fn trade_observation(&self, trade: &VenueTrade) -> Json {
        let fact=self.scoped_fill_id(
            trade
                .instrument
                .as_ref()
                .unwrap_or(&self.config.descriptor.instrument),
            &trade.native_trade_id,
        )
        .set(
            "instrument",
            trade
                .instrument
                .as_ref()
                .map(|v| Json::str(v.as_str()))
                .unwrap_or(Json::Null),
        )
        .set("side", Json::str(trade.side.as_str()))
        .set("venue_order_id", Json::str(&trade.venue_order_id))
        .set("client_order_id", Json::str(&trade.client_order_id))
        .set("qty", Json::str(trade.qty.to_canonical()))
        .set("price", Json::str(trade.price.to_canonical()))
        .set("fee", Json::str(trade.fee.to_canonical()))
        .set(
            "fee_asset",
            trade
                .fee_asset
                .as_ref()
                .map(|v| Json::str(v.as_str()))
                .unwrap_or(Json::Null),
        )
        .set("at_ns", Json::int(trade.at_ns))
        .set("source", Json::str("venue-account-trade-tape"));
        let fact = crate::event::ClaimPosition::attach(fact, trade.claim_position);
        match trade.gross_quote {Some(n)=>fact.set("gross_quote",Json::str(n.to_canonical())),None=>fact}
    }

    fn observation_key(&self, fact: &Json) -> Result<Digest> {
        let d = &self.config.descriptor;
        if fact.str_field("risk_domain")? != d.risk_domain.as_str()
            || fact.str_field("venue")? != d.venue.as_str()
            || fact.str_field("account")? != d.account.as_str()
            || fact.str_field("product")? != d.product.as_str()
        {
            return Err(EconError::Conflict {
                what: "external fill outside real account",
            });
        }
        crate::event::ClaimPosition::read(fact)?;
        let native = fact.str_field("native_trade_id")?;
        if native.is_empty() {
            return Err(EconError::InvalidInput(
                "missing native trade identity".into(),
            ));
        }
        if let Some(instrument) = field(fact, "instrument") {
            return Ok(crate::ids::NativeFillKey {
                venue: d.venue.clone(),
                account: d.account.clone(),
                instrument: InstrumentId::new(instrument)?,
                native_trade_id: native.to_owned(),
            }
            .digest());
        }
        // Legacy observations without a market cannot collide across known products/orders.
        Ok(Digest::of_json(&Json::array(vec![
            Json::str("unknown-instrument"),
            Json::str(native),
            Json::str(fact.str_field("client_order_id")?),
            Json::str(fact.str_field("venue_order_id")?),
        ])))
    }

    pub(super) fn installed_fill_observation(&self, key: Digest, current: &OrderEntry) -> Json {
        self.fill_index
            .get(&key)
            .and_then(|id| {
                if *id == current.id {
                    Some(current)
                } else {
                    self.orders.get(id)
                }
            })
            .and_then(|order| {
                order.fills.iter().find_map(|fill| {
                    let id = self
                        .scoped_fill_id(&order.instrument, &fill.native_trade_id)
                        .set("side", Json::str(order.side.as_str()))
                        .set("client_order_id", Json::str(order.client_order_id.as_str()))
                        .set("venue_order_id", Json::str(&fill.venue_order_id))
                        .set("qty", Json::str(fill.qty.to_canonical()))
                        .set("price", Json::str(fill.price.to_canonical()))
                        .set("fee", Json::str(fill.fee.to_canonical()))
                        .set("fee_asset", Json::str(fill.fee_asset.as_str()))
                        .set("at_ns", Json::int(fill.at_ns))
                        .set(
                            "source_report_digest",
                            Json::str(fill.source_report_digest.hex()),
                        );
                    let id=match fill.gross_quote {Some(n)=>id.set("gross_quote",Json::str(n.to_canonical())),None=>id};
                    let id = crate::event::ClaimPosition::attach(id, fill.claim_position);
                    (self.observation_key(&id) == Ok(key)).then_some(id)
                })
            })
            .unwrap_or(Json::Null)
    }

    pub(super) fn observation_deltas(&self, fact: &Json) -> Result<BTreeMap<AssetId, Cash>> {
        let mut net = BTreeMap::new();
        let qty = Qty::parse(fact.str_field("qty")?)?;
        let price = Price::parse(fact.str_field("price")?)?;
        let fee = Cash::parse(fact.str_field("fee")?)?;
        if !qty.is_positive() || !price.is_positive() || fee.is_negative() {
            return Err(EconError::InvalidInput(
                "invalid external fill economics".into(),
            ));
        }
        if !self.is_perp() {
            let base = field(fact, "instrument")
                .map(InstrumentId::new)
                .transpose()?
                .as_ref()
                .and_then(|i| self.instrument_base(i))
                .cloned();
            if let (Some(base), Some(side)) = (base, field(fact, "side")) {
                let side=Side::parse(side)?;
                // Missing native consideration is an unresolved fact, not an inferred cash posting.
                let principal=match field(fact,"gross_quote") {
                    Some(s)=>Some(Cash::parse(s)?),
                    None if self.config.descriptor.mode.requires_native_consideration(self.config.descriptor.product)=>None,
                    None=>Some(match side {Side::Buy=>price.mul_qty_ceil(qty)?,Side::Sell=>price.mul_qty_floor(qty)?}),
                };
                let q=principal.unwrap_or(Cash::ZERO);
                let (base_change, quote_change)=match side {Side::Buy=>(Cash::from(qty),q.checked_neg()?),
                    Side::Sell=>(Cash::from(qty).checked_neg()?,q)};
                accumulated(&mut net, &base, base_change)?;
                accumulated(&mut net, &self.config.quote, quote_change)?;
            }
        }
        // An unowned derivative changes a position; only an explicit cash fee is known here.
        if let Some(asset) = field(fact, "fee_asset") {
            accumulated(&mut net, &AssetId::new(asset)?, fee.checked_neg()?)?;
        }
        Ok(net)
    }

    pub(super) fn suspense_update(
        &self,
        before: Option<&Json>,
        after: Option<&Json>,
    ) -> Result<BTreeMap<AssetId, Cash>> {
        let mut delta = BTreeMap::new();
        if let Some(old) = before {
            for (asset, n) in self.observation_deltas(old)? {
                accumulated(&mut delta, &asset, n.checked_neg()?)?;
            }
        }
        if let Some(new) = after {
            for (asset, n) in self.observation_deltas(new)? {
                accumulated(&mut delta, &asset, n)?;
            }
        }
        delta
            .into_iter()
            .map(|(asset, n)| Ok((asset.clone(), self.ledger.suspense(&asset).checked_add(n)?)))
            .collect()
    }

    pub(super) fn install_fill_time(order: &mut OrderEntry, report: &VenueReport) -> Result<bool> {
        let source = report.provenance.as_str();
        if !matches!(
            source,
            "binance:spot-full:order-transact-time" | "binance:myTrades:trade-time"
        ) {
            return Ok(false);
        }
        let fill = order
            .fills
            .iter_mut()
            .find(|f| Some(f.native_trade_id.as_str()) == report.native_trade_id.as_deref())
            .ok_or(EconError::NotFound {
                what: "fill for timestamp evidence",
            })?;
        if report.qty != cash_to_qty(fill.qty)?
            || report.price != fill.price
            || report.fee != fill.fee
            || (fill.fee.is_positive() && report.fee_asset != fill.fee_asset)
            || report.venue_order_id != fill.venue_order_id
            || order.client_order_id.as_str() != report.client_order_id
        {
            return Err(EconError::Conflict {
                what: "timestamp evidence differs from settled execution",
            });
        }
        let precise = source == "binance:myTrades:trade-time";
        let slot = if precise {
            &mut fill.trade_occurrence_ns
        } else {
            &mut fill.order_transaction_ns
        };
        if let Some(ns) = slot {
            if *ns != report.time.ticks_ns {
                return Err(EconError::Conflict {
                    what: "inconsistent native execution time evidence",
                });
            }
            return Ok(false);
        }
        *slot = Some(report.time.ticks_ns);
        if precise {
            fill.at_ns = report.time.ticks_ns;
        }
        Ok(true)
    }

    pub(super) fn issue_account_observation(
        &mut self,
        payload: Json,
        order: Option<LogicalOrderId>,
        key: Option<Digest>,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) {
        self.financial_revision += 1;
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::RecoveryObserved,
            payload,
            order,
            None,
            key,
            None,
            logical,
            mono,
        );
        self.emit(event);
    }

    /// The OMS keeps the buyer after a transfer. A dispute also follows
    /// the exact transferred fill into books that still bear its economics.
    /// Only a witnessed onward transfer can remove a recipient's share.
    /// A sale can leave proceeds and a disputed entry cost in that book.
    pub(super) fn disputed_spot_transfer(&self, owner: &StrategyId) -> bool {
        if self.config.descriptor.product != Product::Spot
            || self.account_observations.conflicts.is_empty()
        {
            return false;
        }
        let Some(received) = self.capital.transferred_fills.get(owner) else {
            return false;
        };
        self.account_observations.conflicts.values().any(|row| {
            let Some(key) = field(row, "fill").and_then(|value| Digest::parse_hex(value).ok()) else {
                return true;
            };
            if !received.contains(&key) {
                return false;
            }
            let mut share = Cash::ZERO;
            for movement in self.capital.position_transfers() {
                let incoming = &movement.destination_strategy == owner;
                for source in &movement.sources {
                    if !incoming && &source.source_strategy != owner {
                        continue;
                    }
                    for leg in source.legs.iter().filter(|leg| leg.fill_ref == key) {
                        let next = if incoming {
                            share.checked_add(leg.quantity)
                        } else {
                            share.checked_sub(leg.quantity)
                        };
                        let Ok(next) = next else { return true };
                        share = next;
                    }
                }
            }
            !share.is_zero()
        })
    }

    /// The trusted independent account adapter may confirm the originally recorded
    /// economics of a disputed fill. Contradictory settled amounts require a separate correction.
    pub fn resolve_fill_conflict(
        &mut self,
        conflict: Digest,
        confirmation: &Json,
        verification: Digest,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        self.verify_fill_resolution(conflict, confirmation, verification)?;
        self.account_observations.conflicts.remove(&conflict);
        let payload = Json::object()
            .set("disposition", Json::str("FILL_CONFLICT_RESOLVED"))
            .set("conflict", Json::str(conflict.hex()))
            .set("confirmation", confirmation.clone())
            .set("verification", Json::str(verification.hex()));
        self.issue_account_observation(payload, None, None, logical, mono);
        Ok(())
    }

    fn verify_fill_resolution(
        &self,
        conflict: Digest,
        confirmation: &Json,
        verification: Digest,
    ) -> Result<()> {
        let stored =
            self.account_observations
                .conflicts
                .get(&conflict)
                .ok_or(EconError::NotFound {
                    what: "fill conflict",
                })?;
        let original = stored.get("original").ok_or(EconError::NotFound {
            what: "original disputed execution",
        })?;
        let key = self.observation_key(confirmation)?;
        if self.config.descriptor.product == Product::Spot {
            // Redelivery can omit a payment. Independent evidence resolving
            // contradictory paid amounts must identify the original one.
            // A pending or unclaimed execution can also have an order
            // reference. Only the fill index establishes a posted owner.
            let posted = if let Some(id) = self.fill_index.get(&key) {
                let order = self.orders.get(id).ok_or(EconError::NotFound {
                    what: "posted Spot fill owner",
                })?;
                let fact = self.installed_fill_observation(key, order);
                if fact == Json::Null || stored.str_field("order")? != id.hex()
                    || !compatible(&fact, original) || !compatible(&fact, confirmation)
                {
                    return Err(EconError::Conflict {
                        what: "Spot dispute differs from posted execution",
                    });
                }
                Some(fact)
            } else {
                None
            };
            let paid = posted.as_ref().and_then(|fact| field(fact, "gross_quote"))
                .or_else(|| field(original, "gross_quote"));
            let disputed_quote = paid.zip(stored.get("observed").and_then(|row| field(row, "gross_quote")))
                .is_some_and(|(paid, other)| paid != other);
            if verification == Digest::ZERO
                || disputed_quote && field(confirmation, "gross_quote") != paid
            {
                return Err(EconError::Conflict {
                    what: "incomplete independent Spot fill confirmation",
                });
            }
        }
        if [
            "client_order_id",
            "venue_order_id",
            "native_trade_id",
            "instrument",
            "side",
            "qty",
            "price",
            "fee",
            "fee_asset",
        ]
        .iter()
        .any(|name| field(confirmation, name).is_none() || field(original, name).is_none())
            || stored.str_field("fill")? != key.hex()
            // An independent confirmation of price alone cannot settle a disputed log position.
            || original.get("claim_position_v1").is_some()
                && original.get("claim_position_v1") != confirmation.get("claim_position_v1")
            || !compatible(original, confirmation)
        {
            return Err(EconError::Conflict {
                what: "independent evidence does not verify the recorded fill",
            });
        }
        Ok(())
    }

    pub(super) fn record_fill_conflict(
        &mut self,
        key: Digest,
        order: Option<LogicalOrderId>,
        original: Json,
        observed: Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) {
        let payload = Json::object()
            .set("disposition", Json::str("FILL_CONFLICT"))
            .set("fill", Json::str(key.hex()))
            .set(
                "order",
                order.map(|o| Json::str(o.hex())).unwrap_or(Json::Null),
            )
            .set("original", original)
            .set("observed", observed);
        let identity = Digest::of_json(&payload);
        if self
            .account_observations
            .conflicts
            .insert(identity, payload.clone())
            .is_none()
        {
            self.issue_account_observation(payload, order, Some(key), logical, mono);
        }
    }

    pub(super) fn observe_unclaimed(
        &mut self,
        mut fact: Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        let key = self.observation_key(&fact)?;
        if self.restored_spot_trade(&fact)? {
            return Ok(());
        }
        if let Some(owner) = self.fill_index.get(&key).copied() {
            let original = self.installed_fill_observation(key, &self.orders[&owner]);
            if !compatible(&original, &fact) {
                self.record_fill_conflict(key, Some(owner), original, fact, logical, mono);
            }
            return Ok(());
        }
        let old_key = self.previous_unclaimed(&fact, key);
        let old = old_key.and_then(|k| self.account_observations.unclaimed.get(&k));
        if let Some(old) = old {
            if !compatible(old, &fact) {
                self.record_fill_conflict(key, None, old.clone(), fact, logical, mono);
                return Ok(());
            }
            let mut merged = old.clone();
            for name in ["instrument", "side", "fee_asset","gross_quote"] {
                if field(old, name).is_none() && field(&fact, name).is_some() {
                    merged = merged.set(name, fact.get(name).unwrap().clone());
                }
            }
            if old.get("claim_position_v1").is_none() {
                if let Some(position) = fact.get("claim_position_v1") {
                    merged = merged.set("claim_position_v1", position.clone());
                }
            }
            if merged == *old {
                return Ok(());
            }
            fact = merged.set("additional_source", fact);
        }
        let target = self.observation_key(&fact)?;
        let planned = self.suspense_update(old, Some(&fact))?;
        let payload = Json::object()
            .set("disposition", Json::str("UNCLAIMED_FILL"))
            .set("fact", fact.clone())
            .set(
                "prior",
                old_key.map(|k| Json::str(k.hex())).unwrap_or(Json::Null),
            );
        if let Some(k) = old_key {
            self.account_observations.remove_unclaimed(k);
        }
        self.ledger.commit_suspense(planned);
        self.account_observations.insert_unclaimed(target, fact);
        self.issue_account_observation(payload, None, Some(target), logical, mono);
        Ok(())
    }

    pub(super) fn has_provisional_unclaimed(&self, fact: &Json, key: Digest) -> bool {
        self.previous_unclaimed(fact, key)
            .is_some_and(|old| old != key)
    }

    fn previous_unclaimed(&self, fact: &Json, key: Digest) -> Option<Digest> {
        if self.account_observations.unclaimed.contains_key(&key) {
            return Some(key);
        }
        // Complete an old row only when its native order/client identity is identical.
        // Never join two known different instruments that reuse a trade number.
        let trade = AccountObservations::unclaimed_trade_number(fact);
        let mut matches = self.account_observations.unclaimed_by_trade.get(&trade)?
            .iter().filter(|id| {
                let old = &self.account_observations.unclaimed[*id];
                (field(old, "instrument").is_none() || field(fact, "instrument").is_none())
                    && ["client_order_id", "venue_order_id"].iter()
                        .all(|name| field(old, name) == field(fact, name))
            });
        let id = matches.next()?;
        matches.next().is_none().then_some(*id)
    }

    pub(super) fn unclaimed_trades(&self) -> Result<Vec<VenueTrade>> {
        let observations = &self.account_observations;
        let mut candidates = Vec::new();
        if self.client_index.len() < observations.unclaimed_by_client.len() {
            // Include malformed legacy facts to preserve the original validation
            // error at the same digest position.
            observations.extend_unclaimed_for_client(None, &mut candidates);
            for client in self.client_index.keys() {
                observations.extend_unclaimed_for_client(Some(client), &mut candidates);
            }
        } else {
            candidates.extend(observations.unclaimed_by_client.keys()
                .filter(|(client, _)| client.as_ref().is_none_or(|id| self.client_index.contains_key(id)))
                .map(|(_, key)| *key));
        }
        candidates.sort_unstable();
        let mut trades = Vec::new();
        for key in candidates {
            let fact = &observations.unclaimed[&key];
            let Some(order) = self.order_by_client_id(fact.str_field("client_order_id")?) else {
                continue;
            };
            if order.venue_order_id.as_deref() != field(fact, "venue_order_id")
                || field(fact, "instrument").is_some_and(|i| i != order.instrument.as_str())
                || (field(fact, "instrument").is_none() && !self.additional_spot_bases.is_empty())
            {
                continue;
            }
            let side = field(fact, "side")
                .map(Side::parse)
                .transpose()?
                .unwrap_or(order.side);
            trades.push(VenueTrade {
                claim_position: crate::event::ClaimPosition::read(fact)?,
                gross_quote: field(fact,"gross_quote").map(Cash::parse).transpose()?,
                instrument: Some(order.instrument.clone()),
                side,
                fee_asset: field(fact, "fee_asset").map(AssetId::new).transpose()?,
                client_order_id: fact.str_field("client_order_id")?.to_owned(),
                venue_order_id: fact.str_field("venue_order_id")?.to_owned(),
                native_trade_id: fact.str_field("native_trade_id")?.to_owned(),
                qty: Qty::parse(fact.str_field("qty")?)?,
                price: Price::parse(fact.str_field("price")?)?,
                fee: Cash::parse(fact.str_field("fee")?)?,
                at_ns: fact.int_field("at_ns")?,
            });
        }
        Ok(trades)
    }

    pub(super) fn add_account_liabilities(&self, report: &mut ReconcileReport) {
        for id in self.account_observations.reverted_fees.keys() {
            report.unresolved_fills.push(format!("unattributed redemption fee {}", id.hex()));
        }
        for id in self.account_observations.terminal_disputes.keys() {
            report.unresolved_fills.push(format!("terminal dispute {}", id.hex()));
        }
        for ((client, _), id) in &self.account_observations.unclaimed_by_client {
            if let Some(id) = id {
                if client.as_deref().and_then(|c| self.order_by_client_id(c)).is_some() {
                    report.unresolved_fills.push(id.clone());
                } else {
                    report.unattributable_trades.push(id.clone());
                }
            }
        }
        for (id, conflict) in &self.account_observations.conflicts {
            let native = conflict
                .get("observed")
                .and_then(|o| field(o, "native_trade_id"));
            report.unresolved_fills.push(
                native
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("fill conflict {}", id.hex())),
            );
        }
        for order in self
            .orders
            .values()
            .filter(|o| o.state.is_terminal() && !o.terminal_fills_complete())
        {
            report.unresolved_fills.push(format!(
                "{}: cumulative {}, installed {}",
                order.client_order_id.as_str(),
                order.terminal_cumulative_qty.unwrap_or_default(),
                order.filled_qty
            ));
        }
        if self.perp.has_unknown_basis() {
            report
                .unresolved_fills
                .push("perpetual position lacks verified exact opening basis".into());
        }
        report.unattributable_trades.sort();
        report.unattributable_trades.dedup();
        report.unresolved_fills.sort();
        report.unresolved_fills.dedup();
    }

    pub(super) fn replay_account_observation(&mut self, event: &DomainEvent) -> Result<bool> {
        let p = &event.payload;
        match field(p, "disposition") {
            Some(terminal_evidence::DISPOSITION) => self.replay_terminal_dispute(event)?,
            Some("SPOT_INVENTORY_OBSERVED") => self.replay_spot_inventory(event)?,
            Some("EXTERNAL_ORDER_OBSERVED") => self.replay_external_order(event)?,
            Some("UNCLAIMED_FILL") => {
                let fact = p.get("fact").ok_or(EconError::NotFound {
                    what: "unclaimed fact",
                })?;
                let key = self.observation_key(fact)?;
                let prior = field(p, "prior").map(Digest::parse_hex).transpose()?;
                if Some(key) != event.fill_ref
                    || self.fill_index.contains_key(&key)
                    || self.restored_spot_trade(fact)?
                    || self.previous_unclaimed(fact, key) != prior
                {
                    return Err(EconError::Conflict {
                        what: "unclaimed replay identity",
                    });
                }
                let old = prior.and_then(|k| self.account_observations.unclaimed.get(&k));
                if old.is_some_and(|old| !compatible(old, fact)) {
                    return Err(EconError::Conflict {
                        what: "unclaimed replay conflict",
                    });
                }
                let planned = self.suspense_update(old, Some(fact))?;
                if let Some(k) = prior {
                    self.account_observations.remove_unclaimed(k);
                }
                self.ledger.commit_suspense(planned);
                self.account_observations.insert_unclaimed(key, fact.clone());
            }
            Some("TERMINAL_RESERVE_CORRECTION" | "PERP_COST_CORRECTION") => {
                return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: old recovery adjustment"));
            }
            Some("DECISION_CONFLICT_RESOLVED") => {
                let _verification = Digest::parse_hex(p.str_field("verification")?)?;
                self.confirm_conflicted_decision(
                    Digest::parse_hex(p.str_field("conflict")?)?,
                    Digest::parse_hex(p.str_field("original")?)?,
                )?;
            }
            Some("FILL_TIME_EVIDENCE") => {
                let report =
                    VenueReport::from_json(p.get("report").ok_or(EconError::NotFound {
                        what: "supplemental time report",
                    })?)?;
                let key = Self::fill_key(&report)?;
                if event.fill_ref != Some(key)
                    || event.order_ref.as_ref() != self.fill_index.get(&key)
                {
                    return Err(EconError::Conflict {
                        what: "timestamp evidence ownership",
                    });
                }
                let spot = self.live_spot_payments();
                let mut order =
                    self.orders
                        .get_mut(&event.order_ref.unwrap())
                        .ok_or(EconError::NotFound {
                            what: "order for time evidence",
                        })?;
                if !Self::install_fill_time(&mut order, &report)? {
                    return Err(EconError::Conflict {
                        what: "duplicate timestamp evidence",
                    });
                }
                if spot {
                    if let Some(fill) = report.native_trade_id.as_deref().and_then(|id| order.has_fill(id)) {
                        self.posted_spot.observe(&order, fill);
                    }
                }
                self.installed_reports.insert(report.report_digest());
            }
            Some("FILL_CONFLICT_RESOLVED") => {
                let conflict = Digest::parse_hex(p.str_field("conflict")?)?;
                let verification = Digest::parse_hex(p.str_field("verification")?)?;
                self.verify_fill_resolution(
                    conflict,
                    p.get("confirmation").ok_or(EconError::NotFound {
                        what: "external fill confirmation",
                    })?,
                    verification,
                )?;
                self.account_observations.conflicts.remove(&conflict);
            }
            Some("FILL_CONFLICT") => {
                let order = event.order_ref.as_ref().map(|id| Json::str(id.hex())).unwrap_or(Json::Null);
                if p.get("order") != Some(&order) || event.fill_ref.is_none()
                    || field(p, "fill").map(Digest::parse_hex).transpose()? != event.fill_ref
                    || self
                        .account_observations
                        .conflicts
                        .insert(Digest::of_json(p), p.clone())
                        .is_some()
                {
                    return Err(EconError::Conflict {
                        what: "replayed fill conflict identity",
                    });
                }
            }
            Some("ACCOUNT_SETTLEMENT") => {
                let row = p.get("settlement").ok_or(EconError::NotFound {
                    what: "account settlement",
                })?;
                if !self.post_account_settlement(row)? {
                    return Err(EconError::Conflict {
                        what: "duplicate account settlement sequence",
                    });
                }
            }
            Some("USD_M_FUNDING_WINDOW") => {
                self.apply_usdm_funding_window(p, event.sequence)?;
            }
            Some("ACCOUNT_DIFFERENCES") => {
                if let Some(witness) = p.get("witness").filter(|w| w.get("paper_first_fees").is_some()) {
                    self.verify_recorded_paper_fees(witness)?;
                }
                self.account_observations.last_witness = Some(
                    p.get("witness")
                        .ok_or(EconError::NotFound {
                            what: "account witness",
                        })?
                        .clone(),
                );
                self.account_observations.differences = rows(p, "differences")?
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| EconError::InvalidJson("account difference".into()))
                    })
                    .collect::<Result<_>>()?;
            }
            _ => return Ok(false),
        }
        self.financial_revision += 1;
        Ok(true)
    }
}

// A witness is supplied by a trusted, account-bound adapter. It contains settled cash
// facts and the venue's independent balances at a single covered cutoff.
impl EconomicCore {
    pub fn usdm_funding_window(&self, now_ms: u64) -> Option<(u64, u64)> {
        const OVERLAP_MS: u64 = 48 * 60 * 60 * 1_000;
        const RETENTION_MS: u64 = 85 * 24 * 60 * 60 * 1_000;
        let origin = self.account_observations.usdm_origin_ms?;
        let through = self.account_observations.usdm_through_ms.unwrap_or(origin);
        let start = through.saturating_sub(OVERLAP_MS).max(origin);
        (now_ms > through && now_ms - start < RETENTION_MS).then_some((start, now_ms))
    }

    /// The native owner supplies authenticated exchange facts. Wallet balances only
    /// corroborate postings, and are never themselves posted as money movements.
    pub fn observe_usdm_funding_window(&mut self, expected_economic_sequence: u64, evidence: Json,
        logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        if expected_economic_sequence != self.usdm_funding_economic_sequence() || self.capital.pending_receipt().is_some() {
            return Err(EconError::Conflict { what: "USD-M funding observation crossed a financial change" });
        }
        let evidence = evidence
            .set("disposition", Json::str("USD_M_FUNDING_WINDOW"))
            .set("funding_coverage", Json::str("native-overlap/1"));
        self.apply_usdm_funding_window(&evidence, self.seq.checked_add(1).ok_or(EconError::Overflow("funding sequence"))?)?;
        self.issue_account_observation(evidence, None, None, logical, mono);
        Ok(())
    }

    pub fn usdm_profit_funding_ready(&self, durable: u64, now_ms: u64) -> bool {
        !self.has_unresolved_settlement()
            && self.account_observations.usdm_profit_proof.is_some_and(|(sequence, economic_sequence)|
            durable >= sequence && economic_sequence == self.usdm_funding_economic_sequence())
            && self.account_observations.usdm_through_ms.is_some_and(|through|
                now_ms >= through && now_ms - through <= 600_000)
    }

    fn verify_funding_overlap(&self, evidence: &Json, from: u64, through: u64) -> Result<()> {
        let invalid = || EconError::Conflict {
            what: "incomplete or ambiguous USD-M funding overlap",
        };
        let entries = rows(evidence, "rows")?;
        if entries.len() > 1000 {
            return Err(invalid());
        }
        let mut keys = BTreeSet::new();
        for row in entries {
            let id = row.str_field("id")?;
            let number = id.parse::<u64>().map_err(|_| invalid())?;
            if number == 0
                || id != number.to_string()
                || row
                    .get("strategy")
                    .is_some_and(|value| value.as_str().is_none())
                || !keys.insert(Self::settlement_key(row)?)
            {
                return Err(invalid());
            }
        }
        // Equal wallet totals can hide opposite payments on distinct books.
        // A wallet witness can post a payment before its first native poll.
        // Require all covered funding IDs regardless of which path booked
        // them first. The staging pass then compares their full terms.
        for (key, known) in &self.account_observations.settlements {
            if known.str_field("kind")? == "FUNDING"
                && (from..=through).contains(&(known.uint_field::<u64>("at_ns")? / 1_000_000))
                && !keys.contains(key)
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn apply_usdm_funding_window(&mut self, evidence: &Json, sequence: u64) -> Result<()> {
        let descriptor = &self.config.descriptor;
        let invalid = || EconError::Conflict { what: "USD-M funding window or owner cannot be verified" };
        let through = evidence.uint_field("through_ms")?;
        let from = evidence.uint_field("from_ms")?;
        if !self.is_perp() || !descriptor.mode.uses_native_venue()
            || self.usdm_funding_window(through) != Some((from, through))
            || evidence.str_field("account")? != descriptor.account.as_str()
            || evidence.str_field("instrument")? != descriptor.instrument.as_str()
            || evidence.str_field("asset")? != self.config.quote.as_str()
        { return Err(invalid()); }
        if !self.capital.grant().is_some_and(|grant| grant.account_liability == crate::capital::CapitalAccountLiability::FullUsdMWallet) {
            return Err(invalid());
        }
        // Old Journal rows predate continuity checks. New observations always
        // declare the rule and replay it before any staged cash can be published.
        match evidence.get("funding_coverage") {
            None => {}
            Some(version) if version.as_str() == Some("native-overlap/1") => {
                self.verify_funding_overlap(evidence, from, through)?;
            }
            _ => return Err(invalid()),
        }
        let mut owners = self.perp_owners.clone();
        if owners.is_empty() {
            let mut allocations = self.capital.allocations();
            let owner = allocations.next().ok_or_else(invalid)?.strategy.clone();
            if allocations.next().is_some() { return Err(invalid()); }
            owners.insert(descriptor.instrument.clone(),owner);
        }
        let quote = self.config.quote.clone();
        let mut staged = BTreeMap::new();
        for (s, book) in self.ledger.strategies() {
            if !owners.values().any(|v| v == s) { return Err(invalid()); }
            let total = self.account_observations.funding_totals.get(&Some(s.clone())).copied().unwrap_or_default();
            staged.insert(s.clone(), (book.assets.clone(), total));
        }
        if staged.is_empty() { return Err(invalid()); }
        let mut new = BTreeMap::new();
        let mut previous = None;
        let entries = rows(evidence, "rows")?;
        if entries.len() > 1000 { return Err(invalid()); }
        let wallet = Cash::parse(evidence.str_field("wallet")?)?;
        let venue_flat = evidence.bool_field("venue_flat")?;
        for row in entries {
            let at = row.uint_field::<u64>("at_ns")?;
            let ms = at / 1_000_000;
            let id = row.str_field("id")?.parse::<u64>().map_err(|_| invalid())?;
            if id == 0 || at % 1_000_000 != 0 || ms < from || ms > through
                || previous.is_some_and(|prior| (at, id) <= prior)
                || row.str_field("kind")? != "FUNDING"
                || !owners.contains_key(&InstrumentId::new(row.str_field("instrument")?)?)
                || row.str_field("asset")? != quote.as_str()
            { return Err(invalid()); }
            previous = Some((at, id));
            let owner = owners.get(&InstrumentId::new(row.str_field("instrument")?)?).ok_or_else(invalid)?.clone();
            if field(row, "strategy").is_some_and(|s| s != owner.as_str()) { return Err(invalid()); }
            let (assets,total) = staged.get_mut(&owner).ok_or_else(invalid)?;
            let row = row.clone().set("strategy", Json::str(owner.as_str()))
                .set("source", Json::str("binance-usdm-income"));
            let key = Self::settlement_key(&row)?;
            if let Some(old) = self.account_observations.settlements.get(&key) {
                let attributable = field(old, "strategy").map_or_else(||
                    self.account_observations.funding_owners.get(&key) == Some(&owner), |s| s == owner.as_str());
                if !attributable || !Self::same_settlement(&old.clone().set("strategy", Json::str(owner.as_str())), &row)? {
                    return Err(EconError::DuplicateConflict { key });
                }
                continue;
            }
            if new.contains_key(&key) { return Err(EconError::DuplicateConflict { key }); }
            let amount = Cash::parse(row.str_field("amount")?)?;
            *total = total.checked_add(amount)?;
            assets.apply_external_cash(&quote, amount)?;
            new.insert(key, row);
        }
        let mut expected = self.ledger.total(&quote)?.checked_add(self.perp.total_margin()?)?;
        for (s,(assets,_)) in &staged {
            let before = self.ledger.strategy(s).ok_or_else(invalid)?.assets.total(&quote)?;
            expected = expected.checked_add(assets.total(&quote)?.checked_sub(before)?)?;
        }
        let wallet_matches = expected == wallet;
        if !wallet_matches {
            return Err(EconError::Conflict { what: "signed USD-M wallet does not reconcile to the funding window" });
        }
        let proven = venue_flat && staged.iter().all(|(s,(a,_))| self.require_capital_book_clear(s,true).is_ok()
            && !a.has_settlement_due());
        let economic_sequence = if new.is_empty() { self.usdm_funding_economic_sequence() } else { sequence };
        for (owner,(assets,total)) in staged {
            self.ledger.strategy_mut(&owner)?.assets = assets;
            self.account_observations.funding_totals.insert(Some(owner),total);
        }
        self.account_observations.settlements.extend(new);
        self.account_observations.usdm_through_ms = Some(through);
        self.account_observations.usdm_economic_sequence = economic_sequence;
        self.account_observations.usdm_profit_proof = proven.then_some((sequence, economic_sequence));
        Ok(())
    }

    fn fee_owner_matches(row: &Json, order: &OrderEntry, venue_order_id: &str) -> bool {
        [
            ("strategy", order.strategy.as_str()),
            ("client_order_id", order.client_order_id.as_str()),
            ("venue_order_id", venue_order_id),
        ].iter().all(|(key, expected)| row.get(key).is_none_or(|v| v.as_str() == Some(*expected)))
    }

    fn enrich_pending_fee(
        &mut self,
        row: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        if row.str_field("kind")? != "TRADE_FEE" {
            return Ok(());
        }
        let instrument = InstrumentId::new(row.str_field("instrument")?)?;
        let key = self.observation_key(
            &self.scoped_fill_id(&instrument, row.str_field("native_trade_id")?),
        )?;
        let Some(original) = self.account_observations.unclaimed.get(&key) else {
            return Ok(());
        };
        // Enrichment changes suspense and may install the trade. Check the
        // native binding and settlement currency before either can happen.
        let Some(order) = field(original, "client_order_id")
            .and_then(|id| self.order_by_client_id(id)) else { return Ok(()) };
        let Some(native) = field(original, "venue_order_id") else { return Ok(()) };
        let asset = AssetId::new(row.str_field("asset")?)?;
        let supported = if order.product == Product::Spot {
            let base = self.instrument_base(&instrument);
            let policy = &self.config.descriptor.spot_fees;
            if self.ordinary_simulated_spot(order) && field(original, "gross_quote").is_some() {
                match policy {
                    SpotFeePolicy::Base => base == Some(&asset),
                    SpotFeePolicy::Quote => asset == self.config.quote,
                    SpotFeePolicy::Third { .. } => false,
                }
            } else {
                asset == self.config.quote || base == Some(&asset)
                    || matches!(policy, SpotFeePolicy::Third { asset: third, .. } if third == &asset)
            }
        } else {
            asset == self.config.quote
        };
        if field(original, "fee_asset").is_some()
            || order.instrument != instrument || order.venue_order_id.as_deref() != Some(native)
            || !Self::fee_owner_matches(row, order, native) || !supported
            || Cash::parse(row.str_field("amount")?)?.checked_neg()?
                != Cash::parse(original.str_field("fee")?)?
        {
            return Ok(());
        }
        let enriched = original
            .clone()
            .set("fee_asset", Json::str(row.str_field("asset")?))
            .set("source", Json::str("authenticated-account-fee"))
            .set("settlement_source", row.clone());
        self.observe_unclaimed(enriched, logical, mono)?;
        self.reconcile(&ObservedVenueState::default(), logical, mono)?;
        Ok(())
    }

    fn settlement_key(row: &Json) -> Result<String> {
        let id = row.str_field("id")?;
        if id.is_empty() {
            return Err(EconError::InvalidInput(
                "empty external settlement ID".into(),
            ));
        }
        Ok(Json::array(vec![Json::str(row.str_field("kind")?), Json::str(id)]).canonical_string())
    }

    fn same_settlement(a: &Json, b: &Json) -> Result<bool> {
        Ok([
            "kind",
            "id",
            "asset",
            "instrument",
            "native_trade_id",
            "client_order_id",
            "venue_order_id",
            "strategy",
        ]
        .iter()
        .all(|name| field(a, name) == field(b, name))
            && Cash::parse(a.str_field("amount")?)? == Cash::parse(b.str_field("amount")?)?
            && a.int_field("at_ns")? == b.int_field("at_ns")?)
    }

    fn confirms_settlement(old: &Json, row: &Json) -> Result<bool> {
        // The native reader derived a unique owner. An independent wallet
        // page may omit this internal label, never the payment itself.
        if old.str_field("kind") == Ok("FUNDING") && old.str_field("source") == Ok("binance-usdm-income")
            && field(old, "strategy").is_some() && row.get("strategy").is_none()
        {
            Self::same_settlement(old, &row.clone().set("strategy", Json::str(old.str_field("strategy")?)))
        } else {
            Self::same_settlement(old, row)
        }
    }

    fn funding_owner(&self, row: &Json, asset: &AssetId) -> Result<StrategyId> {
        let instrument = InstrumentId::new(row.str_field("instrument")?)?;
        if !self.is_perp() || asset != &self.config.quote || self.instrument_base(&instrument).is_none() {
            return Err(EconError::InvalidInput("funding outside configured margin account".into()));
        }
        let owner = if self.perp_owners.is_empty() {
            let mut books = self.ledger.strategies();
            books.next().filter(|_| books.next().is_none()).map(|(id, _)| id)
        } else {
            self.perp_owners.get(&instrument)
        };
        owner.filter(|id| field(row, "strategy").is_none_or(|s| s == id.as_str()))
            .cloned().ok_or(EconError::Conflict { what: "funding lacks a unique margin owner" })
    }

    // Validate a new wallet batch against copies of just the affected books.
    // No row is posted until every owner, amount and required total is known.
    // Journal replay still applies the original per-settlement accounting.
    fn validate_wallet_funding(&self, rows: &[&Json], published: &BTreeMap<AssetId, Cash>) -> Result<()> {
        let native = self.account_observations.usdm_origin_ms.is_some();
        let mut books = BTreeMap::new();
        let quote = &self.config.quote;
        for row in rows {
            let id = row.str_field("id")?;
            if native && (!id.parse::<u64>().is_ok_and(|n| n > 0 && id == n.to_string())
                || row.int_field("at_ns")? % 1_000_000 != 0)
            {
                return Err(EconError::Conflict { what: "noncanonical USD-M funding identity" });
            }
            let owner = self.funding_owner(row, &AssetId::new(row.str_field("asset")?)?)?;
            let book = self.ledger.strategy(&owner).ok_or(EconError::Conflict {
                what: "missing funding ledger",
            })?;
            let (assets, total) = books.entry(owner.clone()).or_insert_with(|| {
                let prior = self.account_observations.funding_totals.get(&Some(owner)).copied().unwrap_or_default();
                (book.assets.clone(), prior)
            });
            let amount = Cash::parse(row.str_field("amount")?)?;
            *total = total.checked_add(amount)?;
            assets.apply_external_cash(quote, amount)?;
        }
        if native {
            let mut expected = self.ledger.total(quote)?.checked_add(self.perp.total_margin()?)?;
            for (owner, (assets, _)) in books {
                let before = self.ledger.strategy(&owner).ok_or(EconError::Conflict {
                    what: "missing funding ledger",
                })?.assets.total(quote)?;
                expected = expected.checked_add(assets.total(quote)?.checked_sub(before)?)?;
            }
            if published.get(quote) != Some(&expected) {
                return Err(EconError::Conflict { what: "funding does not reconcile to the USD-M wallet" });
            }
        }
        Ok(())
    }

    fn post_account_settlement(&mut self, row: &Json) -> Result<bool> {
        let key = Self::settlement_key(row)?;
        if let Some(old) = self.account_observations.settlements.get(&key) {
            if Self::confirms_settlement(old, row)? {
                return Ok(false);
            }
            return Err(EconError::DuplicateConflict { key });
        }
        let asset = AssetId::new(row.str_field("asset")?)?;
        let amount = Cash::parse(row.str_field("amount")?)?;
        let _at = row.int_field("at_ns")?;
        match row.str_field("kind")? {
            "FUNDING" => {
                let strategy = self.funding_owner(row, &asset)?;
                let owner = Some(strategy.clone());
                let total = self.account_observations.funding_totals.get(&owner).copied().unwrap_or_default().checked_add(amount)?;
                self.ledger
                    .strategy_mut(&strategy)?
                    .assets
                    .apply_external_cash(&asset, amount)?;
                self.account_observations.funding_totals.insert(owner, total);
                if field(row, "strategy").is_none() {
                    self.account_observations.funding_owners.insert(key.clone(), strategy);
                }
            }
            "TRADE_FEE" => {
                if amount.is_positive() {
                    return Err(EconError::InvalidInput("positive fee debit".into()));
                }
                let instrument = InstrumentId::new(row.str_field("instrument")?)?;
                let native = row.str_field("native_trade_id")?;
                let composite = crate::ids::NativeFillKey {
                    venue: self.config.descriptor.venue.clone(),
                    account: self.config.descriptor.account.clone(),
                    instrument,
                    native_trade_id: native.into(),
                }
                .digest();
                if self.paper_fees.tracks(&composite) {
                    return Err(EconError::Conflict { what: "first PAPER fee requires its own report" });
                }
                let fee = amount.checked_neg()?;
                let expected = self
                    .fill_index
                    .get(&composite)
                    .and_then(|owner| self.orders.get(owner))
                    .and_then(|o| o.has_fill(native)
                        .filter(|f| Self::fee_owner_matches(row, o, &f.venue_order_id)))
                    .map(|f| (f.fee_asset.clone(), f.fee));
                if expected != Some((asset.clone(), fee)) {
                    return Err(EconError::Conflict {
                        what: "external fee missing or different from installed fill",
                    });
                }
                // This disclosure witnesses the fee already charged by FILL_APPLIED.
            }
            kind @ ("TRANSFER" | "ACCOUNT_FEE") => {
                if kind == "ACCOUNT_FEE"
                    && (amount.is_positive()
                        || row.get("native_trade_id").is_some()
                        || row.get("venue_order_id").is_some())
                {
                    return Err(EconError::InvalidInput(
                        "account fee must be a standalone settled debit".into(),
                    ));
                }
                let cost_count = self.account_observations.unattributed_cost_count
                    .checked_add(u64::from(kind == "ACCOUNT_FEE" && !amount.is_zero()))
                    .ok_or(EconError::Overflow("unattributed account cost count"))?;
                let old_due = self
                    .account_observations
                    .external_due
                    .get(&asset)
                    .copied()
                    .unwrap_or_default();
                let balance = self
                    .ledger
                    .unallocated(&asset)
                    .checked_sub(old_due)?
                    .checked_add(amount)?;
                let due = if balance.is_negative() {
                    balance.checked_neg()?
                } else {
                    Cash::ZERO
                };
                let suspense = self
                    .ledger
                    .suspense(&asset)
                    .checked_add(old_due)?
                    .checked_sub(due)?;
                let net=if kind=="TRANSFER" {
                    let (qty,count,last)=self.account_observations.transfers.get(&asset).copied().unwrap_or_default();
                    Some((qty.checked_add(amount)?,count.checked_add(1).ok_or(EconError::Overflow("transfer count"))?,last.max(_at)))
                }else{None};
                self.ledger
                    .install_unallocated(&asset, balance.max(Cash::ZERO))?;
                if let Some(net)=net {self.account_observations.transfers.insert(asset.clone(),net);}
                self.ledger
                    .commit_suspense(BTreeMap::from([(asset.clone(), suspense)]));
                self.account_observations.unattributed_cost_count = cost_count;
                if due.is_positive() {
                    self.account_observations.external_due.insert(asset, due);
                } else {
                    self.account_observations.external_due.remove(&asset);
                }
            }
            _ => return Err(EconError::Unsupported("unsettled or unknown account event")),
        }
        self.account_observations
            .settlements
            .insert(key, row.clone());
        Ok(true)
    }

    fn observe_wallet_row(&mut self, row: &Json, cutoff: i64, logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        if self.post_account_settlement(row)? {
            let payload = Json::object()
                .set("disposition", Json::str("ACCOUNT_SETTLEMENT"))
                .set("settlement", row.clone())
                .set("cutoff_ns", Json::int(cutoff))
                .set("account", Json::str(self.config.descriptor.account.as_str()));
            self.issue_account_observation(payload, None, None, logical, mono);
        }
        Ok(())
    }

    /// Compare the exchange wallet total (free plus locked) to accounted cash, including
    /// posted Perp collateral exactly once. A settled funding row is a cash posting; a
    /// market funding rate cannot enter through this interface.
    pub fn reconcile_account_witness(
        &mut self,
        witness: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Vec<String>> {
        if witness.get("paper_first_fees").is_some() {
            return Err(EconError::Conflict { what: "first fee page needs a controlled owner" });
        }
        self.reconcile_wallet(witness, logical, mono)
    }

    pub(super) fn reconcile_wallet(
        &mut self,
        witness: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Vec<String>> {
        let d = &self.config.descriptor;
        if witness.str_field("schema")? != "myrmeon-account-witness/1"
            || witness.str_field("risk_domain")? != d.risk_domain.as_str()
            || witness.str_field("venue")? != d.venue.as_str()
            || witness.str_field("account")? != d.account.as_str()
            || witness.str_field("product")? != d.product.as_str()
            || logical.timeline_id != self.timeline
        {
            return Err(EconError::Conflict {
                what: "account witness identity",
            });
        }
        let cutoff = witness.int_field("cutoff_ns")?;
        // An older snapshot cannot clear a later discrepancy or overwrite a confirmed cutoff.
        if self
            .account_observations
            .last_witness
            .as_ref()
            .is_some_and(|previous| previous.int_field("cutoff_ns").is_ok_and(|ns| ns > cutoff))
        {
            return Ok(vec![format!("stale account witness cutoff {cutoff}")]);
        }
        let coverage = witness.get("coverage").ok_or(EconError::NotFound {
            what: "account observation coverage",
        })?;
        let from = coverage.int_field("from_ns")?;
        let through = coverage.int_field("through_ns")?;
        if from < 0 || from > through || cutoff < 0 {
            return Err(EconError::InvalidInput(
                "invalid account witness range".into(),
            ));
        }
        let mut problems = Vec::new();
        if !coverage.bool_field("complete")? || through != cutoff || from != 0 {
            problems.push(format!(
                "incomplete account history [{from},{through}] for cutoff {cutoff}"
            ));
        }
        let balances = rows(witness, "balances")?;
        let settlements = rows(witness, "settlements")?;
        let positions = rows(witness, "positions")?;
        let mut published = BTreeMap::new();
        for row in balances {
            let asset = AssetId::new(row.str_field("asset")?)?;
            let free = Cash::parse(row.str_field("free")?)?;
            let locked = Cash::parse(row.str_field("locked")?)?;
            if free.is_negative()
                || locked.is_negative()
                || published.insert(asset, free.checked_add(locked)?).is_some()
            {
                return Err(EconError::InvalidInput(
                    "negative or duplicate venue balance".into(),
                ));
            }
        }
        let mut seen = BTreeMap::new();
        let mut rejected = BTreeSet::new();
        for row in settlements {
            let key = Self::settlement_key(row)?;
            let at = row.int_field("at_ns")?;
            if row.str_field("kind")? == "FUNDING"
                && row
                    .get("strategy")
                    .is_some_and(|value| value.as_str().is_none())
            {
                rejected.insert(key.clone());
                problems.push(format!("invalid funding owner for settlement {key}"));
            }
            if row.str_field("kind")? == "TRADE_FEE" {
                // Reject the entire key before deduplication. A malformed owner
                // must never compare equal to an omitted optional owner.
                if ["strategy", "client_order_id", "venue_order_id"].iter()
                    .any(|name| row.get(name).is_some_and(|value| value.as_str().is_none()))
                {
                    rejected.insert(key.clone());
                    problems.push(format!("invalid fee owner for settlement {key}"));
                }
                let instrument = InstrumentId::new(row.str_field("instrument")?)?;
                let native = row.str_field("native_trade_id")?;
                let fill = self.observation_key(&self.scoped_fill_id(&instrument, native))?;
                let pending = self.account_observations.unclaimed.get(&fill);
                let trade_time = pending.map(|fact| fact.int_field("at_ns")).transpose()?
                    .or_else(|| self.fill_index.get(&fill)
                        .and_then(|owner| self.orders.get(owner))
                        .and_then(|order| order.has_fill(native)).map(|f| f.at_ns));
                if trade_time.is_some_and(|time| time < from || time > through || time > cutoff) {
                    rejected.insert(key.clone());
                    problems.push(format!("trade outside covered cutoff for settlement {key}"));
                }
            }
            if at < from || at > through || at > cutoff {
                rejected.insert(key.clone());
                problems.push(format!("settlement {key} outside covered cutoff"));
            }
            if seen
                .insert(key.clone(), row)
                .map(|prior| Self::same_settlement(prior, row))
                .transpose()?
                .is_some_and(|same| !same)
            {
                rejected.insert(key.clone());
                problems.push(format!("conflicting settlement {key}"));
            }
        }
        // A complete account statement covers all previously booked funding,
        // including rows learned from native income. Replacing an offsetting
        // pair with new IDs must not credit and debit the books a second time.
        let mut funding_complete = from == 0 && through == cutoff && coverage.bool_field("complete")?;
        for (key, old) in &self.account_observations.settlements {
            let observed = seen.get(key).filter(|_| !rejected.contains(key));
            let missing = old.int_field("at_ns")? > cutoff || observed.is_none();
            if missing {
                problems.push(format!("previously confirmed settlement {key} outside witness history"));
            }
            if old.str_field("kind")? == "FUNDING" {
                funding_complete &= match observed {
                    Some(row) if !missing => Self::confirms_settlement(old, row)?,
                    _ => false,
                };
            }
        }
        if funding_complete && seen.iter().any(|(key, row)| {
            rejected.contains(key) && row.str_field("kind") == Ok("FUNDING")
        }) {
            funding_complete = false;
        }
        // Validate the whole page's identities first so a conflicting duplicate cannot
        // post whichever variant happened to occur first on the page.
        let mut confirmations = BTreeSet::new();
        let mut new_funding = Vec::new();
        for row in settlements {
            let key = Self::settlement_key(row)?;
            if rejected.contains(&key) || !confirmations.insert(key.clone()) {
                continue;
            }
            // An existing settlement ID can only be replayed or disputed.
            // Never let its replacement supply evidence for a different fill.
            if !self.account_observations.settlements.contains_key(&key) {
                if row.str_field("kind")? == "FUNDING" {
                    new_funding.push(row);
                    continue;
                }
                self.enrich_pending_fee(row, logical, mono)?;
            }
            if let Err(e) = self.observe_wallet_row(row, cutoff, logical, mono) {
                problems.push(format!("settlement {key}: {e}"));
            }
        }
        if funding_complete && !new_funding.is_empty() {
            match self.validate_wallet_funding(&new_funding, &published) {
                Ok(()) => {
                    for row in new_funding {
                        self.observe_wallet_row(row, cutoff, logical, mono)?;
                    }
                }
                Err(e) => problems.push(format!("funding batch: {e}")),
            }
        }
        let mut required = self.ledger.accounted_assets();
        required.extend(self.config.descriptor.settlement_assets.iter().cloned());
        required.extend(published.keys().cloned());
        for asset in required {
            let mut accounted = self.ledger.total(&asset)?;
            if self.is_perp() && asset == self.config.quote {
                accounted = accounted.checked_add(self.perp.total_margin()?)?;
            }
            match published.get(&asset) {
                Some(amount) if *amount == accounted => {}
                Some(amount) => problems.push(format!(
                    "{} external {}, accounted {}",
                    asset.as_str(),
                    amount,
                    accounted
                )),
                None => problems.push(format!("missing venue balance {}", asset.as_str())),
            }
        }
        let mut observed_positions = BTreeSet::new();
        for row in positions {
            let instrument = InstrumentId::new(row.str_field("instrument")?)?;
            let side = row.config_str("position_side")?.map(crate::perp::PositionSide::parse)
                .transpose()?.unwrap_or_default();
            let qty = Cash::parse(row.str_field("qty")?)?;
            let margin = Cash::parse(row.str_field("margin")?)?;
            if !self.is_perp()
                || self.instrument_base(&instrument).is_none()
                || margin.is_negative()
                || self.perp_hedge_mode != (side != crate::perp::PositionSide::Both)
                || side == crate::perp::PositionSide::Long && qty.is_negative()
                || side == crate::perp::PositionSide::Short && qty.is_positive()
                || !observed_positions.insert((instrument.clone(), side))
            {
                problems.push(format!(
                    "invalid observed margin position {}",
                    instrument.as_str()
                ));
                continue;
            }
            let (local_qty, local_margin) = self
                .perp
                .open_positions()
                .filter(|(_, p)| p.instrument == instrument && p.position_side == side)
                .try_fold((Cash::ZERO, Cash::ZERO), |(q, m), (_, p)| {
                    Ok::<_, EconError>((q.checked_add(p.qty)?, m.checked_add(p.margin)?))
                })?;
            if (local_qty, local_margin) != (qty, margin) {
                problems.push(format!("{} external position {qty}, margin {margin}; accounted {local_qty}, {local_margin}",instrument.as_str()));
            }
        }
        if self.is_perp() {
            use crate::perp::PositionSide;
            let required: &[PositionSide] = if self.perp_hedge_mode { &[PositionSide::Long, PositionSide::Short] } else { &[PositionSide::Both] };
            for i in std::iter::once(&self.config.descriptor.instrument).chain(self.additional_spot_bases.keys()) {
                for side in required {
                    if !observed_positions.contains(&(i.clone(), *side)) {
                        problems.push(format!("missing position/margin {} side {}", i.as_str(), side.as_str()));
                    }
                }
            }
        }
        for (asset, due) in &self.account_observations.external_due {
            problems.push(format!(
                "unallocated external debit {} {}",
                asset.as_str(),
                due
            ));
        }
        problems.sort();
        problems.dedup();
        if problems != self.account_observations.differences
            || self.account_observations.last_witness.as_ref() != Some(witness)
        {
            self.account_observations.differences = problems.clone();
            self.account_observations.last_witness = Some(witness.clone());
            let payload = Json::object()
                .set("disposition", Json::str("ACCOUNT_DIFFERENCES"))
                .set(
                    "differences",
                    Json::array(problems.iter().map(Json::str).collect()),
                )
                .set("witness", witness.clone());
            self.issue_account_observation(payload, None, None, logical, mono);
        }
        Ok(problems)
    }
}

impl EconomicCore {
    /// A finalized wallet delta can have only one possible owner. Even an
    /// unused or revoked grant requires explicit reconciliation thereafter.
    /// The caller must still prove a fresh, matched wallet observation.
    pub fn manual_cash_owner_is_unique(&self) -> bool {
        let mut books = self.ledger.strategies();
        let Some((owner, _)) = books.next() else { return false };
        self.config.descriptor.product == Product::PredictionClaim
            && owner.as_str() == crate::capital::DESK && books.next().is_none()
            && self.capital.grant().is_none()
            && self.capital.allocation_for_strategy(owner).is_none()
            && self.capital.contract(owner).is_none()
            && self.ledger.suspense(&self.config.quote).is_zero()
            && self.ledger.unallocated(&self.config.quote).is_zero()
            && self.account_observations.unattributed_cost_count() == 0
            && self.pending_installs.is_empty() && !self.orders.has_unknown()
            && !self.has_pending_prediction_redemptions()
            && !self.has_unresolved_settlement()
    }

    fn apply_personal_cash_cut(&mut self, row:&Json) -> Result<()> {
        let owner=StrategyId::new(crate::capital::DESK)?;
        let asset=self.config.quote.clone();
        let before=self.ledger.total(&asset)?;
        let after=Cash::parse(row.str_field("balance")?)?;
        let delta=after.checked_sub(before)?;
        if !self.manual_cash_owner_is_unique()
            || row.str_field("source")? != "personal-finalized-balance/1"
            || row.str_field("kind")? != "TRANSFER"
            || row.str_field("asset")? != asset.as_str()
            || row.str_field("wallet")?.is_empty()
            || row.uint_field::<u64>("block")?==0 || row.uint_field::<u64>("chain")?==0
            || row.str_field("block_hash")?.strip_prefix("0x").is_none_or(|hash|
                hash.len()!=64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            || row.str_field("id")? != format!("personal:{}:{}",row.uint_field::<u64>("chain")?,row.uint_field::<u64>("block")?)
            || delta.is_zero() || after.is_negative() || Cash::parse(row.str_field("amount")?)?!=delta
        { return Err(EconError::Conflict{what:"personal wallet cut mismatch"}); }
        let key=Self::settlement_key(row)?;
        if self.account_observations.settlements.values().any(|old| {
            old.str_field("source")==Ok("personal-finalized-balance/1") &&
            (old.str_field("wallet")!=row.str_field("wallet") || old.int_field("chain")!=row.int_field("chain")
                || old.int_field("block").ok()>=row.int_field("block").ok())
        }) {return Err(EconError::Conflict{what:"stale or mismatched personal balance cut"});}
        if self.account_observations.settlements.contains_key(&key) {
            return Err(EconError::DuplicateConflict{key});
        }
        let (sum,count,last)=self.account_observations.transfers.get(&asset).copied().unwrap_or_default();
        let totals=(sum.checked_add(delta)?,count.checked_add(1).ok_or(EconError::Overflow("personal movements"))?,last.max(row.int_field("at_ns")?));
        let revision=self.financial_revision.checked_add(1).ok_or(EconError::Overflow("personal revision"))?;
        let assets=&mut self.ledger.strategy_mut(&owner)?.assets;
        if delta.is_positive() {assets.credit_free(&asset,delta)?;}
        else {assets.debit_free(&asset,delta.checked_neg()?)?;}
        self.account_observations.transfers.insert(asset,totals);
        self.account_observations.settlements.insert(key,row.clone());
        self.financial_revision=revision;
        Ok(())
    }

    pub(super) fn replay_reconciliation(&mut self,event:&DomainEvent)->Result<()> {
        if event.order_ref.is_some() || event.fill_ref.is_some() || event.strategy_instance.is_some() {
            return Err(EconError::Conflict{what:"personal wallet event ownership"});
        }
        if event.payload.str_field("source") == Ok(prediction_redemption::REVERTED_FEE) {
            return self.replay_reverted_fee(&event.payload);
        }
        self.apply_personal_cash_cut(&event.payload)
    }

    pub fn observe_personal_cash(&mut self, balance:Cash, wallet:&str,chain:u64,block:u64,hash:&str,
        logical:&LogicalTime, mono:&MonoTime) ->Result<bool>{
        if self.is_stopped() || logical.timeline_id!=self.timeline {return Ok(false)}
        let asset=&self.config.quote;
        let delta=balance.checked_sub(self.ledger.total(asset)?)?;
        if delta.is_zero(){return Ok(false)}
        let row=Json::object().set("source",Json::str("personal-finalized-balance/1"))
            .set("kind",Json::str("TRANSFER")).set("asset",Json::str(asset.as_str()))
            .set("id",Json::str(format!("personal:{chain}:{block}")))
            .set("balance",Json::str(balance.to_canonical())).set("amount",Json::str(delta.to_canonical()))
            .set("at_ns",Json::int(logical.ticks_ns)).set("wallet",Json::str(wallet))
            .set("chain",Json::int(chain.try_into().map_err(|_|EconError::Overflow("chain"))?))
            .set("block",Json::int(block.try_into().map_err(|_|EconError::Overflow("block"))?))
            .set("block_hash",Json::str(hash));
        self.apply_personal_cash_cut(&row)?;
        self.next_sequence();
        let event=self.issue_event(DomainEventType::ReconciliationInstalled,row,None,None,None,None,logical,mono);
        self.emit(event);
        Ok(true)
    }
}
