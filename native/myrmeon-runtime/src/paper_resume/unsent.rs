//! Same-session callback evidence while the first positive write is pending.
//! Never restore this ephemeral proof across an owner change.
use super::*;
use myrmeon_core::event::{DomainEventType, TransportFact, TransportKind};
use myrmeon_core::ids::{LogicalOrderId, SendAttemptId};

fn mismatch() -> EconError {
    invalid("RESUME_CALLBACK_CHECKPOINT_CHANGED")
}

enum Step {
    Install(String),
    Transport,
    Release(SendAttemptId, String, u64),
}

pub(super) struct Guard {
    id: StrategyId,
    generation: u64,
    epoch: u64,
    memory: Json,
    profile: Option<Json>,
    decision: Option<String>,
    orders: BTreeMap<LogicalOrderId, Step>,
    waiting: std::collections::VecDeque<(u64, Digest)>,
    // The initial image and every subsequent numbered callback, in order.
    pins: BTreeMap<u64, (Digest, Option<Digest>)>,
    blocked: bool,
}

impl Guard {
    pub(super) fn start(m: &Manager, id: &StrategyId, pause: &Json, attempt: &Json, reply: &Json) -> Result<Option<Self>> {
        let Some(batch) = attempt.get("reviewed_events") else { return Ok(None); };
        let root = m.worker_state_root(id.as_str()).ok_or_else(mismatch)?;
        let (snapshot, program) = callback_file(id, pause, &root, reply.str_field("file_digest")?)?;
        let memory = object(&snapshot, "callback_memory")?.clone();
        let pin = Digest::of_json(&memory);
        if pin.hex() != batch.str_field("memory_digest")? { return Err(mismatch()); }
        Ok(Some(Self {
            id: id.clone(),
            generation: object(attempt, "request")?.uint_field("target_auth_generation")?,
            epoch: attempt.uint_field("epoch")?,
            profile: program.custom().ok_or_else(mismatch)?.paper_replay.clone(),
            memory, decision: None, orders: BTreeMap::new(), waiting: Default::default(),
            pins: BTreeMap::from([(pause.uint_field("input_cursor")?, (pin, None))]),
            blocked: false,
        }))
    }

    pub(super) fn accept(&mut self, receipt: &DecisionReceipt) {
        if !self.orders.is_empty() || !self.waiting.is_empty() || receipt.order_refs.is_empty()
            || receipt.disposition != Disposition::Accepted
        {
            self.blocked = true;
            return;
        }
        self.decision = Some(receipt.decision_key.clone());
        for order in &receipt.order_refs {
            if order.strategy_instance != self.id || order.auth_generation != self.generation
                || self.orders.insert(order.logical_order_id,
                    Step::Install(order.client_order_id.as_str().to_owned())).is_some()
            {
                self.blocked = true;
            }
        }
    }

    // The Service already applied these facts. Rebuild only the callback
    // projection from the exact Journal releases, in their original order.
    fn apply(&mut self, event: &DomainEvent, observation: &Json) -> Result<()> {
        let (cursor, pin) = self.waiting.pop_front().ok_or_else(mismatch)?;
        if pin != Digest::of_json(&event.to_json()) || event.auth_generation != self.generation
            || event.stream_epoch != self.epoch || event.strategy_instance.as_ref() != Some(&self.id)
            || self.pins.last_key_value().is_none_or(|(last, _)| *last >= cursor)
        {
            return Err(mismatch());
        }
        let id = event.order_ref.ok_or_else(mismatch)?;
        let step = self.orders.remove(&id).ok_or_else(mismatch)?;
        let body = &event.payload;
        match (step, event.event_type) {
            (Step::Install(client), DomainEventType::OrderInstalled) => {
                if field(body, "decision_key") != self.decision.as_deref()
                    || body.str_field("client_order_id")? != client
                    || body.str_field("order_id")? != id.hex() { return Err(mismatch()); }
                self.orders.insert(id, Step::Transport);
            }
            (Step::Transport, DomainEventType::TransportInstalled) => {
                let fact = TransportFact::from_json(body)?;
                if fact.kind != TransportKind::ProvenNotSent || fact.logical_order_id != id
                    || Some(fact.attempt_id) != event.attempt_ref { return Err(mismatch()); }
                self.orders.insert(id, Step::Release(fact.attempt_id, fact.writer_id, fact.writer_sequence));
            }
            (Step::Release(attempt, writer, sequence), DomainEventType::ReservationReleased) => {
                if event.attempt_ref != Some(attempt) || body.str_field("reason")? != "PROVEN_NOT_SENT"
                    || body.str_field("writer_id")? != writer || body.uint_field::<u64>("writer_sequence")? != sequence
                { return Err(mismatch()); }
            }
            _ => return Err(mismatch()),
        }
        self.memory = crate::worker::reviewed_events::advance(&self.memory, observation, self.profile.as_ref())?;
        self.pins.insert(cursor, (Digest::of_json(&self.memory), Some(Digest::of_json(observation))));
        Ok(())
    }

    fn verify(&self, digest: Digest, cursor: u64, from: u64, frames: &[Arc<[u8]>], key: &str) -> Result<()> {
        if self.blocked || self.decision.as_deref() != Some(key)
            || !self.orders.is_empty() || !self.waiting.is_empty()
            || self.pins.range(..=cursor).next_back().map(|(_, pin)| pin.0) != Some(digest)
            || self.pins.last_key_value().is_none_or(|(n, _)| *n > from.saturating_add(frames.len() as u64))
        { return Err(mismatch()); }
        for (offset, raw) in frames.iter().enumerate() {
            let at = from.checked_add(offset as u64 + 1).ok_or_else(mismatch)?;
            let frame = Json::parse(std::str::from_utf8(raw).map_err(|_| mismatch())?)?;
            let actual = (field(&frame, "type") == Some("STRATEGY_EVENT"))
                .then(|| object(&frame, "event").map(Digest::of_json)).transpose()?;
            if actual != self.pins.get(&at).and_then(|pin| pin.1)
                || frame.uint_field::<u64>("worker_input_cursor")? != at { return Err(mismatch()); }
        }
        Ok(())
    }
}

pub(in crate::service) fn assigned(rt: &mut Runtime, event: &DomainEvent) {
    let Some(review) = rt.lifecycle.as_mut().and_then(|m| m.first_order.as_mut()) else { return };
    let Some(guard) = review.callback.as_mut() else { return };
    if guard.blocked || event.strategy_instance.as_ref() != Some(&guard.id) { return; }
    if rt.worker_by_strategy.get(&guard.id) != Some(&review.owner)
        || guard.pins.len() + guard.waiting.len() >= DEFAULT_WORKER_HISTORY_FRAMES
    {
        guard.blocked = true;
    } else if let Some(cursor) = rt.sessions.get(&review.owner).and_then(history_head) {
        guard.waiting.push_back((cursor, Digest::of_json(&event.to_json())));
    } else { guard.blocked = true; }
}

pub(in crate::service) fn released(rt: &mut Runtime, events: &[DomainEvent]) {
    let Some(guard) = rt.lifecycle.as_mut().and_then(|m| m.first_order.as_mut())
        .and_then(|review| review.callback.as_mut()) else { return };
    if guard.blocked { return; }
    for event in events {
        if event.strategy_instance.as_ref() != Some(&guard.id) { continue; }
        let Some(observation) = crate::python_worker::observation(event) else { continue };
        if guard.apply(event, &observation).is_err() {
            guard.blocked = true;
            return;
        }
    }
}

pub(in crate::service::lifecycle) fn check(
    manager: &Manager, id: &StrategyId, private: &crate::recovery::PersistedStrategyState,
    cursor: u64, from: u64, frames: &[Arc<[u8]>], placement: Option<&str>,
) -> Result<()> {
    let guard = manager.first_order.as_ref().and_then(|review| review.callback.as_ref());
    if let (Some(key), Some(guard)) = (placement, guard) {
        if &guard.id != id { return Err(mismatch()); }
        let digest = Digest::of_json(object(&callback_snapshot(private)?, "callback_memory")?);
        guard.verify(digest, cursor, from, frames, key)
    } else {
        check_callback(manager, id.as_str(), private)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_unsent_callback_requires_exact_numbered_released_prefix() {
        let id = StrategyId::new("a").unwrap();
        let order = LogicalOrderId(Digest::of(b"order"));
        let memory = Json::object()
            .set("state", Json::str("settled"))
            .set("epoch", Json::int(1))
            .set("sequence", Json::int(24));
        let original = Digest::of_json(&memory);
        let mut guard = Guard {
            id: id.clone(), generation: 2, epoch: 2, memory, profile: None,
            decision: Some("accepted".into()),
            orders: BTreeMap::from([(order, Step::Install("client".into()))]),
            waiting: Default::default(),
            pins: BTreeMap::from([(17, (original, None))]),
            blocked: false,
        };
        let attempt = SendAttemptId::derive(order, 2, 0);
        let fact = TransportFact {
            writer_id: "writer".into(), writer_sequence: 1,
            attempt_id: attempt, logical_order_id: order,
            kind: TransportKind::ProvenNotSent, wire_digest: Digest::of(b"wire"),
            clock: MonoTime::new("boot", 1), causal_ref: None,
        };
        let installed = Json::object()
            .set("decision_key", Json::str("accepted"))
            .set("order_id", Json::str(order.hex()))
            .set("client_order_id", Json::str("client"));
        let released = Json::object()
            .set("reason", Json::str("PROVEN_NOT_SENT"))
            .set("writer_id", Json::str("writer"))
            .set("writer_sequence", Json::int(1));
        let mut frames: Vec<Arc<[u8]>> = Vec::new();
        for (kind, body, reference) in [
            (DomainEventType::OrderInstalled, installed, None),
            (DomainEventType::TransportInstalled, fact.to_json(), Some(attempt)),
            (DomainEventType::ReservationReleased, released, Some(attempt)),
        ] {
            let n = 30 + frames.len() as u64;
            let event = DomainEvent::issue(
                RiskDomainId::new("books").unwrap(), 2, n, kind, body,
                Some(order), reference, None, Some(id.clone()), LogicalRunId::new("recorded").unwrap(),
                2, n, Vec::new(), LogicalTime::new(TimelineId::new("t").unwrap(), n as i64),
                MonoTime::new("boot", n as i64), "observed",
            );
            let observation = crate::python_worker::observation(&event).unwrap();
            let cursor = 18 + frames.len() as u64;
            guard.waiting.push_back((cursor, Digest::of_json(&event.to_json())));
            frames.push(protocol::message("STRATEGY_EVENT")
                .set("event", observation.clone())
                .set("worker_input_cursor", Json::int(cursor as i64))
                .canonical_bytes().into());
            assert!(guard.verify(original, 17, 17, &frames, "accepted").is_err());
            guard.apply(&event, &observation).unwrap();
        }
        assert_eq!(guard.memory.str_field("state").unwrap(), "settled");
        assert_eq!(guard.memory.int_field("sequence").unwrap(), 32);
        let updated = Digest::of_json(&guard.memory);
        guard.verify(updated, 20, 17, &frames, "accepted").unwrap();
        guard.verify(updated, 20, 20, &[], "accepted").unwrap();
        guard.verify(original, 17, 17, &frames, "accepted").unwrap();
        assert!(guard.verify(original, 20, 17, &frames, "accepted").is_err());
        assert!(guard.verify(updated, 20, 17, &frames, "other").is_err());
        assert!(guard.verify(updated, 20, 17, &frames[..2], "accepted").is_err());
        frames.swap(1, 2);
        assert!(guard.verify(updated, 20, 17, &frames, "accepted").is_err());
    }
}
