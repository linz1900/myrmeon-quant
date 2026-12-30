//! Read-only candidate observations for a managed contract. A successful scan
//! says nothing about callback safety, checkpoint commit or permission to issue.

use super::{configured_core, install_opening_state, Digest, EconError, Json, Result, Runtime};
use crate::journal::prefix::replay::{self, Anchor, Pin};
use crate::recovery::{replay_durable_epochs, DurableEpoch, RecoveryAnchor, RecoveryConfig};
use myrmeon_core::{
    capital::{CapitalAction, CapitalCommand, CapitalOrderOwnership},
    event::DomainEventType,
};
use myrmeon_platform::pg::{PgConfig, PgConnection};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Observation {
    pub stream: String,
    pub source: RecoveryAnchor,
    pub payload_digest: Digest,
    pub event: Json,
}

// Installed only by a disposable test subprocess. Both hooks run on the
// real Service owner thread. No production process can select this peer.
pub(super) type Probe = Box<dyn Fn(&mut Runtime)>;
thread_local! {
    pub(super) static PEER: std::cell::RefCell<Option<crate::recovery::NativeRecoveryReport>> = const { std::cell::RefCell::new(None) };
    pub(super) static OBSERVER: std::cell::RefCell<Option<Probe>> = const { std::cell::RefCell::new(None) };
}

fn mismatch() -> EconError {
    EconError::Conflict {
        what: "PAUSED_ECONOMIC_SOURCE_MISMATCH",
    }
}

// A new, stopped owner can inherit the predecessor's exact last write.
// Its own epoch has no Journal row until it appends. Accept only the cut
// verified at startup, and only while Core and the outbox are still there.
pub(super) fn inherited_head(rt: &Runtime, pin: &Pin) -> bool {
    let epoch = rt.journal.epoch();
    pin.head.epoch > 0
        && pin.head.epoch.checked_add(1) == Some(epoch)
        && pin.anchor.position.epoch == pin.head.epoch
        && rt.restore.epoch == epoch
        && rt.restore.restore_complete
        && rt.economic_restore_complete
        && rt.stopped
        && rt.gateway.is_stopped()
        && rt.journal.session_id().is_some()
        && rt.core().stream_epoch() == epoch
        && rt.restore.durable_prefix == pin.head.sequence
        && rt.restore.durable_digest.as_deref() == Some(pin.head.event_id.hex().as_str())
        && rt.core().seq() == pin.head.sequence
        && rt.core().last_event_id() == Some(pin.head.event_id)
        && rt.journal.durable_prefix() == pin.head.sequence
        && rt.journal.durable_digest() == pin.head.event_id
}

/// The owner supplies a head from its authenticated Journal session. Verify the
/// rolling history and the previous full anchor from genesis in one read-only
/// transaction. Bound both the source material and the resulting IPC payload.
pub(super) fn read_batch(
    rt: &Runtime,
    pg_config: &PgConfig,
    owner: &CapitalOrderOwnership,
    generation: Digest,
    after: Anchor,
    authenticated_head: &Json,
) -> Result<(Vec<DurableEpoch>, Json)> {
    let stream = rt.journal.stream_id();
    let pin = Pin::from_journal(stream, authenticated_head)?;
    if pin.generation() != generation
        || authenticated_head.uint_field::<u64>("last_epoch")? != pin.head.epoch
        || (pin.head.epoch != rt.journal.epoch() && !inherited_head(rt, &pin))
    {
        return Err(mismatch());
    }
    let mut pg = PgConnection::connect(pg_config).map_err(|_| mismatch())?;
    pg.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .map_err(|_| mismatch())?;
    let mut epochs: Vec<DurableEpoch> = Vec::new();
    replay::visit(
        &mut pg,
        stream,
        pin.admission,
        Some(pin),
        None,
        Some(after),
        None,
        replay::Limits {
            events: 512,
            canonical_bytes: 2 << 20,
            private_publisher: false,
        },
        |events| {
            let head = events.last().ok_or_else(mismatch)?;
            if epochs.last().is_none_or(|e| e.epoch != head.stream_epoch) {
                epochs.push(DurableEpoch {
                    epoch: head.stream_epoch,
                    durable_prefix: 0,
                    durable_digest: Digest::ZERO,
                    events: Vec::new(),
                });
            }
            let epoch = epochs.last_mut().ok_or_else(mismatch)?;
            epoch.durable_prefix = head.sequence;
            epoch.durable_digest = head.event_id;
            epoch.events.extend(events);
            Ok(())
        },
    )?;
    pg.simple_query("COMMIT").map_err(|_| mismatch())?;
    let rows = scan(rt, &epochs, owner, after.position, pin.anchor.position)?;
    if rows.len() > 64 {
        return Err(mismatch());
    }
    let observations = rows
        .into_iter()
        .map(|row| {
            Json::object()
                .set("epoch", Json::int(row.source.epoch as i64))
                .set("sequence", Json::int(row.source.sequence as i64))
                .set("event_id", Json::str(row.source.event_id.hex()))
                .set("payload_digest", Json::str(row.payload_digest.hex()))
                .set("event", row.event)
        })
        .collect();
    let batch = Json::object()
        .set("schema", Json::str("myrmeon-paused-economic-batch/1"))
        .set("stream_id", Json::str(stream))
        .set("history_generation", Json::str(generation.hex()))
        .set("owner", owner.to_json())
        .set("after", after.to_json())
        .set("through", pin.anchor.to_json())
        .set("observations", Json::array(observations));
    if batch.canonical_bytes().len() > 256 << 10 {
        return Err(mismatch());
    }
    Ok((epochs, batch))
}

/// The caller supplies the entire Journal read from the opening through D.
/// Check every event before filtering, including unrelated orders. A verified
/// observation is a candidate for a future state update, never a cursor ACK.
pub(super) fn scan(
    rt: &Runtime,
    epochs: &[DurableEpoch],
    owner: &CapitalOrderOwnership,
    after: RecoveryAnchor,
    through: RecoveryAnchor,
) -> Result<Vec<Observation>> {
    let stream = RecoveryConfig::stream_id_for_risk_domain(&rt.config.risk_domain);
    if rt.journal.stream_id() != stream
        || rt.journal.durable_prefix() != through.sequence
        || rt.journal.durable_digest() != through.event_id
        || rt.core().seq() != through.sequence
        || rt.core().last_event_id() != Some(through.event_id)
        || rt.core().stream_epoch() != rt.journal.epoch()
        || after.sequence == 0
        || after.sequence > through.sequence
    {
        return Err(mismatch());
    }
    let mut last = RecoveryAnchor {
        epoch: 0,
        sequence: 0,
        event_id: Digest::ZERO,
    };
    let mut previous_epoch = 0;
    let mut anchored = false;
    for epoch in epochs {
        if epoch.epoch <= previous_epoch || epoch.epoch > rt.journal.epoch() {
            return Err(mismatch());
        }
        previous_epoch = epoch.epoch;
        for event in &epoch.events {
            last = RecoveryAnchor {
                epoch: event.stream_epoch,
                sequence: event.sequence,
                event_id: event.event_id,
            };
            anchored |= last == after;
        }
        if (epoch.durable_prefix, epoch.durable_digest) != (last.sequence, last.event_id) {
            return Err(mismatch());
        }
    }
    if !anchored || last != through {
        return Err(mismatch());
    }
    let mut replay = configured_core(&rt.config, &rt.timeline)?;
    install_opening_state(&rt.config, &mut replay)?;
    replay_durable_epochs(epochs, &mut replay)?;
    // A restored runtime can have entered a fresh epoch without issuing an event.
    replay.set_stream_epoch(rt.journal.epoch());
    if replay.semantic_digest() != rt.core().semantic_digest() {
        return Err(mismatch());
    }
    let capital = replay.capital();
    let contract = capital
        .confirmed_contract(&owner.strategy)
        .ok_or_else(mismatch)?;
    if contract.generation != owner.generation
        || contract.contract_id != owner.contract_id
        || contract.execution_id != owner.execution_id
        || contract.allocation_id != owner.allocation_id
        || capital.confirmed_grant().map(|g| &g.grant) != Some(&owner.grant)
    {
        return Err(mismatch());
    }

    let mut activated = false;
    let mut result = Vec::new();
    for event in epochs.iter().flat_map(|epoch| &epoch.events) {
        if event.sequence <= after.sequence {
            if event.event_type == DomainEventType::CapitalManagementInstalled {
                if let Some(command) = event
                    .payload
                    .get("command")
                    .filter(|c| c.get("contract").is_some())
                {
                    if let CapitalAction::ActivateContract {
                        grant,
                        contract: original,
                    } = CapitalCommand::from_json(command)?.action
                    {
                        activated |= grant == owner.grant && original == *contract;
                    }
                }
            }
            continue;
        }
        let Some(id) = event.order_ref else { continue };
        let Some(order) = replay.order(&id) else {
            return Err(mismatch());
        };
        if order.strategy != owner.strategy
            && event.strategy_instance.as_ref() != Some(&owner.strategy)
        {
            continue;
        }
        if event.strategy_instance.as_ref() != Some(&order.strategy) {
            return Err(mismatch());
        }
        let Some(row) = crate::python_worker::observation(event) else {
            continue;
        };
        let binding = capital.order_owner(&id).ok_or_else(mismatch)?;
        if binding != owner {
            // A retained order may fill after its original contract ended.
            continue;
        }
        if event.event_type == DomainEventType::FillApplied {
            let report = event.payload.get("report").ok_or_else(mismatch)?;
            let fill = order
                .has_fill(report.str_field("native_trade_id")?)
                .ok_or_else(mismatch)?;
            if order.venue_order_id.as_deref() != Some(report.str_field("venue_order_id")?)
                || fill.venue_order_id != report.str_field("venue_order_id")?
                || order.client_order_id.as_str() != report.str_field("client_order_id")?
            {
                return Err(mismatch());
            }
        }
        result.push(Observation {
            stream: stream.clone(),
            source: RecoveryAnchor {
                epoch: event.stream_epoch,
                sequence: event.sequence,
                event_id: event.event_id,
            },
            payload_digest: event.payload_digest,
            event: row,
        });
    }
    if !activated {
        return Err(mismatch());
    }
    Ok(result)
}
