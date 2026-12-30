//! Recover the gap between the existing exclusive PAPER lease rewrite and
//! the durable epoch rename. An intent never substitutes for replay or an ACK.
use super::{applies, checked_cut, identity, jsonutil, Digest, Json, Prefix, RestoreState, ServiceConfig, FIELD, OWNER};
use myrmeon_core::error::{EconError, Result};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

fn invalid() -> EconError {
    EconError::Conflict { what: "PAPER_CLIENT_LEASE_HANDOFF_UNVERIFIED" }
}

fn canonical(raw: &str) -> Result<Json> {
    let row = Json::parse(raw).map_err(|_| invalid())?;
    if row.canonical_bytes() != raw.as_bytes() {
        return Err(invalid());
    }
    Ok(row)
}

fn read(path: &Path) -> Result<Json> {
    canonical(&std::fs::read_to_string(path).map_err(|_| invalid())?)
}

fn pending(config: &ServiceConfig) -> Result<Option<Json>> {
    let path = config.status_file.with_extension("paper-handoff.json");
    path.try_exists().map_err(|_| invalid())?.then(|| read(&path)).transpose()
}

fn lease_value(lease: &mut File) -> Result<Json> {
    let mut raw = String::new();
    lease.rewind().and_then(|_| lease.read_to_string(&mut raw)).map_err(|_| invalid())?;
    canonical(&raw)
}

fn check_owner(owner: &Json, epoch: u64, stream: &str, boot: &str) -> Result<()> {
    let writer = owner.str_field("writer")?;
    if writer.trim().is_empty() || *owner != Json::object()
        .set("writer", Json::str(writer))
        .set("boot", Json::str(boot))
        .set("stream_id", Json::str(stream))
        .set("epoch", Json::int(epoch as i64))
    {
        return Err(invalid());
    }
    Ok(())
}

// Recreate both sides from the opening, old allocation pin, exact independently
// supplied Journal cut and the two canonical lease documents.
fn pair(
    config: &ServiceConfig, head: &Json, boot: &str,
    old: &Json, prior: &Json, next: &Json,
) -> Result<(Json, Json)> {
    let epoch = old.uint_field::<u64>("epoch")?;
    let successor = epoch.checked_add(1).filter(|&n| n <= i64::MAX as u64).ok_or_else(invalid)?;
    let stream = crate::recovery::RecoveryConfig::stream_id_for_risk_domain(&config.risk_domain);
    check_owner(prior, epoch, &stream, boot)?;
    check_owner(next, successor, &stream, boot)?;
    if prior.str_field("writer")? == next.str_field("writer")?
        || head.str_field("stream_id")? != stream
    {
        return Err(invalid());
    }
    let pin = identity(config)?.pin();
    let saved = old.get(FIELD).ok_or_else(invalid)?;
    if *old != config.epoch_record(epoch).set(OWNER, pin.clone()).set(FIELD, saved.clone()) {
        return Err(invalid());
    }
    let cut = Prefix {
        epoch: head.uint_field("last_epoch")?,
        durable: head.uint_field("durable_prefix")?,
        digest: Digest::parse_hex(head.str_field("durable_digest")?)?,
        range: None,
    };
    let cut = checked_cut(config.account_origin, epoch, Digest::of_json(prior), Some(saved), cut)
        .filter(|c| c.range.is_some()).ok_or_else(invalid)?;
    let after = config.epoch_record(successor)
        .set(OWNER, pin)
        .set(FIELD, cut.fenced(Digest::of_json(next)));
    let intent = Json::object()
        .set("schema", Json::str("myrmeon-paper-lease-handoff/1"))
        .set("prior_owner", prior.clone())
        .set("next_owner", next.clone())
        .set("prior_epoch", old.clone())
        .set("prior_digest", Json::str(Digest::of_json(old).hex()))
        .set("next_digest", Json::str(Digest::of_json(&after).hex()))
        .set("journal_epoch", Json::int(cut.epoch as i64))
        .set("durable_prefix", Json::int(cut.durable as i64))
        .set("durable_digest", Json::str(cut.digest.hex()));
    Ok((intent, after))
}

pub(in crate::service) struct Transition {
    pub(in crate::service) prior: Json,
    pub(in crate::service) next: Json,
    observed: Option<Json>,
    lease: Json,
    intent: Json,
    after: Json,
}

pub(in crate::service) fn inspect(
    config: &ServiceConfig, head: &Json, previous_epoch: u64, claimed: bool,
    previous: &str, proposed: &Json,
) -> Result<Option<Transition>> {
    if previous_epoch == 0 || !applies(config) {
        return Ok(None);
    }
    let old = jsonutil::load(&config.status_file.with_extension("epoch"))?;
    let observed = pending(config)?;
    // Preserve legacy starts with no registered range. A no-use fence can
    // participate only if it retains a previously confirmed allocation.
    if observed.is_none() && (old.get(OWNER).is_none() || old.get(FIELD).is_none()) {
        return Ok(None);
    }
    if !claimed || old.uint_field::<u64>("epoch")? != previous_epoch {
        return Err(invalid());
    }
    let lease = canonical(previous)?;
    if observed.is_none() && old.get(FIELD).and_then(|p| p.get("range")) == Some(&Json::Null) {
        // Only a complete legacy no-use fence may carry an empty range.
        super::previous(config, head, claimed, previous_epoch, Some(Digest::of_json(&lease)))
            .filter(|p| p.range.is_none()).ok_or_else(invalid)?;
        return Ok(None);
    }
    let boot = proposed.str_field("boot")?;
    let (mut prior, mut next) = (lease.clone(), proposed.clone());
    if let Some(row) = &observed {
        let before = row.get("prior_epoch").ok_or_else(invalid)?;
        let prior_owner = row.get("prior_owner").ok_or_else(invalid)?;
        let next_owner = row.get("next_owner").ok_or_else(invalid)?;
        let (proof, after) = pair(config, head, boot, before, prior_owner, next_owner)?;
        if *row != proof {
            return Err(invalid());
        }
        if old == *before {
            if lease == *next_owner {
                // The logical lease was written but the writer never started.
                // Keep the current process's independent writer_instance_id.
                prior = prior_owner.clone();
                next = next_owner.clone();
            } else if lease != *prior_owner {
                return Err(invalid());
            }
        } else if old != after || lease != *next_owner {
            return Err(invalid());
        }
        // Before the lease write or after the epoch rename, the on-disk
        // pair already agrees. Start a fresh transition from that exact pair.
    }
    let (intent, after) = pair(config, head, boot, &old, &prior, &next)?;
    Ok(Some(Transition { prior, next, observed, lease, intent, after }))
}

impl Transition {
    // Called only after normal reconciliation, bind and the namespace claim.
    // Return false if the previous attempt already wrote this exact lease.
    pub(in crate::service) fn prepare(
        &self, config: &ServiceConfig, lease: &mut File, restore: &RestoreState, epoch: &Json,
    ) -> Result<bool> {
        let covered = restore.diagnostics.as_ref()
            .is_some_and(|d| d.bool_field("local_paper_range_covered") == Ok(true));
        if !covered || !restore.reconciled_in_memory || restore.personal_liability_only
            || restore.durable_prefix != self.intent.uint_field::<u64>("durable_prefix")?
            || restore.durable_digest.as_deref() != Some(self.intent.str_field("durable_digest")?)
            || restore.previous_writer.as_deref() != Some(self.prior.str_field("writer")?)
            || restore.current_writer.as_deref() != Some(self.next.str_field("writer")?)
            || restore.epoch != self.after.uint_field::<u64>("epoch")?
            || *epoch != self.after
            || Some(&read(&config.status_file.with_extension("epoch"))?) != self.intent.get("prior_epoch")
            || pending(config)? != self.observed || lease_value(lease)? != self.lease
        {
            return Err(invalid());
        }
        if self.observed.as_ref() != Some(&self.intent) {
            jsonutil::save_durable(&config.status_file.with_extension("paper-handoff.json"), &self.intent)?;
        }
        Ok(self.lease != self.next)
    }

    pub(in crate::service) fn complete(&self, config: &ServiceConfig, lease: &mut File) -> Result<()> {
        if lease_value(lease)? != self.next || read(&config.status_file.with_extension("epoch"))? != self.after
            || pending(config)?.as_ref() != Some(&self.intent)
        {
            return Err(invalid());
        }
        jsonutil::remove_durable(&config.status_file.with_extension("paper-handoff.json"))
    }
}
