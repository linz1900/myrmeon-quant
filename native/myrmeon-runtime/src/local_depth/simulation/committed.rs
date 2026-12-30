//! Reconstruct a bounded, synthetic ordinary cash prefix from an independent
//! Journal and placement captures. There is no sender or database writer.
//! Only the existing single-epoch experiment is supported. A different writer
//! epoch needs a separately proved contract and must never be renumbered.
use super::*;
use crate::local_depth::placement::{classify, Origin};
use crate::recovery::{replay_durable_epochs, DurableEpoch};
use myrmeon_core::event::DomainEventType;

mod inspect;
pub use inspect::{inspect_cut, review_cut};

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct Placement {
    /// Retained by the simulator at the original handoff, before local ACK.
    pub commitment: Digest,
    pub order: ApprovedOrderRef,
    pub reports: Vec<VenueReport>,
    /// The separately observed ordered history after the initial ACK.
    pub observed: Vec<VenueReport>,
}

impl Placement {
    pub(super) fn verify(
        &self,
        core: &EconomicCore,
        terms: &SpotTerms,
        order: &ApprovedOrderRef,
        reports: &[VenueReport],
    ) -> Result<()> {
        if &self.order != order
            || self.reports != reports
            || classify(
                Some(self.commitment),
                core,
                terms,
                order,
                reports,
                &self.observed,
            ) != Origin::Matched
        {
            return Err(mismatch("disputed local placement"));
        }
        Ok(())
    }

    fn response(&self) -> Result<Json> {
        if self.reports.len() > myrmeon_core::event::MAX_CUT_DEPTH + 2
            || self.observed.len().checked_add(1) != Some(self.reports.len())
        {
            return Err(mismatch("invalid local placement history length"));
        }
        Ok(Json::object().set("order", self.order.to_json()).set(
            "reports",
            Json::array(self.reports.iter().map(VenueReport::to_json).collect()),
        ))
    }
}

pub struct Evidence<'a> {
    /// Pin of the original canonical input, retained outside the lost process.
    pub request: Digest,
    /// Number of source rows, distinct from the economic and receipt cursors.
    pub through: usize,
    /// Independent pin of the ordered, canonical array of all durable events.
    pub journal: Digest,
    pub placements: &'a [Placement],
    /// One original witness over this exact tuple. Individual pins from two
    /// valid runs with the same visible prefix are not interchangeable.
    pub binding: Digest,
}

/// Capture in the independent owner when it establishes the original cut.
/// A reader must never manufacture this binding from untrusted components.
pub fn bind(
    request: Digest,
    through: usize,
    journal: Digest,
    placements: &[Digest],
) -> Result<Digest> {
    if through == 0 || through > MAX_ROWS || placements.len() > MAX_DECISIONS {
        return Err(mismatch("local committed frontier bounds"));
    }
    Ok(Digest::of_json(
        &Json::object()
            .set("schema", Json::str("local-committed-input/1"))
            .set("request", Json::str(request.hex()))
            .set("through", Json::int(through as i64))
            .set("journal", Json::str(journal.hex()))
            .set(
                "placements",
                Json::array(placements.iter().map(|pin| Json::str(pin.hex())).collect()),
            ),
    ))
}

/// A proposed receipt tail is diagnostic. It is never a continuation report.
/// An owner must recheck the durable head before any separate commit. Only a
/// new read of a completely committed prefix can return a settled report.
#[derive(Debug)]
pub enum Audit {
    Settled(Json),
    ReceiptTail {
        after: u64,
        last_event: Digest,
        events: Vec<DomainEvent>,
    },
}

/// Verify an isolated single-writer prefix with independently retained pins.
/// The caller must load the authoritative durable stream and obtain original
/// commitments independently. Passing a freshly hashed observation as its
/// own proof is not evidence of custody. A refusal cannot release any hold.
pub fn reconstruct(request: &Json, epochs: &[DurableEpoch], proof: &Evidence<'_>) -> Result<Audit> {
    let [epoch] = epochs else {
        return Err(mismatch("expected one local journal epoch"));
    };
    if !matches!(
        request.str_field("schema")?,
        "local-cash-run/3" | "local-signal-run/1"
    ) || request.canonical_bytes().len() > INPUT_LIMIT
        || Digest::of_json(request) != proof.request
        || proof.placements.len() > MAX_DECISIONS
        || epoch.epoch != 1
        || epoch.events.is_empty()
        || epoch.events.len() as u64 != epoch.durable_prefix
        || epoch.events.last().map(|e| e.event_id) != Some(epoch.durable_digest)
    {
        return Err(mismatch("unverified local contract or durable head"));
    }
    let pins = proof
        .placements
        .iter()
        .map(|p| p.commitment)
        .collect::<Vec<_>>();
    if bind(proof.request, proof.through, proof.journal, &pins)? != proof.binding {
        return Err(mismatch("unbound local experiment evidence"));
    }
    let original = Json::array(epoch.events.iter().map(DomainEvent::to_json).collect());
    if original.canonical_bytes().len() > REPORT_LIMIT
        || Digest::of_json(&original) != proof.journal
    {
        return Err(mismatch("unverified local journal bodies"));
    }
    let responses = proof
        .placements
        .iter()
        .map(Placement::response)
        .collect::<Result<Vec<_>>>()?;
    Contract::read(request, proof.request)?.open(|mut stage, mut source| {
        if !(1..=stage.total).contains(&proof.through) {
            return Err(mismatch("invalid source frontier"));
        }
        let mut replayed = stage.core.clone();
        replay_durable_epochs(epochs, &mut replayed)?;
        let clock = VirtualClock::new(stage.core.timeline().clone(), 0);
        let (_, posting) = stage.audit_history(
            &mut source,
            &clock,
            proof.through,
            original
                .as_array()
                .ok_or_else(|| mismatch("local events"))?,
            &responses,
            Some(proof.placements),
        )?;
        let end = epoch.events.len();
        if stage.responses != responses || stage.journal.get(..end) != Some(epoch.events.as_slice())
        {
            return Err(mismatch("local durable prefix or peer mismatch"));
        }
        let tail = &stage.journal[end..];
        if !tail.is_empty() {
            let posted = posting.ok_or_else(|| mismatch("no original placement"))?;
            // Only a boundary between complete venue reports of the last
            // admitted order can qualify. The final partial fill may still
            // have a confirmed cancellation outstanding.
            if posted.end != stage.journal.len()
                || end < posted.start
                || end >= posted.end
                || stage.journal[posted.start].event_type != DomainEventType::OrderAcknowledged
                || !tail.iter().all(|event| {
                    matches!(
                        event.event_type,
                        DomainEventType::OrderAcknowledged
                            | DomainEventType::FillApplied
                            | DomainEventType::OrderTerminal
                            | DomainEventType::ReservationReleased
                    )
                })
            {
                return Err(mismatch("not a supported committed receipt boundary"));
            }
            replayed = replayed.replay_owned_batch(tail)?;
        }
        if stage.core.recovery_image()? != replayed.recovery_image()? {
            return Err(mismatch("local history diverged from durable replay"));
        }
        let report = stage.report(0)?;
        if report.canonical_bytes().len() > REPORT_LIMIT {
            return Err(mismatch(
                "local committed result exceeds continuation limit",
            ));
        }
        if !tail.is_empty() {
            return Ok(Audit::ReceiptTail {
                after: epoch.durable_prefix,
                last_event: epoch.durable_digest,
                events: tail.to_vec(),
            });
        }
        Ok(Audit::Settled(report))
    })
}
