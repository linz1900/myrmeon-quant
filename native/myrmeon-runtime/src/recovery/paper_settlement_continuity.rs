//! Extend an already proven settlement only over inert account checks.
//! The caller also replays every epoch and verifies the current statement.
use super::*;

fn account(epoch: &DurableEpoch) -> Option<&DomainEvent> {
    let row = epoch.events.last()?;
    (row.event_type == DomainEventType::RecoveryObserved
        && row.payload.str_field("disposition") == Ok("ACCOUNT_DIFFERENCES")
        && row.payload.get("differences")?.as_array()?.is_empty()
        && row.order_ref.is_none()
        && row.attempt_ref.is_none()
        && row.fill_ref.is_none()
        && row.strategy_instance.is_none()
        && row.event_id == epoch.durable_digest
        && row.sequence == epoch.durable_prefix
        && row.stream_epoch == epoch.epoch)
        .then_some(row)
}

fn advance(old: &Json, new: &Json) -> Option<()> {
    let cutoff = new.int_field("cutoff_ns").ok()?;
    if cutoff <= old.int_field("cutoff_ns").ok()? {
        return None;
    }
    let expected = old.clone().set("cutoff_ns", Json::int(cutoff)).set(
        "coverage",
        old.get("coverage")?
            .clone()
            .set("through_ns", Json::int(cutoff)),
    );
    (expected == *new).then_some(())
}

pub(in crate::recovery) fn for_resume<K: RecoveryKernel + ?Sized>(
    kernel: &K,
    epochs: &[DurableEpoch],
    current: Option<&Json>,
) -> Option<Json> {
    let mut end = epochs.len();
    while end > 2
        && epochs[end - 1].events.len() == 1
        && account(&epochs[end - 1]).is_some()
        && account(&epochs[end - 2]).is_some()
    {
        end -= 1;
    }
    let proof = kernel.paper_settlement_witness(&epochs[..end])?;
    let mut previous = account(&epochs[end.checked_sub(1)?])?;
    if proof.get("confirmed_fees").is_some() || proof.get("first_fees").is_some() {
        advance(previous.payload.get("witness")?, current?)?;
    }
    if end == epochs.len() {
        return Some(proof);
    }
    for epoch in &epochs[end..] {
        let next = account(epoch)?;
        if previous.stream_epoch.checked_add(1)? != next.stream_epoch
            || previous.sequence.checked_add(1)? != next.sequence
            || previous.auth_generation != next.auth_generation
        {
            return None;
        }
        advance(
            previous.payload.get("witness")?,
            next.payload.get("witness")?,
        )?;
        previous = next;
    }
    advance(previous.payload.get("witness")?, current?)?;
    let ends = epochs[..end]
        .iter()
        .rev()
        .take(2)
        .map(|e| {
            Json::object()
                .set("epoch", Json::int(e.epoch as i64))
                .set("sequence", Json::int(e.durable_prefix as i64))
                .set("event_id", Json::str(e.durable_digest.hex()))
        })
        .collect();
    Some(
        proof
            .set("settlement_ends", Json::array(ends))
            .set("quiet_epoch", Json::int(previous.stream_epoch as i64))
            .set("quiet_head", Json::str(previous.event_id.hex())),
    )
}
