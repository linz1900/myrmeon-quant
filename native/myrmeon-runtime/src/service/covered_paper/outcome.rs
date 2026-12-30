//! Non-executing inspection of one reserved but unpublished local input.
//! A separately pinned parent observation is mandatory even for a live read.
//! Absence describes one verified snapshot and never gives permission to retry.
use super::*;
use myrmeon_core::delivery::{ProgramPeer, ProgramWorker};

fn reject() -> myrmeon_core::EconError {
    invalid("COVERED_PUBLICATION_UNVERIFIED")
}

fn rows<'a>(doc: &'a Json, key: &str) -> Result<&'a [Json]> {
    object(doc, key)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(reject)
}

fn hash(value: &Json) -> Json {
    Json::str(Digest::of_json(value).hex())
}

// This peer has only the pure rule evaluator. It never starts a Worker,
// loads approvals or sends an instruction outside the inspected history.
pub(super) struct CheckPeer(pub(super) ProgramWorker);

impl ProgramPeer for CheckPeer {
    fn exchange(&mut self, request: &Json) -> Result<Json> {
        self.0.exchange(request)
    }
}

// Return the start of the last installed segment. Count the last receipt
// separately because a paused or stopped clock does not involve the Worker.
fn segment(head: &Json, markers: &[Json], extra: usize) -> Result<usize> {
    let count = head.uint_field::<usize>("version")?;
    if !(1..4096).contains(&count) || markers.len() != count + extra {
        return Err(reject());
    }
    let mut after = Json::str("-");
    let mut through = 0;
    let mut received = 0;
    let mut generation = 0;
    let mut start = 0;
    let mut stage = "NEW";
    let mut redeploy = false;
    let mut deploy_index = 0;
    let mut consumed = 0;
    let mut installed = Json::Null;
    let mut pause = Json::Null;
    for marker in &markers[..count] {
        marker.config_fields(
            "covered boundary",
            &["action", "after_sha256", "head_sha256"],
        )?;
        if marker.get("after_sha256") != Some(&after) || !hex(marker.str_field("head_sha256")?, 64)
        {
            return Err(reject());
        }
        match (stage, marker.str_field("action")?) {
            ("NEW", "DEPLOY") | ("PAUSED", "RESUME") => {
                if generation == 0 || redeploy {
                    deploy_index = consumed;
                    consumed += 1;
                    redeploy = false;
                }
                if generation > 0 {
                    consumed += 2;
                }
                installed = after;
                start = through;
                generation += 1;
                stage = "RUNNING";
            }
            ("PAUSED", "REPLACE") => redeploy = true,
            ("RUNNING", "EVENT") => {
                through += 1;
                received = through;
            }
            ("PAUSED" | "STOPPED", "EVENT") => through += 1,
            ("RUNNING", "PAUSE") if through > start => {
                pause = after;
                stage = "PAUSED";
            }
            ("RUNNING" | "PAUSED", "STOP") => stage = "STOPPED",
            _ => return Err(reject()),
        }
        after = object(marker, "head_sha256")?.clone();
    }
    if after != hash(head)
        || head.str_field("stage")? != stage
        || head.uint_field::<usize>("through")? != through
        || head.uint_field::<usize>("receipt_cursor")? != received
        || head.uint_field::<usize>("generation")? != generation
        || head.get("issued_after") != Some(&installed)
        || rows(head, "used")?.len() != consumed
    {
        return Err(reject());
    }
    let used = rows(head, "used")?;
    let reviews = rows(head, "reviews")?;
    if used
        .iter()
        .enumerate()
        .any(|(i, item)| !item.as_str().is_some_and(|s| hex(s, 32)) || used[..i].contains(item))
    {
        return Err(reject());
    }
    if redeploy {
        if head.get("replacement").is_none()
            || head.get("deployment") != Some(&Json::Null)
            || !reviews.is_empty()
        {
            return Err(reject());
        }
    } else if reviews.len() != if generation == 1 { 1 } else { 3 }
        || head.get("deployment") != reviews.first()
        || reviews.iter().enumerate().any(|(i, record)| {
            let pos = if i == 0 {
                deploy_index
            } else {
                consumed - 3 + i
            };
            record.get("reference") != used.get(pos)
                || !record.str_field("digest").is_ok_and(|s| hex(s, 64))
        })
    {
        return Err(reject());
    }
    if stage == "PAUSED" {
        verify_pause(head)?;
        if object(head, "pause")?.get("after_sha256") != Some(&pause) {
            return Err(reject());
        }
    }
    Ok(start)
}

pub(super) fn check_local(lane: &Lane, head: &Json, markers: &[Json]) -> Result<()> {
    lane.pools.verify_markers(markers)?;
    check_files(lane, head, markers)
}

pub(super) fn check_files(lane: &Lane, head: &Json, markers: &[Json]) -> Result<()> {
    if load(&lane.root.join("head.json"))? != *head
        || load(&lane.root.join("header.json"))? != lane.header
        || lane
            .marker(markers.len() as u64 + 1)
            .try_exists()
            .unwrap_or(true)
    {
        return Err(reject());
    }
    for (index, marker) in markers.iter().enumerate() {
        if load(&lane.marker(index as u64 + 1))? != *marker {
            return Err(reject());
        }
    }
    Ok(())
}

fn validate_frontier(run: &ProgramStream, head: &Json) -> Result<()> {
    let cursor = if run.recorded()?.is_empty() {
        Json::Null
    } else {
        run.cursor()?
    };
    if object(head, "cursor")? != &cursor
        || object(head, "journal")? != &durable::projection(run)?
        || run.finished()
    {
        return Err(reject());
    }
    Ok(())
}

// Re-evaluate the last installed segment without launching a Worker. Passive
// postings after the pause must leave both the seal and the receipt intact.
pub(super) fn verify_replacement(
    lane: &Lane,
    head: &Json,
    markers: &[Json],
) -> Result<Vec<myrmeon_core::event::DomainEvent>> {
    let start = segment(head, markers, 0)?;
    let history = rows(object(head, "cursor")?, "events")?;
    let n = head.uint_field::<usize>("receipt_cursor")?;
    if head.str_field("stage")? != "PAUSED"
        || start >= n
        || n > history.len()
        || history.len() != head.uint_field::<usize>("through")?
        || history.len() > 128
    {
        return Err(reject());
    }
    let mut run = lane.stream()?;
    for event in &history[..start] {
        run = run.advance(event.clone())?;
    }
    let mut check = run.attach(|install| ProgramWorker::open(install).map(CheckPeer))?;
    for event in &history[start..n] {
        check = check.advance(event.clone())?;
    }
    if check.receipt_pin().hex() != head.str_field("receipt_sha256")? {
        return Err(reject());
    }
    let (mut run, _, proof) = check.pause()?;
    let pause = object(head, "pause")?;
    let seal = proof
        .set("receipt_sha256", object(head, "receipt_sha256")?.clone())
        .set("after_sha256", object(pause, "after_sha256")?.clone())
        .set("generation", object(head, "generation")?.clone());
    if seal != *pause {
        return Err(reject());
    }
    for event in &history[n..] {
        if !run.permits_passive(event, false) {
            return Err(reject());
        }
        run = run.advance(event.clone())?;
    }
    validate_frontier(&run, head)?;
    Ok(run.recorded()?.to_vec())
}

// Reproduce only the expected content hash of the reservation. The result
// contains no candidate head, grant or authority to publish it.
fn candidate(header: &Json, head: &Json, start: usize, source: &Json) -> Result<(Json, Vec<Json>)> {
    let stage = head.str_field("stage")?;
    let n = head.uint_field::<usize>("through")?;
    let history = if n == 0 {
        &[][..]
    } else {
        rows(object(head, "cursor")?, "events")?
    };
    if history.len() != n || start > n || n >= 128 {
        return Err(reject());
    }
    let mut run = ProgramStream::open(header, Digest::of_json(header))?.record()?;
    let base = if stage == "RUNNING" { start } else { n };
    for event in &history[..base] {
        run = run.advance(event.clone())?;
    }
    let mut next = head.clone();
    let active;
    let applied = if stage == "RUNNING" {
        let mut check = run.attach(|install| ProgramWorker::open(install).map(CheckPeer))?;
        for event in &history[base..] {
            check = check.advance(event.clone())?;
        }
        validate_frontier(check.stream(), head)?;
        if n > base && head.str_field("receipt_sha256")? != check.receipt_pin().hex() {
            return Err(reject());
        }
        active = check.advance(source.clone())?;
        next = next
            .set("receipt_cursor", Json::int((n + 1) as i64))
            .set("receipt_sha256", Json::str(active.receipt_pin().hex()));
        active.stream()
    } else {
        validate_frontier(&run, head)?;
        if !run.permits_passive(source, stage == "STOPPED")
            || !matches!(stage, "PAUSED" | "STOPPED")
        {
            return Err(reject());
        }
        run = run.advance(source.clone())?;
        &run
    };
    let cursor = applied.cursor()?;
    let status = object(&cursor, "report")?.str_field("status")?;
    if stage != "STOPPED" && status != "PREFIX" {
        next = next.set("stage", Json::str(status));
    }
    next = next
        .set("cursor", cursor)
        .set("journal", durable::projection(applied)?)
        .set("through", Json::int((n + 1) as i64))
        .set("version", Json::int(head.int_field("version")? + 1));
    if stage == "PAUSED" {
        verify_pause(&next)?;
    }
    Ok((
        next,
        applied.recorded()?.iter().map(|e| e.to_json()).collect(),
    ))
}

fn inspect(proof: &Json, pin: Digest, live: bool) -> Result<Json> {
    proof.config_fields(
        "publication proof",
        &[
            "witness",
            "header",
            "head",
            "boundaries",
            "source",
            "archive",
        ],
    )?;
    let header = object(proof, "header")?;
    let head = object(proof, "head")?;
    let source = object(proof, "source")?;
    let witness = object(proof, "witness")?;
    let archive = rows(proof, "archive")?;
    let markers = rows(proof, "boundaries")?;
    let lane = head.str_field("lane")?;
    let cluster = head.str_field("cluster_id")?;
    let previous = head.uint_field::<usize>("through")?;
    let observed = archive.len();
    if Digest::of_json(witness) != pin
        || head.str_field("schema")? != "covered-journal-head/1"
        || !hex(lane, 32)
        || !hex(head.str_field("worker_sha256")?, 64)
        || cluster.parse::<u64>().unwrap_or(0) == 0
        || object(object(header, "template")?, "account")?.str_field("mode")? != "PAPER"
        || head.get("header_sha256") != Some(&hash(header))
        || previous >= 128
        || !(previous..=previous + 1).contains(&observed)
    {
        return Err(reject());
    }
    let start = segment(head, markers, 1)?;
    let (next, expected) = candidate(header, head, start, source)?;
    let reservation = Json::object()
        .set("action", Json::str("EVENT"))
        .set("after_sha256", hash(head))
        .set("head_sha256", hash(&next));
    if markers.last() != Some(&reservation)
        || expected.len() != previous + 1
        || &expected[..observed] != archive
    {
        return Err(reject());
    }
    let recorded = observed == previous + 1;
    let observed_head = if recorded { &next } else { head };
    let report = if observed == 0 {
        &Json::Null
    } else {
        object(object(observed_head, "cursor")?, "report")?
    };
    let binding = Json::object()
        .set("schema", Json::str("covered-publication-witness/1"))
        .set("coverage", Json::str("COMPLETE"))
        .set("lane", Json::str(lane))
        .set("cluster_id", Json::str(cluster))
        .set("through", Json::int(observed as i64))
        .set("head_sha256", hash(head))
        .set("boundaries_sha256", hash(object(proof, "boundaries")?))
        .set("source_sha256", hash(source))
        .set("report_sha256", hash(report))
        .set("archive_sha256", hash(object(proof, "archive")?));
    if &binding != witness {
        return Err(reject());
    }
    if live {
        let owner = Lane::open(
            lane,
            head.str_field("worker_sha256")?,
            head.str_field("header_sha256")?,
        )?;
        check_local(&owner, head, markers)?;
        let connection = durable::Connection::open()?;
        connection.verify(observed_head)?;
        check_local(&owner, head, markers)?;
    }
    Ok(Json::object()
        .set("schema", Json::str("covered-publication-inspection/1"))
        .set("witness_sha256", Json::str(pin.hex()))
        .set("lane", Json::str(lane))
        .set("scope", Json::str(if live { "JOURNAL" } else { "ARCHIVE" }))
        .set(
            "disposition",
            Json::str(if recorded {
                "RECORDED"
            } else {
                "ABSENT_AT_OBSERVATION"
            }),
        )
        .set("published_through", Json::int(previous as i64))
        .set("receipt_cursor", object(head, "receipt_cursor")?.clone())
        .set("observed_through", Json::int(observed as i64))
        .set("stage", Json::str("FROZEN"))
        .set("report", report.clone()))
}

pub fn inspect_publication(pin: &str, live: bool) -> Result<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| reject())?;
    if !hex(pin, 64) {
        return Err(reject());
    }
    let proof = canonical(&bytes)?;
    let result = inspect(&proof, Digest::parse_hex(pin)?, live)?;
    send(&result)
}
