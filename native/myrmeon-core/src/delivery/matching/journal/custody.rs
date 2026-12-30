//! Reconciliation for a finite, fully covered synthetic venue. The trusted
//! receipt comes from the independent custodian, never from the PG reader.
//! A missing or conflicting statement blocks the entire common account.
use super::{bad, field, DomainEvent, Fold};
use crate::{Digest, EconError, Json, Result};

#[derive(Clone, Copy)]
pub struct Receipt {
    pub input: Digest,
    pub through: usize,
    pub epoch: u64,
    pub bundle: Digest,
}

/// Successful inspection confers no execution privilege. Only an explicit
/// simulation request can stage new inputs, never a replacement for old rows.
pub struct Reconciled<'a> {
    fold: Fold<'a>,
    epoch: u64,
    report: Json,
}

impl Reconciled<'_> {
    pub fn report(&self) -> &Json {
        &self.report
    }

    pub fn simulate(mut self, epoch: u64, end: usize) -> Result<Vec<DomainEvent>> {
        if !(self.epoch..=self.epoch + 1).contains(&epoch)
            || end <= self.fold.count
            || end > self.fold.source.len()
        {
            return Err(bad("invalid covered writer boundary"));
        }
        (self.fold.count..end)
            .map(|_| self.fold.step(epoch).map(|(event, _)| event))
            .collect()
    }
}

// Compare the complete native evidence for this closed model, including
// unfilled orders, fee amounts, each allocation and both pending legs.
// No matching by price, timestamp, account display name or similar size.
fn statement(doc: &Json, report: &Json) -> Result<Json> {
    let account = field(doc, "account")?;
    let mut proof = Json::object()
        .set("schema", Json::str("local-covered-statement/1"))
        .set("from", Json::int(1))
        .set("through", field(report, "through")?.clone())
        .set("coverage", Json::str("COMPLETE"));
    for key in ["venue", "wallet", "mode"] {
        proof = proof.set(key, field(account, key)?.clone());
    }
    for key in ["orders", "fills", "pending", "ledger", "sales"] {
        proof = proof.set(key, field(report, key)?.clone());
    }
    Ok(proof)
}

fn verify_archive<'a>(
    doc: &'a Json,
    original: Option<&Json>,
    receipt: Receipt,
) -> Result<(Reconciled<'a>, Vec<DomainEvent>)> {
    let Some(bundle) = original else {
        return Err(EconError::Conflict {
            what: "missing independent covered history",
        });
    };
    bundle.config_fields(
        "covered custody",
        &["schema", "input", "through", "events", "statement"],
    )?;
    if !(1..=128).contains(&receipt.through)
        || bundle.str_field("schema")? != "local-covered-custody/1"
        || bundle.str_field("input")? != receipt.input.hex()
        || bundle.int_field("through")? != receipt.through as i64
        || Digest::of_json(bundle) != receipt.bundle
    {
        return Err(EconError::Conflict {
            what: "unverified covered history boundary",
        });
    }
    let rows = bundle
        .config_array("events")?
        .filter(|r| r.len() == receipt.through)
        .ok_or(bad("covered history gap"))?;
    let mut fold = Fold::open(doc, receipt.input)?;
    let mut epoch = 0;
    let mut report = None;
    let mut verified = Vec::with_capacity(rows.len());
    for raw in rows {
        let event = DomainEvent::from_json(raw)?;
        if event.stream_epoch == 0
            || event.stream_epoch < epoch
            || event.stream_epoch > epoch + 1
            || &event.to_json() != raw
        {
            return Err(EconError::Conflict {
                what: "covered writer lineage",
            });
        }
        epoch = event.stream_epoch;
        let (expected, projection) = fold.step(epoch)?;
        if expected != event {
            return Err(EconError::Conflict {
                what: "covered transition differs from execution",
            });
        }
        verified.push(event);
        report = Some(projection);
    }
    let report = report.ok_or(bad("empty covered history"))?;
    if epoch != receipt.epoch || field(bundle, "statement")? != &statement(doc, &report)? {
        return Err(EconError::Conflict {
            what: "disputed covered statement",
        });
    }
    Ok((
        Reconciled {
            fold,
            epoch,
            report,
        },
        verified,
    ))
}

/// Report the original account only when all durable events agree.
pub fn reconcile<'a>(
    doc: &'a Json,
    committed: &[DomainEvent],
    original: Option<&Json>,
    receipt: Receipt,
) -> Result<Reconciled<'a>> {
    let (state, verified) = verify_archive(doc, original, receipt)?;
    if verified != committed {
        return Err(EconError::Conflict {
            what: "covered durable history mismatch",
        });
    }
    Ok(state)
}

/// Stage only a contiguous slice of original event envelopes. An interrupted
/// import is not a usable account. Even for an empty destination, verify every
/// retained generation and the terminal statement before returning row one.
/// The caller must separately fence the store and verify its physical head.
pub fn restore_batch(
    doc: &Json,
    committed: &[DomainEvent],
    original: Option<&Json>,
    receipt: Receipt,
    limit: usize,
) -> Result<Vec<DomainEvent>> {
    if !(1..=128).contains(&limit) {
        return Err(bad("invalid covered import size"));
    }
    let (_, verified) = verify_archive(doc, original, receipt)?;
    let Some(tail) = verified.strip_prefix(committed) else {
        return Err(EconError::Conflict {
            what: "covered import diverges from archive",
        });
    };
    let Some(first) = tail.first() else {
        return Ok(Vec::new());
    };
    Ok(tail
        .iter()
        .take(limit)
        .take_while(|row| row.stream_epoch == first.stream_epoch)
        .cloned()
        .collect())
}
