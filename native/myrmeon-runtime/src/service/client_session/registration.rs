//! The first database assignment can commit before the Service receives
//! the reply. Persist the identity of that attempt before requesting it.
use super::{identity, jsonutil, Digest, Json, Owner, ServiceConfig, OWNER};
use myrmeon_core::error::{EconError, Result};
use std::{net::TcpStream, path::Path};

fn invalid() -> EconError {
    EconError::Conflict { what: "PAPER_CLIENT_NAMESPACE_EVIDENCE_CHANGED" }
}

fn location(status: &Path) -> Result<Digest> {
    let folder = status.parent().ok_or_else(invalid)?.canonicalize().map_err(|_| invalid())?;
    let path = folder.join(status.file_name().ok_or_else(invalid)?);
    Ok(Digest::of(path.to_str().ok_or_else(invalid)?.as_bytes()))
}

fn cut(previous: Option<&Json>, head: &Json, ranged: bool) -> Result<Json> {
    let digest = Digest::parse_hex(head.str_field("durable_digest")?)?;
    let durable = head.uint_field::<u64>("durable_prefix")?;
    let epoch = head.uint_field::<u64>("last_epoch")?;
    if (digest == Digest::ZERO) != (durable == 0) { return Err(invalid()); }
    Ok(Json::object()
        .set("old_record", previous.map_or(Json::Null, |v| Json::str(Digest::of_json(v).hex())))
        .set("last_epoch", Json::int(epoch as i64))
        .set("prefix", Json::int(durable as i64))
        .set("digest", Json::str(digest.hex()))
        .set("ranged", Json::Bool(ranged)))
}

fn registration(owner: &Owner, path: Digest, cut: Json, token: Digest) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-paper-adoption/1"))
        .set("owner", owner.pin())
        .set("location", Json::str(path.hex()))
        .set("prior", cut)
        .set("token", Json::str(token.hex()))
}

fn verify(value: &Json, owner: &Owner, path: Digest, prior: Option<&Json>) -> Result<Digest> {
    let record = value.get("claim").ok_or_else(invalid)?;
    let saved = record.get("prior").ok_or_else(invalid)?;
    let token = Digest::parse_hex(record.str_field("token")?)?;
    let done = value.bool_field("completed")?;
    if token == Digest::ZERO || prior.is_some_and(|expected| done || expected != saved)
        || *record != registration(owner, path, saved.clone(), token)
    {
        return Err(invalid());
    }
    Ok(Digest::of_json(record))
}

pub(in crate::service) fn claim(
    config: &ServiceConfig, previous_epoch: u64, head: &Json, socket: &mut TcpStream, welcome: &Json,
) -> Result<Owner> {
    let owner = identity(config)?;
    let previous = (previous_epoch > 0)
        .then(|| jsonutil::load(&config.status_file.with_extension("epoch"))).transpose()?;
    let existing = match previous.as_ref().and_then(|row| row.get(OWNER)) {
        None => false,
        Some(pin) if *pin == owner.pin() => true,
        Some(_) => return Err(invalid()),
    };
    let expected = cut(previous.as_ref(), head, super::applies(config))?;
    let folder = location(&config.status_file)?;
    let path = config.status_file.with_extension("paper-namespace.json");
    if !path.try_exists().map_err(|_| invalid())? {
        if existing { return Err(invalid()); }
        let mut nonce = [0u8; 32];
        getrandom::fill(&mut nonce).map_err(|_| invalid())?;
        let claim = registration(&owner, folder, expected.clone(), Digest::of(&nonce));
        jsonutil::save_durable(
            &path, &Json::object().set("completed", Json::Bool(false)).set("claim", claim),
        )?;
    }
    let record = jsonutil::load(&path)?;
    let proof = verify(&record, &owner, folder, (!existing).then_some(&expected))?;
    let owner = owner.register(proof)?;
    owner.claim(socket, welcome, existing)?;
    Ok(owner)
}

// Mark the adoption complete only after the local epoch is durable, and
// before starting the Gateway or allowing any order allocation.
pub(in crate::service) fn complete(config: &ServiceConfig, owner: &Owner) -> Result<()> {
    let path = config.status_file.with_extension("paper-namespace.json");
    let record = jsonutil::load(&path)?;
    let proof = verify(&record, owner, location(&config.status_file)?, None)?;
    if !owner.registered_with(proof) { return Err(invalid()); }
    if !record.bool_field("completed")? {
        jsonutil::save_durable(&path, &record.set("completed", Json::Bool(true)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(stream: &str) -> Owner {
        Owner::new(stream, "paper", "sim", "ab", "run", Digest::of(b"opening"), true).unwrap()
    }

    #[test]
    fn b1_namespace_registration_retry_binds_location_opening_and_cut() {
        let original = owner("domain:first");
        let path = Digest::of(b"first-location");
        let prior = Json::object().set("prefix", Json::int(7));
        let claim = registration(&original, path, prior.clone(), Digest::of(b"one-operation"));
        let row = Json::object().set("claim", claim.clone()).set("completed", Json::Bool(false));
        let proof = verify(&row, &original, path, Some(&prior)).unwrap();
        assert_eq!(proof, Digest::of_json(&claim));
        assert!(verify(&row, &original, Digest::of(b"copy"), Some(&prior)).is_err());
        assert!(verify(&row, &owner("domain:second"), path, Some(&prior)).is_err());
        let changed = prior.clone().set("prefix", Json::int(8));
        assert!(verify(&row, &original, path, Some(&changed)).is_err());
        let completed = row.set("completed", Json::Bool(true));
        assert!(verify(&completed, &original, path, Some(&prior)).is_err());
        assert_eq!(verify(&completed, &original, path, None).unwrap(), proof);
    }
}
