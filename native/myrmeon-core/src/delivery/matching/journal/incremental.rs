//! Rebuild one verified Journal prefix using just the header and the sources
//! carried by its rows. Only an explicit new simulation can extend it.
use super::{bad, field, Digest, DomainEvent, Json, Result, Witness};
use crate::delivery::{ProgramPeer, ProgramStream};

struct History {
    run: ProgramStream,
}

impl History {
    fn step(mut self, source: &Json) -> Result<(Self, DomainEvent)> {
        self.run = self.run.advance(source.clone())?;
        let event = self.last()?;
        Ok((self, event))
    }

    fn last(&self) -> Result<DomainEvent> {
        self.run
            .recorded()?
            .last()
            .cloned()
            .ok_or(bad("missing recorded transition"))
    }

    fn restore(header: &Json, rows: &Json, witness: Witness) -> Result<Self> {
        let raw = rows.as_array().ok_or(bad("program Journal rows"))?;
        if raw.len() != witness.through
            || header.uint_field::<usize>("count")? > 128
            || Digest::of_json(rows) != witness.archive
        {
            return Err(bad("program Journal custody"));
        }
        let mut history = Self {
            run: ProgramStream::open(header, witness.input)?.record()?,
        };
        for original in raw {
            let source = field(field(original, "payload")?, "source")?;
            let (next, expected) = history.step(source)?;
            if original != &expected.to_json() {
                return Err(bad("program Journal reconstruction"));
            }
            history = next;
        }
        Ok(history)
    }
}

pub(super) fn inspect(header: &Json, rows: &Json, witness: Witness) -> Result<Json> {
    History::restore(header, rows, witness)?.run.report()
}

/// Return exactly one proposed transition. The caller must independently bind
/// the predecessor and supply the next synthetic book or clock.
pub fn simulate_next(
    header: &Json,
    rows: &Json,
    witness: Witness,
    source: &Json,
) -> Result<DomainEvent> {
    History::restore(header, rows, witness)?
        .step(source)
        .map(|(_, event)| event)
}

/// Verify the entire retained archive inline. Only the one new input goes
/// to a fresh Worker. No transition escapes a failed exchange or close.
pub fn simulate_next_with_worker<P: ProgramPeer>(
    header: &Json,
    rows: &Json,
    witness: Witness,
    source: &Json,
    start: impl FnOnce(&Json) -> Result<P>,
    finish: impl FnOnce(P) -> Result<()>,
) -> Result<DomainEvent> {
    let mut history = History::restore(header, rows, witness)?;
    history.run = history
        .run
        .attach_until(witness.through + 1, start)?
        .advance(source.clone())?
        .close(finish)?;
    history.last()
}
