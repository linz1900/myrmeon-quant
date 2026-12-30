//! Compact economic recovery images store each proven identity once.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) const SCHEMA: &str = "myrmeon-economic-recovery-image/4";
pub(super) type TransportIdentities = BTreeMap<(String, u64), Option<Digest>>;

impl EconomicCore {
    /// Seal an exact projection of the economic state for an independently verified
    /// Journal anchor. Omitting derived indexes changes only the recovery encoding.
    pub fn compact_recovery_image(&self) -> Result<Json> {
        if self.client_range_pending() {
            return Err(EconError::Conflict { what: "client range readback required" });
        }
        if self.interval_registry.is_some(){return Err(EconError::Unsupported("controlled interval registration requires full Journal replay"));}
        if !self.outbox.is_empty() || self.pending_capital_receipt().is_some() {
            return Err(EconError::Conflict {
                what: "recovery image has uncommitted outbox",
            });
        }
        self.check_compact_identity_scope()?;
        let state = self.compact_state(self.to_state_json())?;
        let full_identity = self.decision_identity_state_json();
        let body = Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("state", state)
            .set("decision_identity", self.residual_decision_identity()?)
            .set(
                "decision_identity_digest",
                Json::str(Digest::of_json(&full_identity).hex()),
            )
            .set("transport_identity", self.compact_transport_identity());
        let seal = Digest::of_json(&body);
        Ok(body.set("image_digest", Json::str(seal.hex())))
    }

    pub(super) fn compact_state(&self, mut state: Json) -> Result<Json> {
        let Json::Object(fields) = &mut state else {
            return Err(EconError::InvalidJson(
                "compact economic state object required".into(),
            ));
        };
        fields.remove("transport_seen");
        if self.client_index == self.client_index_from_orders() {
            fields.remove("client_index");
        }
        if self.venue_index == self.venue_index_from_orders() {
            fields.remove("venue_index");
        }
        if self.fill_index == self.fill_index_from_orders()? {
            fields.remove("fill_index");
        }
        if self.writer_sequences == self.writer_sequences_from_transport() {
            fields.remove("writer_sequences");
        }
        Ok(state)
    }

    pub(super) fn from_compact_recovery_image(image: &Json) -> Result<Self> {
        image.config_fields(
            "compact economic image",
            &[
                "schema",
                "state",
                "decision_identity",
                "decision_identity_digest",
                "transport_identity",
            ],
        )?;
        let state = image.get("state").ok_or(EconError::NotFound {
            what: "compact economic recovery state",
        })?;
        let transport = image.get("transport_identity").ok_or(EconError::NotFound {
            what: "compact economic recovery transport identity",
        })?;
        let transport_rows = transport
            .as_array()
            .ok_or_else(|| EconError::InvalidJson("compact transport identity rows".into()))?;
        let mut identities = BTreeMap::new();
        for row in transport_rows {
            let key = (
                row.str_field("writer_id")?.to_string(),
                row.int_field("writer_sequence")? as u64,
            );
            let digest = match row.get("fact_digest") {
                Some(Json::Null) => None,
                Some(value) => Some(Digest::parse_hex(value.as_str().ok_or_else(|| {
                    EconError::InvalidJson("compact transport fact digest".into())
                })?)?),
                None => {
                    return Err(EconError::NotFound {
                        what: "compact transport fact digest",
                    })
                }
            };
            if identities.insert(key, digest).is_some() {
                return Err(EconError::Conflict {
                    what: "duplicate compact transport identity",
                });
            }
        }
        let mut core = Self::restore_state_json(state, Some(identities))?;
        if &core.compact_transport_identity() != transport {
            return Err(EconError::Conflict {
                what: "noncanonical compact transport identity",
            });
        }
        core.check_compact_identity_scope()?;
        let residual = image.get("decision_identity").ok_or(EconError::NotFound {
            what: "compact economic recovery decision identity",
        })?;
        core.merge_decision_identity_state(residual)?;
        if core.residual_decision_identity()? != *residual
            || Digest::of_json(&core.decision_identity_state_json())
                != Digest::parse_hex(image.str_field("decision_identity_digest")?)?
        {
            return Err(EconError::Conflict {
                what: "compact decision identity coverage mismatch",
            });
        }
        Ok(core)
    }

    fn compact_transport_identity(&self) -> Json {
        Json::array(
            self.transport_seen
                .iter()
                .map(|((writer, sequence), digest)| {
                    Json::object()
                        .set("writer_id", Json::str(writer))
                        .set("writer_sequence", Json::int(*sequence as i64))
                        .set(
                            "fact_digest",
                            digest.map_or(Json::Null, |digest| Json::str(digest.hex())),
                        )
                })
                .collect(),
        )
    }

    fn residual_decision_identity(&self) -> Result<Json> {
        let mut proven = BTreeSet::new();
        for (key, record) in &self.decisions {
            let Some(proposal) = &record.original_proposal else {
                continue;
            };
            let origin = decision_origin_digest(proposal);
            if self.decision_origins.get(&origin) != Some(key) {
                return Err(EconError::Conflict {
                    what: "compact decision origin differs from verified proposal",
                });
            }
            proven.insert(origin);
        }
        let origins = self
            .decision_origins
            .iter()
            .filter(|(origin, _)| !proven.contains(*origin))
            .map(|(origin, key)| {
                Json::object()
                    .set("origin", Json::str(origin.hex()))
                    .set("decision_key", Json::str(key.as_ref()))
            })
            .collect();
        Ok(Json::object()
            .set("schema", Json::str(DECISION_IDENTITY_SCHEMA))
            .set("origins", Json::array(origins)))
    }

    fn check_compact_identity_scope(&self) -> Result<()> {
        for (key, record) in &self.decisions {
            if record.receipt.decision_key != key.as_ref()
                || record.original_proposal.as_ref().is_some_and(|proposal| {
                    proposal.logical_run != self.config.logical_run
                        || proposal.trigger_key.mode != self.config.descriptor.mode
                })
                || record.receipt.order_refs.iter().any(|order| {
                    order.domain != self.config.descriptor.risk_domain
                        || order.mode != self.config.descriptor.mode
                        || order.product != self.config.descriptor.product
                })
            {
                return Err(EconError::Conflict {
                    what: "compact decision identity scope mismatch",
                });
            }
        }
        Ok(())
    }

    pub(super) fn client_index_from_orders(&self) -> BTreeMap<String, LogicalOrderId> {
        self.orders
            .values()
            .map(|order| (order.client_order_id.as_str().to_string(), order.id))
            .collect()
    }

    pub(super) fn venue_index_from_orders(&self) -> BTreeMap<String, LogicalOrderId> {
        self.orders
            .values()
            .filter_map(|order| {
                order
                    .venue_order_id
                    .as_ref()
                    .map(|id| (self.venue_order_key(&order.instrument, id), order.id))
            })
            .collect()
    }

    pub(super) fn writer_sequences_from_transport(&self) -> BTreeMap<String, u64> {
        // TransportIdentities is already ordered by (writer, sequence). Inserting
        // each key in turn leaves the highest observed sequence for each writer.
        self.transport_seen
            .keys()
            .map(|(writer, sequence)| (writer.clone(), *sequence))
            .collect()
    }
}
