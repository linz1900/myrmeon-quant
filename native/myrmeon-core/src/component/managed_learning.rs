//! Experimental model adoption. Only components that own a model supply
//! this interface. Checkpoint scheduling is independent of model ownership.
use super::{CompiledPlan, EconError, Json, Result};

/// Installed managed Paper semantics. An existing checkpoint retains its decision identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedAdoptionProtocol {
    Legacy,
    OrderedV2,
    OrderedV3,
}

impl ManagedAdoptionProtocol {
    pub fn wire_name(self) -> Option<&'static str> {
        match self {
            Self::Legacy => None,
            Self::OrderedV2 => Some("ORDERED_AD_V2"),
            Self::OrderedV3 => Some("ORDERED_AD_V3"),
        }
    }
}

/// Managed training is opt-in. All durability and admission operations are
/// required so a new implementation cannot silently accept a confirmation.
pub trait ManagedLearning: Send {
    fn enable_managed_adoption_training(&mut self, ordered_window: bool);
    fn set_managed_adoption_protocol(&mut self, protocol: ManagedAdoptionProtocol);
    fn candidate_identities(&self) -> Json;
    fn discard_unadopted_candidate(&mut self);
    fn on_candidate_durable(&mut self, generation: u64, candidate_id: &str) -> bool;
    fn take_candidate_checkpoint_request(&mut self) -> bool;
    fn adoption_publication_needed(&self) -> bool;
    fn bind_adoption(&mut self, fact: &Json) -> Result<()>;
    fn adoption_blocks(&self, input_cursor: u64) -> bool;
    fn take_adoptions(&mut self) -> Json;
    fn pending_adoptions(&self) -> Json;
    fn adoption_state(&self) -> Option<Json>;
    fn confirm_adoption(
        &mut self,
        adoption_id: &str,
        confirmed_input_cursor: u64,
        checkpoint_generation: u64,
    ) -> Result<()>;
}

/// Flatten component hook output into a fact list. `Null` means "not an async
/// component"; an array is spliced in; any single object is appended as one fact.
fn collect_component_facts(value: Json, facts: &mut Vec<Json>) {
    match value {
        Json::Null => {}
        Json::Array(items) => facts.extend(items),
        other => facts.push(other),
    }
}

impl CompiledPlan {
    pub(crate) fn set_managed_adoption_protocol(&mut self, protocol: ManagedAdoptionProtocol) {
        for component in self
            .instances
            .values_mut()
            .filter_map(|c| c.managed_learning_mut())
        {
            component.set_managed_adoption_protocol(protocol);
        }
    }

    /// Candidate payload identities retained by async-learning components, for
    /// the Worker's committed-checkpoint ack.
    pub fn candidate_identities(&self) -> Json {
        let mut identities = Vec::new();
        for component in self.instances.values().filter_map(|c| c.managed_learning()) {
            collect_component_facts(component.candidate_identities(), &mut identities);
        }
        Json::array(identities)
    }

    pub fn discard_unadopted_candidates(&mut self) {
        for component in self
            .instances
            .values_mut()
            .filter_map(|c| c.managed_learning_mut())
        {
            component.discard_unadopted_candidate();
        }
    }

    /// Mark the exact candidate payload durable after the Worker observed its own
    /// committed checkpoint generation.
    pub fn on_candidate_durable(
        &mut self,
        instance: &str,
        generation: u64,
        candidate_id: &str,
    ) -> bool {
        self.instances
            .get_mut(instance)
            .and_then(|c| c.managed_learning_mut())
            .is_some_and(|component| component.on_candidate_durable(generation, candidate_id))
    }

    pub fn take_candidate_checkpoint_request(&mut self) -> bool {
        let mut requested = false;
        for component in self
            .instances
            .values_mut()
            .filter_map(|c| c.managed_learning_mut())
        {
            requested |= component.take_candidate_checkpoint_request();
        }
        requested
    }

    pub fn adoption_publication_needed(&self) -> bool {
        self.instances
            .values()
            .filter_map(|c| c.managed_learning())
            .any(|component| component.adoption_publication_needed())
    }

    pub fn bind_adoption(&mut self, instance: &str, fact: &Json) -> Result<()> {
        self.instances
            .get_mut(instance)
            .and_then(|c| c.managed_learning_mut())
            .ok_or(EconError::NotFound {
                what: "managed learning component",
            })?
            .bind_adoption(fact)
    }

    pub fn adoption_blocks(&self, input_cursor: u64) -> bool {
        self.instances
            .values()
            .filter_map(|c| c.managed_learning())
            .any(|component| component.adoption_blocks(input_cursor))
    }

    /// Adoption facts created at the current ordered boundary, handed out once for
    /// sealing into the Worker's private-state resume records.
    pub fn take_adoptions(&mut self) -> Json {
        let mut facts = Vec::new();
        for component in self
            .instances
            .values_mut()
            .filter_map(|c| c.managed_learning_mut())
        {
            collect_component_facts(component.take_adoptions(), &mut facts);
        }
        Json::array(facts)
    }

    /// Adoption facts recorded but not yet durably confirmed.
    pub fn pending_adoptions(&self) -> Json {
        let mut facts = Vec::new();
        for component in self.instances.values().filter_map(|c| c.managed_learning()) {
            collect_component_facts(component.pending_adoptions(), &mut facts);
        }
        Json::array(facts)
    }

    /// Persistent adoption/confirmation state per async-learning component.
    pub fn adoption_state(&self) -> Json {
        Json::Object(
            self.instances
                .iter()
                .filter_map(|(id, component)| {
                    component
                        .managed_learning()?
                        .adoption_state()
                        .map(|state| (id.clone(), state))
                })
                .collect(),
        )
    }

    /// Apply the numbered durable-verified confirmation boundary `D`.
    pub fn confirm_adoption(
        &mut self,
        instance: &str,
        adoption_id: &str,
        confirmed_input_cursor: u64,
        checkpoint_generation: u64,
    ) -> Result<()> {
        self.instances
            .get_mut(instance)
            .and_then(|c| c.managed_learning_mut())
            .ok_or(EconError::NotFound {
                what: "managed learning component",
            })?
            .confirm_adoption(adoption_id, confirmed_input_cursor, checkpoint_generation)
    }
}
