//! Controlled, read-only observation of the paused interval. The original
//! managed installation and the clean replacement must agree on enrollment.
//! This validator runs before any separately enrolled callback delivery.
use super::*;

const SCHEMA: &str = "myrmeon-paper-observer/1";
pub(crate) const SIBLING_COVERAGE: &str = "myrmeon-paper-sibling/1";

fn invalid() -> EconError {
    EconError::Conflict {
        what: "PAUSED_OBSERVER_CONTRACT_MISMATCH",
    }
}

fn digest(value: &Json, key: &str) -> Result<Digest> {
    let text = value.str_field(key)?;
    let pin = Digest::parse_hex(text)?;
    if pin == Digest::ZERO || pin.hex() != text {
        return Err(invalid());
    }
    Ok(pin)
}

pub(crate) fn contract(
    stream: &str,
    strategy: &str,
    manifest: &str,
    program: &str,
    session: u64,
    epoch: u64,
) -> Json {
    Json::object()
        .set("schema", Json::str(SCHEMA))
        .set("stream_id", Json::str(stream))
        .set("strategy", Json::str(strategy))
        .set("manifest_digest", Json::str(manifest))
        .set("program_digest", Json::str(program))
        .set("owner_session", Json::int(session as i64))
        .set("service_epoch", Json::int(epoch as i64))
}

#[derive(Clone)]
pub(super) struct Observer {
    pub(super) state: Json,
    pending: Option<Digest>,
}

pub(super) fn enroll(
    welcome: &Json,
    saved: Option<&Json>,
    config: &WorkerConfig,
    managed: bool,
    restore: CleanRestore,
) -> Result<Option<Observer>> {
    let prior = saved.and_then(|file| file.get("paused_observer"));
    let offered = welcome.get("paused_observer");
    if offered.is_none() && prior.is_none() && welcome.get("observer_batch_digest").is_none() {
        return Ok(None);
    }
    let enrollment = offered.ok_or_else(invalid)?;
    let epoch = welcome
        .get("worker_recovery")
        .ok_or_else(invalid)?
        .uint_field::<u64>("service_epoch")?;
    let (session, original, pending) = match (restore, saved) {
        (CleanRestore::None, None) if welcome.get("observer_batch_digest").is_none() => {
            (welcome.uint_field("session")?, epoch, None)
        }
        (CleanRestore::PausedPaper, Some(file)) if prior == offered => {
            let resume = file.get("resume").ok_or_else(invalid)?;
            (
                resume.uint_field("owner_session")?,
                resume.uint_field("service_epoch")?,
                Some(digest(welcome, "observer_batch_digest")?),
            )
        }
        _ => return Err(invalid()),
    };
    let stream = enrollment.str_field("stream_id")?;
    let expected = contract(
        stream,
        &config.strategy_id,
        &config.manifest.digest().hex(),
        &config.program.digest().hex(),
        session,
        original,
    );
    let expected = if config.program.requires_external_strategy() {
        if !paused_fills::authorized(welcome, config) {
            return Err(invalid());
        }
        let callback = paused_fills::policy();
        let mut expected = expected.set("callback", callback.clone());
        let root = std::env::var_os("MYRMEON_PAPER_CALLBACK_ROOT").ok_or_else(invalid)?;
        let selection = PathBuf::from(root).join("fixture-sibling-pending");
        if selection.try_exists().map_err(|_| invalid())? {
            if callback != paused_fills::policy_for(true)
                || std::fs::read(selection).map_err(|_| invalid())? != b"between"
            {
                return Err(invalid());
            }
            expected = expected.set("coverage_policy", Json::str(SIBLING_COVERAGE));
        }
        expected
    } else {
        expected
    };
    if !managed
        || config.mode != Mode::Paper
        || paper_recovery_policy(&config.manifest) != "DETERMINISTIC_COMPONENTS"
        || !welcome.bool_field("durable_watermark_required")?
        || !welcome.bool_field("managed_ready_required")?
        || !welcome.bool_field("ordinary_paper_restart")?
        || session == 0
        || original == 0
        || pending.is_some() && original >= epoch
        || stream.strip_prefix("domain:").is_none_or(str::is_empty)
        || *enrollment != expected
    {
        return Err(invalid());
    }
    Ok(Some(Observer {
        state: enrollment.clone(),
        pending,
    }))
}

// Only a sealed projection crosses the process boundary. The Service owns
// history completeness and the enrollment. Never use the observation count
// as a market cursor or the accepted-decision position.
pub(crate) fn apply(
    prior: &Json,
    batch: &Json,
    pin: Digest,
    account: &Json,
    input: u64,
    accepted: u64,
) -> Result<Json> {
    if prior.str_field("schema")? != SCHEMA
        || prior.get("observation").is_some()
        || batch.canonical_bytes().len() > 256 << 10
        || Digest::of_json(batch) != pin
        || batch.get("contract") != Some(prior)
    {
        return Err(invalid());
    }
    let after = batch.get("after").ok_or_else(invalid)?;
    let through = batch.get("through").ok_or_else(invalid)?;
    let mut cursor = after.uint_field::<u64>("sequence")?;
    let epoch = prior.uint_field::<u64>("service_epoch")?;
    let mut last = digest(after, "event_id")?;
    let mut ids = BTreeSet::from([last]);
    let mut fills = BTreeSet::new();
    let mut terminals = BTreeSet::new();
    let mut observed = Vec::new();
    let rows = jsonutil::array(batch, "rows")?;
    if cursor == 0 || rows.is_empty() || rows.len() > 64 {
        return Err(invalid());
    }
    // The Service has proved the full domain interval and pinned this
    // batch. Only the two excluded headers cross the owner boundary. They
    // consume domain positions but never enter the strategy callback.
    let excluded = match (prior.get("coverage_policy"), batch.get("excluded")) {
        (None, None) => None,
        (Some(Json::Str(policy)), Some(list))
            if policy == SIBLING_COVERAGE
                && prior.get("callback") == Some(&paused_fills::policy_for(true)) =>
        {
            paused_fills::check_layout(rows, true)?;
            let headers = list
                .as_array()
                .filter(|a| a.len() == 2)
                .ok_or_else(invalid)?;
            Some(headers)
        }
        _ => return Err(invalid()),
    };
    for (i, row) in rows.iter().enumerate() {
        if i == 1 {
            if let Some(headers) = excluded {
                for (header, kind) in headers.iter().zip(["FILL_APPLIED", "ORDER_TERMINAL"]) {
                    header
                        .config_fields("excluded observation", &["sequence", "event_id", "kind"])?;
                    cursor = cursor.checked_add(1).ok_or_else(invalid)?;
                    if header.uint_field::<u64>("sequence")? != cursor
                        || header.str_field("kind")? != kind
                        || !ids.insert(digest(header, "event_id")?)
                    {
                        return Err(invalid());
                    }
                }
            }
        }
        cursor = cursor.checked_add(1).ok_or_else(invalid)?;
        last = digest(row, "event_id")?;
        if !ids.insert(last) {
            return Err(invalid());
        }
        let event = row.get("event").ok_or_else(invalid)?;
        paused_batch::projection(event, epoch, cursor)?;
        let order = digest(event, "order_id")?;
        match event.str_field("kind")? {
            "FILL_APPLIED"
                if !terminals.contains(&order) && fills.insert(digest(event, "fill_ref")?) => {}
            "ORDER_TERMINAL" if terminals.insert(order) => {}
            _ => return Err(invalid()),
        }
        observed.push(
            Json::object()
                .set("event_id", Json::str(last.hex()))
                .set("digest", Json::str(Digest::of_json(event).hex())),
        );
    }
    if cursor != through.uint_field::<u64>("sequence")? || last != digest(through, "event_id")? {
        return Err(invalid());
    }
    let result = Json::object()
        .set("pause_seal", Json::str(digest(batch, "pause_seal")?.hex()))
        .set(
            "closure_digest",
            Json::str(digest(batch, "closure_digest")?.hex()),
        )
        .set("after", after.clone())
        .set("through", through.clone())
        .set("input_cursor", Json::int(input as i64))
        .set("accepted_cursor", Json::int(accepted as i64))
        .set("account_digest", Json::str(Digest::of_json(account).hex()))
        .set("observed", Json::array(observed))
        .set("fills", Json::int(fills.len() as i64))
        .set("terminals", Json::int(terminals.len() as i64));
    let result = match excluded {
        Some(headers) => result.set("excluded", Json::array(headers.to_vec())),
        None => result,
    };
    Ok(prior.clone().set("observation", result))
}

pub(super) fn consume(
    enrolled: Option<&mut Observer>,
    message: &Json,
    account: &Json,
    input: u64,
    accepted: u64,
) -> Result<()> {
    match (enrolled, message.get("paused_observations")) {
        (None, None) => Ok(()),
        (Some(observer), Some(batch)) => {
            let pin = observer.pending.take().ok_or_else(invalid)?;
            observer.state = apply(&observer.state, batch, pin, account, input, accepted)?;
            Ok(())
        }
        _ => Err(invalid()),
    }
}

#[test]
fn paused_observer_requires_positive_coverage_for_an_unrelated_fill() {
    let prior = contract("domain:local", "alpha", "manifest", "program", 6, 1)
        .set("callback", paused_fills::policy_for(true))
        .set("coverage_policy", Json::str(SIBLING_COVERAGE));
    let tag = |n: u8| Json::str(Digest::of(&[n]).hex());
    let point = |seq: u8| {
        Json::object()
            .set("sequence", Json::int(seq.into()))
            .set("event_id", tag(seq))
    };
    let kinds = ["FILL_APPLIED", "ORDER_TERMINAL"];
    let first = point(12).set("kind", Json::str(kinds[0]));
    let last = point(13).set("kind", Json::str(kinds[1]));
    let excluded = Json::array(vec![first.clone(), last.clone()]);
    let make = |seq: u8, order, terminal: bool| {
        let mut event = Json::object()
            .set("kind", Json::str(kinds[usize::from(terminal)]))
            .set("epoch", Json::int(1))
            .set("sequence", Json::int(seq.into()))
            .set("order_id", tag(order))
            .set("time_ns", Json::int(47))
            .set(
                "report",
                Json::object()
                    .set(
                        "kind",
                        Json::str(if seq == 11 {
                            "PARTIALLY_FILLED"
                        } else {
                            "FILLED"
                        }),
                    )
                    .set("native_trade_id", Json::str(format!("t{seq}"))),
            );
        if !terminal {
            event = event.set("fill_ref", tag(100 + seq));
        }
        Json::object().set("event_id", tag(seq)).set("event", event)
    };
    let base = Json::object()
        .set("contract", prior.clone())
        .set("pause_seal", tag(3))
        .set("closure_digest", tag(4))
        .set("after", point(10))
        .set("through", point(17))
        .set(
            "rows",
            Json::array(vec![
                make(11, 1, false),
                make(14, 1, false),
                make(15, 1, true),
                make(16, 2, false),
                make(17, 2, true),
            ]),
        );
    let run = |p: &Json, b: &Json| apply(p, b, Digest::of_json(b), &Json::object(), 5, 9);
    let full = base.clone().set("excluded", excluded.clone());
    let stored = run(&prior, &full).unwrap();
    let result = stored.get("observation").unwrap();
    assert_eq!(result.get("excluded"), Some(&excluded));
    assert_eq!(jsonutil::array(result, "observed").unwrap().len(), 5);
    assert!(run(&prior, &base).is_err());
    let old = contract("domain:local", "alpha", "manifest", "program", 6, 1)
        .set("callback", paused_fills::policy_for(true));
    assert!(run(&old, &full.clone().set("contract", old.clone())).is_err());
    for bad in [
        vec![first.clone()],
        vec![last.clone(), first.clone()],
        vec![first.clone(), last.clone(), last.clone()],
        vec![first.clone().set("sequence", Json::int(11)), last.clone()],
        vec![first.clone().set("event_id", tag(14)), last.clone()],
        vec![first.clone(), last.clone().set("event_id", tag(12))],
        vec![first.clone().set("kind", Json::str(kinds[1])), last.clone()],
        vec![first.set("report", Json::object()), last],
    ] {
        assert!(run(&prior, &base.clone().set("excluded", Json::array(bad))).is_err());
    }
}

#[test]
fn paused_observer_is_bound_and_single_use() {
    let contract = contract("domain:local", "alpha", "manifest", "program", 6, 1);
    let tag = |n: u8| Json::str(Digest::of(&[n]).hex());
    let point = |n| {
        Json::object()
            .set("sequence", Json::int(n))
            .set("event_id", tag(n as u8))
    };
    let event = Json::object()
        .set("kind", Json::str("FILL_APPLIED"))
        .set("epoch", Json::int(1))
        .set("sequence", Json::int(11))
        .set("time_ns", Json::int(71))
        .set("order_id", tag(1))
        .set("fill_ref", tag(2))
        .set("report", Json::object());
    let rows = |event| {
        Json::array(vec![Json::object()
            .set("event_id", tag(11))
            .set("event", event)])
    };
    let batch = Json::object()
        .set("contract", contract.clone())
        .set("pause_seal", tag(3))
        .set("closure_digest", tag(4))
        .set("after", point(10))
        .set("through", point(11))
        .set("rows", rows(event.clone()));
    let account = Json::object();
    let frame = |batch| Json::object().set("paused_observations", batch);
    let pin = Digest::of_json(&batch);
    let new = || Observer {
        state: contract.clone(),
        pending: Some(pin),
    };
    let good = frame(batch.clone());
    assert!(consume(None, &good, &account, 4, 8).is_err());
    assert!(consume(Some(&mut new()), &Json::object(), &account, 4, 8).is_err());
    let mut original = new();
    consume(Some(&mut original), &good, &account, 4, 8).unwrap();
    let saved = original.state.clone();
    assert!(consume(Some(&mut original), &good, &account, 4, 8).is_err());
    assert_eq!(original.state, saved);
    assert!(apply(&saved, &batch, pin, &account, 4, 8).is_err());
    for changed in [
        batch.clone().set(
            "contract",
            contract.clone().set("owner_session", Json::int(7)),
        ),
        batch.clone().set("through", point(12)),
        batch
            .clone()
            .set("rows", rows(event.clone().set("sequence", Json::int(12)))),
        batch
            .clone()
            .set("rows", rows(event.clone().set("epoch", Json::int(2)))),
        batch.clone().set(
            "rows",
            rows(event.set("report", Json::object().set("account", Json::str("b")))),
        ),
    ] {
        assert!(apply(
            &contract,
            &changed,
            Digest::of_json(&changed),
            &account,
            4,
            8
        )
        .is_err());
        let mut observer = new();
        assert!(consume(Some(&mut observer), &frame(changed), &account, 4, 8).is_err());
        assert_eq!(observer.state, contract);
        assert!(consume(Some(&mut observer), &good, &account, 4, 8).is_err());
    }
}
