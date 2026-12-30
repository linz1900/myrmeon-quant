//! Stopped PAPER observation only. Never repair, append or acknowledge a suffix.
use super::*;
use std::fs;
use std::io::Read;

fn unproven() -> EconError {
    invalid(UNVERIFIED)
}

fn bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let info = fs::symlink_metadata(path).map_err(|_| unproven())?;
    if !info.is_file() || info.len() == 0 || info.len() > limit {
        return Err(unproven());
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .map_err(|_| unproven())?
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|_| unproven())?;
    if data.len() as u64 != info.len() {
        return Err(unproven());
    }
    Ok(data)
}

fn parse(bytes: &[u8]) -> Result<Json> {
    Json::parse(std::str::from_utf8(bytes).map_err(|_| unproven())?)
}

// Inspect only complete retained ranges. A larger or unavailable range
// stays unverified. This reader is never used for replay or authorisation.
fn scan(dir: &Path, start: u64) -> Result<(u64, Option<(Json, Digest)>)> {
    if !fs::symlink_metadata(dir).map_err(|_| unproven())?.is_dir() {
        return Err(unproven());
    }
    let meta = parse(&bounded(&InputSuffixStore::meta_path(dir), 4096)?)?;
    let last = meta.uint_field::<u64>("last_cursor")?;
    if meta.str_field("schema")? != "myrmeon-worker-input-suffix-meta/1"
        || meta.uint_field::<u64>("flushed_cursor")? != last
        || last < start
    {
        return Err(unproven());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|_| unproven())? {
        let path = entry.map_err(|_| unproven())?.path();
        if path == InputSuffixStore::meta_path(dir) {
            continue;
        }
        if files.len() >= 16 {
            return Err(unproven());
        }
        files.push(path);
    }
    files.sort_unstable();
    let mut through = None;
    let mut remaining = 4 * SUFFIX_SEGMENT_MAX_BYTES;
    let mut tail = None;
    for path in files {
        let data = bounded(&path, remaining)?;
        remaining -= data.len() as u64;
        let lines = data.strip_suffix(b"\n").ok_or_else(unproven)?;
        for (i, line) in lines.split(|&b| b == b'\n').enumerate() {
            let (n, bytes) = parse_suffix_line(line)?;
            if n == 0
                || n > last
                || i as u64 >= SUFFIX_SEGMENT_MAX_FRAMES
                || (i == 0 && path != dir.join(suffix_segment_name(n)))
                || through.map_or(n > start + 1, |prev| n != prev + 1)
            {
                return Err(unproven());
            }
            through = Some(n);
            if n == last {
                tail = Some((parse(&bytes)?, Digest::of(&bytes)));
            }
        }
    }
    // A verified checkpoint can evict all segments through its own input.
    if through != Some(last) && !(through.is_none() && last == start) {
        return Err(unproven());
    }
    Ok((last, tail))
}

fn tail(dir: &Path, start: u64, last: u64) -> Result<(Json, Digest)> {
    let (end, frame) = scan(dir, start)?;
    if end != last || last <= start {
        return Err(unproven());
    }
    frame.ok_or_else(unproven)
}

// An older sealed image may predate both the proposal and its response.
// Absence from the pending map cannot cancel a later durable input. Do not
// label the last input as a receipt unless its envelope matches exactly.
pub(super) fn idle_gap(root: &Path, input: u64) -> Result<Option<Json>> {
    let (last, frame) = scan(&root.join("input-suffix"), input)?;
    if last == input {
        return Ok(None);
    }
    let (frame, digest) = frame.ok_or_else(unproven)?;
    let mut report = blocked("DURABLE_INPUT_AHEAD_OF_CHECKPOINT")
        .set("observed_input_cursor", Json::int(last as i64))
        .set("observed_frame_digest", Json::str(digest.hex()));
    if let Ok(receipt) = protocol::receipt_from(&frame) {
        let mut expected =
            protocol::receipt_message(&receipt).set("worker_input_cursor", Json::int(last as i64));
        if frame.get("worker_checkpoint_pressure") == Some(&Json::Bool(true)) {
            expected = expected.set("worker_checkpoint_pressure", Json::Bool(true));
        }
        if expected == frame && trace_digest(&receipt.decision_key) {
            report = report.set("observed_receipt_key", Json::str(&receipt.decision_key));
        }
    }
    Ok(Some(report))
}

pub(super) fn observe(
    root: &Path,
    state: &Json,
    verified: &Json,
    end: &Json,
    accepted: &DecisionReceipt,
    key: &str,
) -> Result<Json> {
    let resume = object(state, "resume")?;
    let input = resume.uint_field::<u64>("input_cursor")?;
    let next = input
        .checked_add(1)
        .filter(|&v| v <= i64::MAX as u64)
        .ok_or_else(unproven)?;
    let economic = end.uint_field::<u64>("sequence")?;
    let pending = object(resume, "pending_decisions")?.str_field(key)?;
    if !trace_digest(key)
        || !trace_digest(pending)
        || key == accepted.decision_key
        || accepted.disposition != Disposition::Accepted
        || accepted.accepted_cursor <= verified.uint_field::<u64>("prefix")?
        || accepted.accepted_cursor != resume.uint_field::<u64>("accepted_cursor")?
        || accepted.accepted_cursor >= economic
        || resume.str_field("last_decision_key")? != accepted.decision_key
    {
        return Err(unproven());
    }
    let base = blocked("PENDING_RECEIPT_SUFFIX_UNVERIFIED")
        .set("service_epoch", object(resume, "service_epoch")?.clone())
        .set("owner_session", object(resume, "owner_session")?.clone())
        .set("economic_cursor", object(end, "sequence")?.clone())
        .set("economic_event_id", object(end, "event_id")?.clone())
        .set("worker_economic_cursor", Json::Null)
        .set(
            "accepted_cursor",
            object(resume, "accepted_cursor")?.clone(),
        )
        .set("last_decision_key", Json::str(&accepted.decision_key))
        .set("input_cursor", object(resume, "input_cursor")?.clone())
        .set("delivered_receipt_cursor", Json::Null)
        .set("pending_decisions", Json::int(1))
        .set("send_authority", Json::Bool(false));
    let Ok((frame, digest)) = tail(
        &root.join("input-suffix"),
        verified.uint_field("input_cursor")?,
        next,
    ) else {
        return Ok(base);
    };
    let Ok(receipt) = protocol::receipt_from(&frame) else {
        return Ok(base);
    };
    let mut expected =
        protocol::receipt_message(&receipt).set("worker_input_cursor", Json::int(next as i64));
    if frame.get("worker_checkpoint_pressure") == Some(&Json::Bool(true)) {
        expected = expected.set("worker_checkpoint_pressure", Json::Bool(true));
    }
    if receipt.decision_key != key
        || !receipt.order_refs.is_empty()
        || receipt.accepted_cursor != economic
        || receipt.economic_revision
            != object(state, "account")?.uint_field::<u64>("economic_revision")?
        || !matches!(&receipt.disposition, Disposition::Rejected { code } if code == UNSENT_COMMIT_PENDING)
        || expected != frame
    {
        return Ok(base);
    }
    // Label the sources separately. Neither is an independent proposal record.
    Ok(base
        .set("reason", Json::str("PENDING_REFUSAL_ORIGINAL_REQUIRED"))
        .set("decision_key", Json::str(key))
        .set("checkpoint_payload_digest", Json::str(pending))
        .set("observed_code", Json::str(UNSENT_COMMIT_PENDING))
        .set("observed_input_cursor", Json::int(next as i64))
        .set("observed_frame_digest", Json::str(digest.hex())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_suffix_observation_never_credits_delivery() {
        let root = std::env::temp_dir().join(format!(
            "stopped-receipt-{}-{}",
            std::process::id(),
            jsonutil::now_ns()
        ));
        let dir = root.join("input-suffix");
        fs::create_dir_all(&dir).unwrap();
        let a = hash("accepted");
        let key = hash("pending");
        let accepted = DecisionReceipt {
            decision_key: a.clone(),
            disposition: Disposition::Accepted,
            accepted_cursor: 28,
            economic_revision: 24,
            order_refs: vec![],
        };
        let rejection = DecisionReceipt {
            decision_key: key.clone(),
            disposition: Disposition::Rejected {
                code: UNSENT_COMMIT_PENDING.into(),
            },
            accepted_cursor: 30,
            economic_revision: 25,
            order_refs: vec![],
        };
        let resume = Json::object()
            .set("input_cursor", Json::int(7))
            .set("service_epoch", Json::int(3))
            .set("owner_session", Json::int(19))
            .set("accepted_cursor", Json::int(28))
            .set("last_decision_key", Json::str(&a))
            .set(
                "pending_decisions",
                Json::object().set(&key, Json::str(hash("private"))),
            );
        let state = Json::object().set("resume", resume).set(
            "account",
            Json::object().set("economic_revision", Json::int(25)),
        );
        let verified = Json::object()
            .set("input_cursor", Json::int(6))
            .set("prefix", Json::int(26));
        let end = Json::object()
            .set("sequence", Json::int(30))
            .set("event_id", Json::str(hash("end")));
        let meta = InputSuffixStore::meta_path(&dir);
        let metadata = Json::object()
            .set("schema", Json::str("myrmeon-worker-input-suffix-meta/1"))
            .set("flushed_cursor", Json::int(8))
            .set("last_cursor", Json::int(8));
        fs::write(&meta, metadata.canonical_bytes()).unwrap();
        let segment = dir.join(suffix_segment_name(7));
        let first = suffix_line(7, br#"{"worker_input_cursor":7}"#);
        let frame = protocol::receipt_message(&rejection).set("worker_input_cursor", Json::int(8));
        let bytes = |f: Json| [first.clone(), suffix_line(8, &f.canonical_bytes())].concat();
        let check = |data: Vec<u8>, observed: bool| {
            fs::write(&segment, &data).unwrap();
            let r = observe(&root, &state, &verified, &end, &accepted, &key).unwrap();
            assert_eq!(r.str_field("status"), Ok("BLOCKED"));
            assert_eq!(r.str_field("delivery"), Ok("UNKNOWN"));
            assert_eq!(r.bool_field("send_authority"), Ok(false));
            assert_eq!(r.get("delivered_receipt_cursor"), Some(&Json::Null));
            assert_eq!(
                r.str_field("reason"),
                Ok(if observed {
                    "PENDING_REFUSAL_ORIGINAL_REQUIRED"
                } else {
                    "PENDING_RECEIPT_SUFFIX_UNVERIFIED"
                })
            );
            assert_eq!(r.get("observed_frame_digest").is_some(), observed);
            assert_eq!(fs::read(&segment).unwrap(), data);
        };
        check(bytes(frame.clone()), true);
        let unchanged = fs::read(&segment).unwrap();
        let behind = idle_gap(&root, 6).unwrap().unwrap();
        assert_eq!(
            behind.str_field("reason"),
            Ok("DURABLE_INPUT_AHEAD_OF_CHECKPOINT")
        );
        assert_eq!(behind.str_field("observed_receipt_key"), Ok(key.as_str()));
        assert_eq!(behind.uint_field::<u64>("observed_input_cursor"), Ok(8));
        assert_eq!(behind.str_field("delivery"), Ok("UNKNOWN"));
        assert!(idle_gap(&root, 5).is_err());
        assert!(idle_gap(&root, 8).unwrap().is_none());
        assert!(idle_gap(&root, 9).is_err());
        assert_eq!(fs::read(&segment).unwrap(), unchanged);
        fs::rename(&segment, root.join("evicted")).unwrap();
        assert!(idle_gap(&root, 8).unwrap().is_none());
        assert!(idle_gap(&root, 6).is_err());
        check(
            bytes(Json::object().set("worker_input_cursor", Json::int(8))),
            false,
        );
        let market = idle_gap(&root, 6).unwrap().unwrap();
        assert!(market.get("observed_receipt_key").is_none());
        check(
            bytes(
                frame
                    .clone()
                    .set("worker_checkpoint_pressure", Json::Bool(true)),
            ),
            true,
        );
        check(
            bytes(
                frame
                    .clone()
                    .set("worker_checkpoint_pressure", Json::Bool(false)),
            ),
            false,
        );
        check(
            bytes(frame.clone().set("unexpected", Json::Bool(true))),
            false,
        );
        check(
            bytes(frame.clone().set("worker_input_cursor", Json::int(9))),
            false,
        );
        let other = DecisionReceipt {
            decision_key: hash("other"),
            ..rejection
        };
        check(
            bytes(protocol::receipt_message(&other).set("worker_input_cursor", Json::int(8))),
            false,
        );
        let mut torn = bytes(frame.clone());
        torn.pop();
        check(torn, false);
        assert!(idle_gap(&root, 8).is_err());
        assert!(idle_gap(&root, 6).is_err());
        check([first.clone(), bytes(frame.clone())].concat(), false);
        check(suffix_line(8, &frame.canonical_bytes()), false);
        fs::write(
            &meta,
            metadata
                .set("flushed_cursor", Json::int(7))
                .canonical_bytes(),
        )
        .unwrap();
        check(bytes(frame), false);
    }
}
