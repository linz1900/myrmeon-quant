//! Reconstruct a closed PAPER history without a writer directory. A parent
//! must pin the complete observation before loss. Neither output path creates
//! a management head, approval store, Worker process or executable lease.
use super::*;
use myrmeon_core::{delivery::ProgramWorker, event::DomainEvent, EconError};
use outcome::CheckPeer;

fn refused() -> EconError {
    invalid("COVERED_CUSTODY_CONFLICT")
}

fn rows<'a>(doc: &'a Json, key: &str) -> Result<&'a [Json]> {
    doc.config_array(key)?
        .map(Vec::as_slice)
        .ok_or_else(refused)
}

fn hash(doc: &Json) -> Json {
    Json::str(Digest::of_json(doc).hex())
}

fn cluster(head: &Json) -> Result<&str> {
    let id = head.str_field("cluster_id")?;
    if id.parse::<u64>().unwrap_or(0) == 0
        || id.starts_with('0')
        || !id.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(refused());
    }
    Ok(id)
}

// Match the original fixture records as facts. Historical expiry is part
// of the sealed row. It cannot be used as a current authorization.
fn installation(head: Json, doc: &Json, deploy: bool, after: &str) -> Result<Json> {
    doc.config_fields("historical fixture reviews", &["schema", "approvals"])?;
    let approvals = rows(doc, "approvals")?;
    let scopes: &[&str] = if deploy {
        &["deploy"]
    } else {
        &["deploy", "resume", "gateway"]
    };
    if doc.str_field("schema")? != "covered-fixture-reviews/1" {
        return Err(refused());
    }
    let mut records = Vec::new();
    let mut expiry = Vec::new();
    for &scope in scopes {
        let (anchor, generation) = if scope == "deploy" {
            ("-", 1)
        } else {
            (after, head.int_field("generation")? + 1)
        };
        let digest = authority::request_digest(
            head.str_field("lane")?,
            head.str_field("header_sha256")?,
            head.str_field("worker_sha256")?,
            Some(cluster(&head)?),
            anchor,
            generation,
        );
        let row = authority::selected(doc, scope, &digest)?;
        let reference = row.str_field("approval_ref")?;
        let expires = row.int_field("expires_at_ns")?;
        if expires <= 0
            || row.str_field("action")? != format!("covered-{scope}")
            || row.str_field("mode")? != "PAPER"
            || row.str_field("principal")? != "fixture-owner"
            || approvals
                .iter()
                .filter(|r| r.str_field("approval_ref") == Ok(reference))
                .count()
                != 1
        {
            return Err(refused());
        }
        records.push(authority::record(row)?);
        expiry.push(expires);
    }
    if !deploy
        && (expiry[1] != expiry[2]
            || expiry[1] > expiry[0]
            || (head.get("deployment") != Some(&Json::Null)
                && head.get("deployment") != records.first()))
    {
        return Err(refused());
    }
    authority::with_reviews(head, deploy, after, records)
}

enum Run {
    Active(WorkerStream<CheckPeer>),
    Passive(ProgramStream),
}

impl Run {
    fn stream(&self) -> &ProgramStream {
        match self {
            Self::Active(w) => w.stream(),
            Self::Passive(s) => s,
        }
    }

    fn activate(self) -> Result<Self> {
        let Self::Passive(stream) = self else {
            return Err(refused());
        };
        Ok(Self::Active(stream.attach(|install| {
            ProgramWorker::open(install).map(CheckPeer)
        })?))
    }

    fn event(self, mut head: Json, input: Json) -> Result<(Self, Json)> {
        let stopped = head.str_field("stage")? == "STOPPED";
        let n = head.int_field("through")? + 1;
        let next = match self {
            Self::Active(worker) => {
                let worker = worker.advance(input)?;
                head = head
                    .set("receipt_sha256", Json::str(worker.receipt_pin().hex()))
                    .set("receipt_cursor", Json::int(n));
                Self::Active(worker)
            }
            Self::Passive(stream) => {
                if !stream.permits_passive(&input, stopped) {
                    return Err(refused());
                }
                Self::Passive(stream.advance(input)?)
            }
        };
        let stream = next.stream();
        let cursor = stream.cursor()?;
        let status = object(&cursor, "report")?.str_field("status")?;
        let paused = head.str_field("stage")? == "PAUSED";
        if !stopped && status != "PREFIX" {
            head = head.set("stage", Json::str(status));
        }
        head = head
            .set("through", Json::int(n))
            .set("journal", durable::projection(stream)?)
            .set("cursor", cursor);
        if paused {
            verify_pause(&head)?;
        }
        Ok((next, head))
    }
}

fn replay(doc: &Json, target: Option<&str>) -> Result<(Json, Vec<DomainEvent>)> {
    doc.config_fields("custody", &["schema", "header", "steps", "events"])?;
    let steps = rows(doc, "steps")?;
    let archive = rows(doc, "events")?;
    if doc.str_field("schema")? != "covered-custody/1"
        || !(1..=4096).contains(&steps.len())
        || !(1..=128).contains(&archive.len())
    {
        return Err(refused());
    }
    let header = object(doc, "header")?;
    let account = object(object(header, "template")?, "account")?;
    let first = object(&steps[0], "head")?;
    let lane = first.str_field("lane")?;
    let worker = first.str_field("worker_sha256")?;
    let source = cluster(first)?;
    if account.str_field("mode")? != "PAPER"
        || !hex(lane, 32)
        || !hex(worker, 64)
        || target == Some(source)
    {
        return Err(refused());
    }
    let pin = Digest::of_json(header);
    let fresh = || ProgramStream::open(header, pin)?.record();
    let mut run = Run::Passive(fresh()?);
    let mut head = opening("covered-journal-head/1", lane, worker, &pin.hex())
        .set("cluster_id", Json::str(source))
        .set("journal", durable::projection(run.stream())?);
    let mut markers = Vec::new();
    let mut after = Json::str("-");
    for (index, step) in steps.iter().enumerate() {
        step.config_fields("custody step", &["head", "marker", "approvals"])?;
        let observed = object(step, "head")?;
        let marker = object(step, "marker")?;
        let action = marker.str_field("action")?;
        let reviews = object(step, "approvals")?;
        let stage = head.str_field("stage")?.to_owned();
        let prior = after.as_str().ok_or_else(refused)?;
        if (index == 0) != (action == "DEPLOY")
            || (!matches!(action, "DEPLOY" | "RESUME") && *reviews != Json::Null)
            || (index > 0 && run.stream().finished())
        {
            return Err(refused());
        }
        match (stage.as_str(), action) {
            ("RUNNING", "DEPLOY") | ("PAUSED", "RESUME") => {
                head = installation(head, reviews, index == 0, prior)?;
                run = run.activate()?;
            }
            ("RUNNING" | "PAUSED" | "STOPPED", "EVENT") => {
                let input = rows(object(observed, "cursor")?, "events")?
                    .last()
                    .ok_or_else(refused)?;
                (run, head) = run.event(head, input.clone())?;
            }
            ("RUNNING", "PAUSE") => {
                let Run::Active(w) = run else {
                    return Err(refused());
                };
                if head.str_field("receipt_sha256")? != w.receipt_pin().hex() {
                    return Err(refused());
                }
                let (stream, _, proof) = w.pause()?;
                let seal = proof
                    .set("receipt_sha256", object(&head, "receipt_sha256")?.clone())
                    .set("generation", object(&head, "generation")?.clone())
                    .set("after_sha256", after.clone());
                head = head.set("stage", Json::str("PAUSED")).set("pause", seal);
                verify_pause(&head)?;
                run = Run::Passive(stream);
            }
            ("PAUSED", "REPLACE") => {
                let from = cluster(&head)?;
                let to = cluster(observed)?;
                if from == to || target == Some(to) {
                    return Err(refused());
                }
                let proof = Json::object()
                    .set("schema", Json::str("covered-journal-replacement/1"))
                    .set("head", head.clone())
                    .set("markers", Json::array(markers.clone()))
                    .set(
                        "events",
                        Json::array(
                            run.stream()
                                .recorded()?
                                .iter()
                                .map(DomainEvent::to_json)
                                .collect(),
                        ),
                    )
                    .set("target_cluster_id", Json::str(to));
                let moved = Json::object()
                    .set("from_cluster_id", Json::str(from))
                    .set("proof_sha256", hash(&proof));
                head = head
                    .set("cluster_id", Json::str(to))
                    .set("deployment", Json::Null)
                    .set("reviews", Json::array(vec![]))
                    .set("replacement", moved);
            }
            ("RUNNING" | "PAUSED", "STOP") => {
                let mut stopped = fresh()?;
                if head.int_field("through")? > 0 {
                    stopped = stopped.restore(object(&head, "cursor")?)?;
                }
                run = Run::Passive(stopped);
                head = head.set("stage", Json::str("STOPPED"));
            }
            _ => return Err(refused()),
        }
        head = head.set("version", Json::int((index + 1) as i64));
        let expected = Json::object()
            .set("action", Json::str(action))
            .set("after_sha256", after)
            .set("head_sha256", hash(&head));
        if *observed != head || *marker != expected {
            return Err(refused());
        }
        after = hash(&head);
        markers.push(expected);
    }
    let events = run.stream().recorded()?;
    if events.len() != archive.len()
        || events
            .iter()
            .zip(archive)
            .any(|(e, row)| e.to_json() != *row)
    {
        return Err(refused());
    }
    Ok((head, events.to_vec()))
}

pub fn recover_custody(pin: &str, target: Option<&str>) -> Result<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| refused())?;
    let doc = canonical(&bytes)?;
    if !hex(pin, 64) || Digest::of_json(&doc).hex() != pin {
        return Err(refused());
    }
    let (head, events) = replay(&doc, target)?;
    let result = Json::object()
        .set("schema", Json::str("covered-custody-result/1"))
        .set("disposition", Json::str("FROZEN"))
        .set("source_sha256", Json::str(pin))
        .set(
            "target_cluster_id",
            target.map(Json::str).unwrap_or(Json::Null),
        )
        .set("through", object(&head, "through")?.clone())
        .set("receipt_cursor", object(&head, "receipt_cursor")?.clone())
        .set(
            "report",
            object(object(&head, "cursor")?, "report")?.clone(),
        );
    if let Some(id) = target {
        let mut db = durable::Connection::open()?;
        if db.cluster_id != id {
            return Err(refused());
        }
        db.rebuild(&events)?;
        db.verify(&head.set("cluster_id", Json::str(id)))?;
    }
    send(&result)
}
