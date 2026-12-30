//! Capture same-writer overlap while an explicitly paused Worker is absent.
//! An observation has no authority to advance a cursor or issue a command.
use super::*;
use crate::recovery::{overlap::Window, RecoveryAnchor};
use crate::worker::reviewed_events::{advance, observation};
use myrmeon_core::event::DomainEventType;

pub(in crate::service) struct Capture {
    owner: StrategyId,
    seal: String,
    missing: BTreeSet<String>,
    window: Window,
    released: Vec<DomainEvent>,
    after: RecoveryAnchor,
    selected: Option<RecoveryAnchor>,
    observed_through: u64,
    memory: Json,
    profile: Option<Json>,
    rows: Vec<Json>,
}

fn mismatch() -> EconError {
    invalid("PAUSED_EVENT_WINDOW_MISMATCH")
}

pub(in crate::service) fn arm(
    rt: &Runtime,
    pause: Option<&Json>,
    root: &Path,
    proof: &Json,
) -> Result<Option<Capture>> {
    let Some(pause) = pause.filter(|p| p.get("reviewed_events") == Some(&Json::Bool(true))) else {
        return Ok(None);
    };
    let order = object(pause, "pending_order")?;
    let orders = order
        .get("orders")
        .and_then(Json::as_array)
        .map_or(std::slice::from_ref(order), |rows| rows.as_slice());
    let mut missing = BTreeSet::new();
    for row in orders {
        missing.insert(row.str_field("order_ref")?.to_owned());
    }
    let after = RecoveryAnchor {
        epoch: pause.uint_field("service_epoch")?,
        sequence: pause.uint_field("durable_prefix")?,
        event_id: Digest::parse_hex(pause.str_field("durable_digest")?)?,
    };
    let owner = StrategyId::new(pause.str_field("strategy_id")?)?;
    let (snapshot, program) = resume::callback_source(&owner, pause, root, proof)?;
    let profile = program.custom().ok_or_else(mismatch)?.paper_replay.clone();
    Ok(Some(Capture {
        owner,
        memory: object(&snapshot, "callback_memory")?.clone(),
        profile,
        rows: Vec::new(),
        after,
        selected: None,
        observed_through: after.sequence,
        seal: pause.str_field("seal")?.to_owned(),
        missing,
        window: Window::new(
            rt.journal.stream_id(),
            rt.risk_domain.clone(),
            LogicalRunId::new(&rt.config.logical_run)?,
            after,
        )?,
        released: Vec::new(),
    }))
}

pub(in crate::service) fn install(m: &mut Manager, capture: Option<Capture>) {
    if capture.is_some() {
        m.event_window = capture;
    }
}

pub(in crate::service) fn observe(rt: &mut Runtime, events: &[DomainEvent]) {
    let Some(capture) = rt.lifecycle.as_mut().and_then(|m| m.event_window.as_mut()) else {
        return;
    };
    for event in events {
        if capture.window.observe(event).is_err() {
            break;
        }
        capture.observed_through = capture.observed_through.max(event.sequence);
    }
}

impl Capture {
    fn release(mut self, m: &mut Manager, events: &[DomainEvent]) -> Result<Option<Self>> {
        self.window.released_slice(self.released.len(), events)?;
        let last = events.last().ok_or_else(mismatch)?;
        let through = RecoveryAnchor {
            epoch: last.stream_epoch,
            sequence: last.sequence,
            event_id: last.event_id,
        };
        if self.selected.is_none() {
            self.window.select(through)?;
            self.selected = Some(through);
        }
        let selected = self.selected.ok_or_else(mismatch)?;
        for event in events {
            if event.strategy_instance.as_ref() != Some(&self.owner) {
                continue;
            }
            let Some(row) = observation(event) else { continue };
            let order = event.order_ref.ok_or_else(mismatch)?.hex();
            if !self.missing.contains(&order) {
                return Err(mismatch());
            }
            if event.event_type == DomainEventType::OrderTerminal {
                self.missing.remove(&order);
            }
            self.memory = advance(&self.memory, object(&row, "event")?, self.profile.as_ref())?;
            self.rows.push(row);
        }
        self.released.extend_from_slice(events);
        // A cursor here is a read-only projection. It grants no callback
        // delivery, execution permission, or authority to skip a ledger row.
        let receipt = Json::object()
            .set("schema", Json::str(WINDOW))
            .set("seal", Json::str(&self.seal))
            .set("after", Json::int(self.after.sequence as i64))
            .set("after_id", Json::str(self.after.event_id.hex()))
            .set("selected", Json::int(selected.sequence as i64))
            .set("through", Json::int(through.sequence as i64))
            .set("selected_id", Json::str(selected.event_id.hex()))
            .set("through_id", Json::str(through.event_id.hex()))
            .set("closed", Json::Bool(self.missing.is_empty()))
            .set("memory", self.memory.clone())
            .set("rows", Json::str(Digest::of_json(&Json::array(self.rows.clone())).hex()));
        // Sibling rows can be live before their own durable ACK. Retain
        // the window until all already observed rows have been compared.
        if !self.missing.is_empty() || through.sequence < self.observed_through {
            m.save(tagged(&m.store, "event_windows", &self.seal, receipt))?;
            return Ok(Some(self));
        }
        let closed = self.window.close_released(&self.released)?;
        if closed.selected != selected || closed.through != through || closed.after != self.after {
            return Err(mismatch());
        }
        m.save(tagged(&m.store, "event_windows", &self.seal, receipt))?;
        Ok(None)
    }
}

const WINDOW: &str = "myrmeon-paused-projection/1";

// A failure poisons only this observation. It never blocks economic posting.
// A missing receipt requires a complete verified replay as after a process loss.
pub(in crate::service) fn durable(rt: &mut Runtime, events: &[DomainEvent]) {
    if events.is_empty() {
        return;
    }
    let Some(m) = rt.lifecycle.as_mut() else {
        return;
    };
    let Some(capture) = m.event_window.take() else {
        return;
    };
    let seal = capture.seal.clone();
    match capture.release(m, events) {
        Ok(next) => m.event_window = next,
        Err(_) => {
            let _ = m.save(tagged(&m.store, "event_windows", &seal, Json::Null));
        }
    }
}

// Keep the callback cursor separate from input, accepted decisions and
// the complete account prefix. The latter can end on a sibling or a fee.
fn cursor(stream: &str, rows: &[Json]) -> Result<Json> {
    let row = rows.last().ok_or_else(mismatch)?;
    let event = object(row, "event")?;
    Ok(Json::object()
        .set("stream_id", Json::str(stream))
        .set("epoch", object(event, "epoch")?.clone())
        .set("sequence", object(event, "sequence")?.clone())
        .set("event_id", object(row, "event_id")?.clone())
        .set("payload_digest", object(row, "payload_digest")?.clone()))
}

// Compare the prefix observed by the original owner to independent Journal
// replay. Drain any new observations from that exact image, never by label
// or by comparing only the last event. An older complete receipt remains
// valid only for the whole suffix.
fn reconcile(
    pause: &Json,
    receipt: &Json,
    observed: &Json,
    batch: &Json,
    memory: &Json,
    profile: Option<&Json>,
) -> Result<()> {
    let start = pause.int_field("durable_prefix")?;
    let selected = receipt.int_field("selected")?;
    let through = receipt.int_field("through")?;
    if receipt.int_field("after")? != start || selected <= start || through < selected {
        return Err(mismatch());
    }
    for (seq, pin) in [(selected, "selected_id"), (through, "through_id")] {
        if observed.get(&seq.to_string()) != receipt.get(pin) || receipt.get(pin).is_none() {
            return Err(mismatch());
        }
    }
    let rows = object(batch, "rows")?.as_array().ok_or_else(mismatch)?;
    let mut count = 0;
    let mut previous = start;
    for row in rows {
        let seq = object(row, "event")?.int_field("sequence")?;
        if seq <= previous { return Err(mismatch()); }
        previous = seq;
        if seq <= through { count += 1; }
    }
    let (overlap, tail) = rows.split_at(count);
    if receipt.str_field("rows")? != Digest::of_json(&Json::array(overlap.to_vec())).hex() {
        return Err(mismatch());
    }
    if receipt.get("schema").is_none() {
        if !tail.is_empty() || receipt.get("memory").is_some() || receipt.get("closed").is_some() {
            return Err(mismatch());
        }
        return Ok(());
    }
    if receipt.str_field("schema")? != WINDOW
        || receipt.str_field("seal")? != pause.str_field("seal")?
        || receipt.str_field("after_id")? != pause.str_field("durable_digest")?
        || receipt.bool_field("closed")? != tail.is_empty()
    {
        return Err(mismatch());
    }
    let mut reconstructed = memory.clone();
    for row in overlap {
        reconstructed = advance(&reconstructed, object(row, "event")?, profile)?;
    }
    let mut drained = object(receipt, "memory")?.clone();
    if drained != reconstructed { return Err(mismatch()); }
    for row in tail {
        drained = advance(&drained, object(row, "event")?, profile)?;
    }
    if Digest::of_json(&drained).hex() != batch.str_field("memory_digest")? {
        return Err(mismatch());
    }
    Ok(())
}

pub(super) fn verify(
    rt: &Runtime,
    pause: &Json,
    batch: Json,
    snapshot: &Json,
    program: &Program,
) -> Result<Json> {
    let m = rt.lifecycle.as_ref().ok_or_else(mismatch)?;
    let key = pause.str_field("seal")?;
    let last = cursor(rt.journal.stream_id(), object(&batch, "rows")?.as_array().ok_or_else(mismatch)?)?;
    let batch = batch.set("economic_cursor", last);
    let Some(receipt) = m.store.get("event_windows").and_then(|w| w.get(key)) else {
        return Ok(batch);
    };
    let observed = rt.restore.diagnostics.as_ref()
        .and_then(|d| d.get("paper_window_events")).ok_or_else(mismatch)?;
    reconcile(pause, receipt, observed, &batch, object(snapshot, "callback_memory")?,
        program.custom().ok_or_else(mismatch)?.paper_replay.as_ref())?;
    Ok(batch.set("overlap", receipt.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation_row(sequence: i64, kind: &str) -> Json {
        let id = Digest::of(&sequence.to_le_bytes()).hex();
        let event = Json::object()
            .set("kind", Json::str(kind))
            .set("epoch", Json::int(if sequence > 15 { 2 } else { 1 }))
            .set("sequence", Json::int(sequence))
            .set("fill_ref", Json::str(&id));
        Json::object()
            .set("event_id", Json::str(&id))
            .set("payload_digest", Json::str(Digest::of_json(&event).hex()))
            .set("event", event)
    }

    #[test]
    fn paper_pause_projection_drains_only_the_new_tail_and_rejects_changes() {
        let memory = Json::object().set("state", Json::str(""))
            .set("epoch", Json::int(1)).set("sequence", Json::int(9));
        let pause = Json::object().set("seal", Json::str("pin"))
            .set("durable_prefix", Json::int(10)).set("durable_digest", Json::str("after"));
        // The sibling occupies two positions. The third fill is recovered
        // by the successor after a loss of the first Service.
        let rows = vec![
            observation_row(11, "FILL_APPLIED"), observation_row(14, "FILL_APPLIED"),
            observation_row(15, "ORDER_TERMINAL"), observation_row(16, "FILL_APPLIED"),
            observation_row(17, "ORDER_TERMINAL"),
        ];
        let observed = Json::object().set("11", rows[0].get("event_id").unwrap().clone())
            .set("15", rows[2].get("event_id").unwrap().clone())
            .set("17", rows[4].get("event_id").unwrap().clone());
        let apply = |rows: &[Json]| rows.iter().fold(memory.clone(), |state, row| {
            advance(&state, row.get("event").unwrap(), None).unwrap()
        });
        let last = apply(&rows);
        let batch = Json::object().set("rows", Json::array(rows.clone()))
            .set("memory_digest", Json::str(Digest::of_json(&last).hex()));
        let open = Json::object().set("schema", Json::str(WINDOW)).set("seal", Json::str("pin"))
            .set("after_id", Json::str("after")).set("after", Json::int(10))
            .set("selected", Json::int(11)).set("through", Json::int(15))
            .set("selected_id", observed.get("11").unwrap().clone())
            .set("through_id", observed.get("15").unwrap().clone())
            .set("closed", Json::Bool(false)).set("memory", apply(&rows[..3]))
            .set("rows", Json::str(Digest::of_json(&Json::array(rows[..3].to_vec())).hex()));
        let check = |receipt: &Json, batch: &Json| {
            reconcile(&pause, receipt, &observed, batch, &memory, None)
        };
        assert_eq!(last.str_field("state").unwrap().matches("FILL_APPLIED").count(), 3);
        assert_eq!(cursor("stream", &rows).unwrap().int_field("sequence"), Ok(17));
        for _ in 0..2 {
            check(&open, &batch).unwrap();
        }
        for (key, value) in [
            ("closed", Json::Bool(true)), ("after_id", Json::str("other")),
            ("seal", Json::str("changed")), ("through_id", Json::str("changed")),
            ("memory", last.clone()), ("rows", Json::str("changed")),
        ] {
            assert!(check(&open.clone().set(key, value), &batch).is_err(), "{key}");
        }
        let closed = open.clone().set("through", Json::int(17))
            .set("through_id", observed.get("17").unwrap().clone())
            .set("closed", Json::Bool(true)).set("memory", last)
            .set("rows", Json::str(Digest::of_json(&Json::array(rows.clone())).hex()));
        check(&closed, &batch).unwrap();
        let mut duplicate = rows.clone();
        duplicate.insert(3, rows[1].clone());
        assert!(check(&open, &batch.clone().set("rows", Json::array(duplicate))).is_err());
        let mut truncated = rows.clone();
        truncated.remove(3);
        assert!(check(&open, &batch.clone().set("rows", Json::array(truncated))).is_err());
        let mut changed = rows.clone();
        changed[0] = changed[0].clone().set("payload_digest", Json::str("changed"));
        assert!(check(&open, &batch.set("rows", Json::array(changed))).is_err());
    }
}
