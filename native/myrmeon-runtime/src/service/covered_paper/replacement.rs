//! Local PAPER only. Rebuild a lost Journal from a separately pinned parent
//! observation. No Worker process or authority is carried across the boundary.
use super::*;
use myrmeon_core::event::DomainEvent;

pub fn replace_journal(name: &str, worker: &str, header: &str, pin: &str) -> Result<()> {
    let mut lane = Lane::open(name, worker, header)?;
    let path = lane.root.join("replacement.json");
    let doc = load(&path)?;
    doc.config_fields(
        "paused replacement",
        &["schema", "head", "markers", "events", "target_cluster_id"],
    )?;
    let old = object(&doc, "head")?;
    let source = old.str_field("cluster_id")?;
    let target = doc.str_field("target_cluster_id")?;
    let markers = doc.config_array("markers")?.ok_or_else(refused)?;
    if doc.str_field("schema")? != "covered-journal-replacement/1"
        || Digest::of_json(&doc).hex() != pin
        || old.str_field("stage")? != "PAUSED"
        || source == target
        || source.parse::<u64>().unwrap_or(0) == 0
        || source.starts_with('0')
        || !source.bytes().all(|b| b.is_ascii_digit())
        || markers.len() >= 4096
    {
        return Err(refused());
    }
    let connection = durable::Connection::open()?;
    if connection.cluster_id != target {
        return Err(refused());
    }
    lane.journal = Some(connection);
    lane.check_head_record(old)?;
    let version = old.int_field("version")? + 1;
    let next = old
        .clone()
        .set("cluster_id", Json::str(target))
        .set("deployment", Json::Null)
        .set("reviews", Json::array(vec![]))
        .set("version", Json::int(version))
        .set(
            "replacement",
            Json::object()
                .set("from_cluster_id", Json::str(source))
                .set("proof_sha256", Json::str(pin)),
        );
    if next.canonical_bytes().len() > LIMIT {
        return Err(refused());
    }
    let unchanged = |lane: &Lane| -> Result<()> {
        if lane.root.join("STOP").try_exists().unwrap_or(true) || load(&path)? != doc {
            return Err(refused());
        }
        lane.check_head_record(old)
    };
    unchanged(&lane)?;
    // A completed SQL import alone never authorizes publication. Only a
    // registered wallet can independently bind this exact unpublished move.
    let reserved = lane.header.str_field("schema")? == "local-covered-stream/2"
        && lane.pools.verify(Some(&next)).is_ok();
    if !reserved {
        outcome::check_local(&lane, old, markers)?;
    }
    let events = outcome::verify_replacement(&lane, old, markers)?;
    let archive = Json::array(events.iter().map(DomainEvent::to_json).collect());
    if doc.get("events") != Some(&archive) {
        return Err(refused());
    }
    if reserved {
        // No new SQL, wallet advance, approval or Worker. Recreate at most
        // the one missing boundary, never replace an existing record.
        let mut expected = markers.to_vec();
        let marker = Lane::boundary("REPLACE", Digest::of_json(old).hex(), &next);
        expected.push(marker.clone());
        let n = version as u64;
        lane.pools.verify_markers(&expected)?;
        if lane.marker(n + 1).try_exists().unwrap_or(true) {
            return Err(refused());
        }
        if !lane.marker(n).try_exists().map_err(|_| refused())? {
            outcome::check_files(&lane, old, markers)?;
            lane.check_journal(&next)?;
            unchanged(&lane)?;
            lane.write_boundary(n, &marker)?;
        }
        outcome::check_local(&lane, old, &expected)?;
        lane.check_journal(&next)?;
        unchanged(&lane)?;
        jsonutil::save_durable(&lane.root.join("head.json"), &next)?;
        return send(&next);
    }
    // Before the reservation a cut still requires a fresh, empty target.
    let connection = lane.journal.as_mut().ok_or_else(refused)?;
    connection.rebuild(&events)?;
    connection.verify(&next)?;
    unchanged(&lane)?;
    outcome::check_local(&lane, old, markers)?;
    let head = lane.publish(
        Some(old),
        next,
        "REPLACE",
        version,
        Digest::of_json(old).hex(),
    )?;
    send(&head)
}

fn refused() -> myrmeon_core::EconError {
    invalid("COVERED_REPLACEMENT_REFUSED")
}
