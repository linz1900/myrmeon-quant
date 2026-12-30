//! Receipt match at the post-sync, pre-socket boundary. The held frame is
//! independent evidence. Only an explicit test target can commit.
use super::*;

const CODE: &str = "RESUME_UNSENT_COMMIT_PENDING";

enum Target {
    Inspect,
    Copy,
    Detached,
}

fn consume(pin: &str, target: Target) -> Result<Json> {
    let raw = pinned_files(
        pin,
        &[
            "accepted.json",
            "closed.json",
            "opening.json",
            "pending-held.json",
            "pending.json",
            "postsync-held.json",
            "seg-00000000000000000005.mws",
            "suffix-meta.json",
            "witness.json",
            "zero-ack-held.json",
            "zero-ack-refusal.json",
        ],
    )?;
    let w = parse(&raw[8])?;
    let owner = object(&w, "owner")?;
    let id = owner.str_field("strategy_id")?;
    let verified = object(owner, "resume_verified")?;
    let held = parse(&raw[5])?;
    let refusal = parse(&raw[10])?;
    require(
        id == "example-paper"
            && number(owner, "generation")? == 2
            && owner.get("worker_session") == verified.get("worker_session")
            && owner.get("worker_session") == held.get("owner_session")
            && owner.get("worker_session") == refusal.get("owner_session")
            && number(owner, "worker_session")? > 0,
        "worker identity",
    )?;
    let rows = array(&w, "events")?;
    require(
        rows.len() == 5
            && rows[4] == parse(&raw[9])?
            && number(&rows[4], "sequence")? == 30
            && rows[4].str_field("type")? == "RESERVATION_RELEASED"
            && object(&rows[4], "payload")?.str_field("reason")? == "PROVEN_NOT_SENT",
        "release witness",
    )?;
    let end = DomainEvent::from_json(&rows[4])?;
    let scope = receipts::scope(
        end.domain_id.as_str(),
        end.logical_run.as_str(),
        id,
        Digest::parse_hex(owner.str_field("manifest_digest")?)?,
        Some(Digest::parse_hex(owner.str_field("program_digest")?)?),
    );
    let opening = checkpoint(&raw[2], owner, &scope)?;
    let accepted = checkpoint(&raw[0], owner, &scope)?;
    let base = object(&accepted, "resume")?;
    require(
        verified.str_field("file_digest")? == Digest::of(&raw[2]).hex()
            && number(object(&opening, "resume")?, "input_cursor")? == 4
            && parse(&raw[3])?.str_field("file_digest")? == Digest::of(&raw[0]).hex()
            && number(base, "input_cursor")? == 6
            && number(base, "accepted_cursor")? == 28,
        "prior checkpoint",
    )?;
    let decode = |i: usize| {
        worker_checkpoint::decode(raw[i].clone(), id)?
            .0
            .ok_or_else(|| bad("unsealed state"))
    };
    let live = decode(4)?;
    let closed = decode(1)?;
    require(
        number(&live, "checkpoint_generation")? == 5
            && number(&closed, "checkpoint_generation")? == 6
            && live
                .clone()
                .set(
                    "checkpoint_digest",
                    Json::str(closed.str_field("checkpoint_digest")?),
                )
                .set("checkpoint_generation", Json::int(6))
                == closed
            && closed.get("manifest_digest") == accepted.get("manifest_digest")
            && closed.get("accepted_cursor") == accepted.get("accepted_cursor"),
        "unclean close",
    )?;
    let suffix = object(&w, "suffix")?;
    require(
        suffix_reader::metadata()? == Some((8, 8))
            && number(suffix, "flushed_cursor")? == 8
            && number(suffix, "last_cursor")? == 8
            && number(suffix, "pending_frames")? == 0
            && number(suffix, "pending_bytes")? == 0
            && number(suffix, "disk_bytes")? == raw[6].len() as u64,
        "not durable",
    )?;
    let mut frames = Vec::new();
    for line in raw[6]
        .strip_suffix(b"\n")
        .ok_or_else(|| bad("partial suffix"))?
        .split(|b| *b == b'\n')
    {
        let (cursor, bytes) = suffix_reader::frame(line)?;
        let frame = parse(&bytes)?;
        require(
            cursor == 5 + frames.len() as u64 && number(&frame, "worker_input_cursor")? == cursor,
            "input sequence",
        )?;
        frames.push((frame, Digest::of(&bytes)));
    }
    require(
        frames.len() == 4
            && frames[1].0.get("receipt") == object(&rows[1], "payload")?.get("receipt"),
        "receipt prefix",
    )?;
    let book = &frames[2].0;
    let cut = MarketCut::from_json(object(book, "cut")?)?;
    let p = DecisionProposal::from_json(object(&refusal, "proposal")?)?;
    let key = p.decision_key.as_string();
    let account = object(&closed, "account")?;
    require(
        book.str_field("type")? == protocol::MARKET_CUT
            && p.cut_ref == cut.cut_ref
            && p.dependencies == [protocol::execution_price_ref(&cut, Product::Spot)]
            && p.logical_run == end.logical_run
            && p.trigger_key.mode == Mode::Paper
            && p.decision_key.trigger_digest == p.trigger_key.digest()
            && p.strategy_instance.as_str() == id
            && p.decision_key.strategy_id == p.strategy_instance
            && p.decision_key.strategy_version == owner.str_field("strategy_version")?
            && p.auth_generation == 2
            && p.predecessor_revision == end.financial_revision
            && p.to_json() == *object(&refusal, "proposal")?
            && refusal.str_field("code")? == CODE
            && account.clone().set("auth_generation", Json::int(2)) == *object(book, "account")?
            && object(&opening, "account")?
                .clone()
                .set("economic_revision", Json::int(25))
                == *account
            && end.financial_revision == 25,
        "proposal or economics",
    )?;
    let r = object(&closed, "resume")?;
    let map = object(r, "pending_decisions")?;
    let mut pending = BTreeMap::from([(key.clone(), Digest::parse_hex(map.str_field(&key)?)?)]);
    require(
        *map == Json::object().set(key.as_str(), Json::str(p.payload_digest().hex()))
            && base
                .clone()
                .set("input_cursor", Json::int(7))
                .set("pending_decisions", map.clone())
                .set(
                    "pending_digest",
                    Json::str(receipts::pending_digest(&pending).hex()),
                )
                == *r,
        "private proposal",
    )?;
    let original = protocol::receipt_from(object(&held, "frame")?)?;
    require(
        original.decision_key == key
            && original.accepted_cursor == end.sequence
            && original.economic_revision == end.financial_revision
            && original.order_refs.is_empty()
            && original.disposition == (Disposition::Rejected { code: CODE.into() })
            && protocol::receipt_message(&original).set("worker_input_cursor", Json::int(8))
                == *object(&held, "frame")?,
        "held rejection",
    )?;
    let mut originals = BTreeMap::from([(key, (p.payload_digest(), original))]);
    let mut cursor = number(r, "input_cursor")?;
    let accepted_cursor = number(r, "accepted_cursor")?;
    let (frame, hash) = &frames[3];
    let receipt = protocol::receipt_from(frame)?;
    require(
        receipt.decision_key == p.decision_key.as_string()
            && protocol::receipt_message(&receipt).set("worker_input_cursor", Json::int(8))
                == *frame,
        "receipt identity",
    )?;
    require(held.str_field("digest")? == hash.hex(), "held digest")?;
    require(cursor + 1 == number(frame, "worker_input_cursor")?, "next input")?;
    let mut proof = Json::object()
        .set("pin", Json::str(pin))
        .set("account", account.clone())
        .set("accepted_cursor", Json::int(accepted_cursor as i64))
        .set("through", Json::int(cursor as i64))
        .set("duplicate", Json::str("BLOCKED"))
        .set("send_authority", Json::Bool(false));
    let destination = match target {
        Target::Inspect => None,
        Target::Copy => Some(copy::Slot::open(pin, &raw[1], &closed)?),
        Target::Detached => Some(managed::open(pin, &raw, owner, &closed, &held, &rows[4])?),
    };
    if let Some(slot) = &destination {
        if slot.committed {
            // An exact prior result never calls resolve, even in a fresh process.
            require(originals.get(&receipt.decision_key).is_some_and(|(_, r)| r == &receipt),
                "changed receipt after commit")?;
            return Ok(slot.result(proof, "ALREADY_CONSUMED"));
        }
    }
    receipts::resolve(&mut pending, &mut originals, true, accepted_cursor, &receipt)?;
    cursor += 1;
    // Invoke the real duplicate check, independently of the ordered cursor.
    require(
        matches!(
            receipts::resolve(&mut pending, &mut originals, true, accepted_cursor, &receipt),
            Err(EconError::Conflict { what: "unproven pending release refusal" })
        ) && cursor == 8 && pending.is_empty() && originals.is_empty(),
        "duplicate guard",
    )?;
    proof = proof.set("through", Json::int(cursor as i64));
    if let Some(slot) = destination {
        return slot.commit(proof, &raw[1], id);
    }
    Ok(proof)
}

#[path = "postsync_copy.rs"]
mod copy;
#[path = "postsync_managed.rs"]
mod managed;

#[test]
#[ignore = "requires the exited synthetic PAPER lane and a pinned stopped observation"]
fn paper_postsync_detached() {
    let pin = std::env::var("MYRMEON_TEST_SUFFIX_SHA256").expect("missing capture pin");
    match consume(&pin, Target::Detached) {
        Ok(proof) => println!("DETACHED_PROOF {}", proof.canonical_string()),
        Err(error) => panic!("DETACHED_REFUSED {error}"),
    }
}

#[test]
#[ignore = "requires a pinned capture and preallocated isolated checkpoint copy"]
fn paper_postsync_checkpoint() {
    let pin = std::env::var("MYRMEON_TEST_SUFFIX_SHA256").expect("missing independent pin");
    match consume(&pin, Target::Copy) {
        Ok(proof) => println!("CHECKPOINT_PROOF {}", proof.canonical_string()),
        Err(error) => panic!("CHECKPOINT_REFUSED {error}"),
    }
}

#[test]
#[ignore = "requires a pinned post-sync PAPER capture"]
fn paper_postsync_consume() {
    let pin = std::env::var("MYRMEON_TEST_SUFFIX_SHA256").expect("missing independent pin");
    match consume(&pin, Target::Inspect) {
        Ok(proof) => println!("CONSUME_PROOF {}", proof.canonical_string()),
        Err(error) => panic!("CONSUME_REFUSED {error}"),
    }
}
