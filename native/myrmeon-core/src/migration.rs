//! Offline comparison of private copies of a complete legacy stream.
//!
//! The caller must retain the source pins independently, validate the original
//! Journal envelopes and establish writer exclusion. This module has no I/O,
//! publication, lease or order API. Its result only selects a read-only copy.

mod closed;
pub use closed::{checked_closed_copy, rebuild_closed_copy, verify_closed_copy, CLOSED_COPY_LIMIT};

use crate::core::EconomicCore;
use crate::event::DomainEvent;
use crate::{Digest, EconError, Json, Result, CORE_STATE_SCHEMA};

/// Canonical JSON digests from the original reader and durable end of the stream.
/// The opening configuration includes the original fee, risk and identity terms.
/// Raw file hashes and any additional rules must remain pinned by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LegacyPins {
    pub opening: Digest,
    pub configuration: Digest,
    pub journal: Digest,
    pub checkpoint: Digest,
    pub end_sequence: u64,
    pub end_event: Digest,
    pub end_state: Digest,
}

/// Each digest commits to the scoped history **and** its high-water mark.
/// A verified empty history has its own digest. Absence of evidence is an error.
/// The boundary must cover STOP, the final producer barrier and drained Journal
/// for this copy. The core does not authenticate these external observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyFrontiers {
    pub boundary: Digest,
    pub drained_through: u64,
    pub worker: Digest,
    pub commands: Digest,
    pub authority: Digest,
    pub external_delivery: Digest,
    pub published_checkpoints: Digest,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Comparison {
    report: Json,
}

/// An absent file alone cannot prove that publication never occurred.
pub enum Publication<'a> {
    Unknown,
    VerifiedAbsent,
    Published(&'a Json),
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadOnlyPath {
    Original,
    PublishedCopy,
}

impl Comparison {
    /// Diagnostic record only. Its outer schema is deliberately unreadable as a
    /// writable checkpoint. It binds the existing compact image to its predecessor.
    pub fn report(&self) -> &Json {
        &self.report
    }

    /// Replay only the verified extension of this copy. A newer independently
    /// compared end is required. The caller still verifies the two STOP cuts,
    /// old publication and continuity of all non-economic evidence.
    pub fn forward_checkpoint(&self, current: &Self, journal: &Json) -> Result<Json> {
        let invalid = || EconError::Conflict {
            what: "FORWARD_REPAIR_REQUIRED: unverified Journal extension",
        };
        let events = journal.as_array().ok_or_else(invalid)?;
        let split = self.report.uint_field::<usize>("end_sequence")?;
        if split == 0
            || split >= events.len()
            || events.len() != current.report.uint_field::<usize>("end_sequence")?
            || self.report.get("opening") != current.report.get("opening")
            || self.report.get("configuration") != current.report.get("configuration")
            || Digest::of_json(journal).hex() != current.report.str_field("journal")?
            || Digest::of_json(&Json::array(events[..split].to_vec())).hex()
                != self.report.str_field("journal")?
        {
            return Err(invalid());
        }
        let mut advanced = read_checkpoint(self.report.get("image").ok_or_else(invalid)?)?;
        for row in &events[split..] {
            let event = DomainEvent::from_json(row)?;
            advanced = advanced.replay_owned_batch(std::slice::from_ref(&event))?;
        }
        let image = advanced.compact_recovery_image()?;
        if current.report.get("image") != Some(&image) {
            return Err(invalid());
        }
        Ok(image)
    }

    /// Repeat the comparison from fresh copies after interruption. Any unexplained
    /// advancement requires a capable reader and forward repair, even at equal cash.
    pub fn after_interruption(
        &self,
        current: &Self,
        publication: Publication<'_>,
    ) -> Result<ReadOnlyPath> {
        if self != current {
            return Err(EconError::Conflict {
                what: "FORWARD_REPAIR_REQUIRED: migration frontier changed",
            });
        }
        match publication {
            Publication::VerifiedAbsent => Ok(ReadOnlyPath::Original),
            Publication::Published(report) if report == &self.report => {
                Ok(ReadOnlyPath::PublishedCopy)
            }
            _ => Err(EconError::Conflict {
                what: "FORWARD_REPAIR_REQUIRED: migration publication unproven",
            }),
        }
    }
}

fn read_checkpoint(value: &Json) -> Result<EconomicCore> {
    let (core, canonical) = match value.str_field("schema")? {
        CORE_STATE_SCHEMA => {
            let core = EconomicCore::from_state_json(value)?;
            let canonical = core.to_state_json();
            (core, canonical)
        }
        schema @ ("myrmeon-economic-recovery-image/3" | "myrmeon-economic-recovery-image/4") => {
            let core = EconomicCore::from_recovery_image(value.clone())?;
            let canonical = if schema == "myrmeon-economic-recovery-image/3" {
                core.recovery_image()?
            } else {
                core.compact_recovery_image()?
            };
            (core, canonical)
        }
        _ => {
            return Err(EconError::Unsupported(
                "unknown migration checkpoint schema",
            ))
        }
    };
    if &canonical != value {
        return Err(EconError::Conflict {
            what: "lossy migration checkpoint decode",
        });
    }
    Ok(core)
}

/// Restrict the rehearsal to a nonempty, complete stream from a pinned opening.
/// Compare both sides of the split, including the admission and transport state
/// omitted from the economic digest. A plain legacy snapshot without enough
/// identity evidence must fail closed, even if its cash and positions agree.
pub fn compare_legacy_copy(
    pins: LegacyPins,
    frontiers: CopyFrontiers,
    opening: &Json,
    journal: &Json,
    checkpoint: &Json,
) -> Result<Comparison> {
    let events = journal.as_array().ok_or(EconError::NotFound {
        what: "migration Journal events",
    })?;
    if [
        frontiers.boundary,
        frontiers.worker,
        frontiers.commands,
        frontiers.authority,
        frontiers.external_delivery,
        frontiers.published_checkpoints,
    ]
    .contains(&Digest::ZERO)
        || events.is_empty()
        || frontiers.drained_through != pins.end_sequence
        || events.len() as u64 != pins.end_sequence
    {
        return Err(EconError::Conflict {
            what: "incomplete migration boundary",
        });
    }
    if Digest::of_json(opening) != pins.opening
        || Digest::of_json(journal) != pins.journal
        || Digest::of_json(checkpoint) != pins.checkpoint
        || opening.get("config").map(Digest::of_json) != Some(pins.configuration)
    {
        return Err(EconError::Conflict {
            what: "migration source differs from original pins",
        });
    }

    let mut full = read_checkpoint(opening)?;
    let mut suffix = read_checkpoint(checkpoint)?;
    if full.seq() != 0 || full.last_event_id().is_some() || suffix.seq() > pins.end_sequence {
        return Err(EconError::Conflict {
            what: "migration checkpoint outside original prefix",
        });
    }
    let split = suffix.seq();
    if split == 0 && full.recovery_image()? != suffix.recovery_image()? {
        return Err(EconError::Conflict {
            what: "migration opening checkpoint mismatch",
        });
    }
    for (index, row) in events.iter().enumerate() {
        for field in [
            "stream_epoch",
            "sequence",
            "auth_generation",
            "financial_revision",
        ] {
            row.uint_field::<u64>(field)?;
        }
        let event = DomainEvent::from_json(row)?;
        if &event.logical_time.timeline_id != full.timeline() {
            return Err(EconError::Conflict {
                what: "migration event outside opening timeline",
            });
        }
        if event.sequence != index as u64 + 1 || event.to_json() != *row {
            return Err(EconError::Conflict {
                what: "noncanonical migration event or sequence",
            });
        }
        full = full.replay_owned_batch(std::slice::from_ref(&event))?;
        if event.sequence == split && full.recovery_image()? != suffix.recovery_image()? {
            return Err(EconError::Conflict {
                what: "migration checkpoint disagrees with replay",
            });
        }
        if event.sequence > split {
            suffix = suffix.replay_owned_batch(std::slice::from_ref(&event))?;
        }
    }
    let exact = full.recovery_image()?;
    let compact = suffix.compact_recovery_image()?;
    if full.seq() != pins.end_sequence
        || full.last_event_id() != Some(pins.end_event)
        || full.semantic_digest() != pins.end_state
        || full.unproven_decision_origins() != 0
        || suffix.recovery_image()? != exact
        || read_checkpoint(&exact)?.recovery_image()? != exact
        || read_checkpoint(&compact)?.recovery_image()? != exact
    {
        return Err(EconError::Conflict {
            what: "migration replay or identity mismatch",
        });
    }
    let report = Json::object()
        .set(
            "schema",
            Json::str("myrmeon-read-only-migration-comparison/1"),
        )
        .set("opening", Json::str(pins.opening.hex()))
        .set("configuration", Json::str(pins.configuration.hex()))
        .set("journal", Json::str(pins.journal.hex()))
        .set("checkpoint", Json::str(pins.checkpoint.hex()))
        .set("end_sequence", Json::int(events.len() as i64))
        .set("end_event", Json::str(pins.end_event.hex()))
        .set("end_state", Json::str(pins.end_state.hex()))
        .set("boundary", Json::str(frontiers.boundary.hex()))
        .set("worker", Json::str(frontiers.worker.hex()))
        .set("commands", Json::str(frontiers.commands.hex()))
        .set("authority", Json::str(frontiers.authority.hex()))
        .set(
            "external_delivery",
            Json::str(frontiers.external_delivery.hex()),
        )
        .set(
            "published_checkpoints",
            Json::str(frontiers.published_checkpoints.hex()),
        )
        .set("image", compact);
    Ok(Comparison { report })
}
