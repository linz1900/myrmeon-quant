//! Bind a validated, account-free observation to one private simulation profile.
//! Discovery checks the matching inputs without running the installed rules.
use super::{bad, field, Digest, Json, Result, Session};
use crate::Mode;

/// The caller validates the reference with `local_series::observe` and gates
/// execution on FRESH. The returned program contains the private account and
/// bindings. Never publish it as a discovery response.
pub fn catalog_program(
    reference: &Json,
    simulation: &Json,
    mode: Mode,
) -> Result<(Json, Option<&'static str>)> {
    if !matches!(mode, Mode::Backtest | Mode::Paper) {
        return Err(bad("unsupported local simulation mode"));
    }
    simulation.config_fields(
        "covered profile",
        &["schema", "source", "account", "model", "bindings"],
    )?;
    let account = field(simulation, "account")?;
    let source = field(reference, "source")?;
    let execution = field(simulation, "source")?;
    let expected_source = Json::object()
        .set("scope", Json::str("local:simulation"))
        .set("alias", field(source, "alias")?.clone())
        .set("generation", field(source, "generation")?.clone());
    if reference.str_field("schema")? != "local-session-inspection/1"
        || source.str_field("scope")? != "local:reference"
        || simulation.str_field("schema")? != "local-covered-profile/1"
        || simulation.str_field("model")? != "levels-ioc/1"
        || execution != &expected_source
        || account.str_field("schema")? != "local-delivery/1"
        || account.get("mode").is_some()
        || field(account, "max_age_ns")? != field(source, "max_age_ns")?
        || field(account, "calendar")? != field(reference, "calendar")?
    {
        return Err(bad("covered profile differs from observation"));
    }

    // Delivery adds only the settlement delay and fee policy to the observed
    // terms. Venue and quote belong to the whole account in this schema.
    let listings = account
        .config_array("listings")?
        .filter(|rows| rows.len() == 1)
        .ok_or(bad("one covered listing required"))?;
    let mut terms = listings[0].clone();
    if let Json::Object(fields) = &mut terms {
        fields.remove("days");
        fields.remove("fee");
        fields.remove("tier_basis");
    }
    let terms = terms
        .set("venue", field(account, "venue")?.clone())
        .set("quote", field(account, "quote")?.clone());
    if &terms != field(reference, "terms")? {
        return Err(bad("covered listing differs from observation"));
    }

    let rows = reference
        .config_array("rows")?
        .filter(|rows| rows.len() <= 1024)
        .ok_or(bad("covered program book count"))?;
    let as_of = reference.int_field("as_of_ns")?;
    let bindings = field(simulation, "bindings")?;
    let template = Json::object()
        .set("schema", Json::str("local-covered-program/2"))
        .set("source", execution.clone())
        .set(
            "account",
            account.clone().set("mode", Json::str(mode.as_str())),
        )
        .set("model", field(simulation, "model")?.clone())
        .set("bindings", bindings.clone());
    let mut session = Session::open(&template)?;

    // All bindings observe this one listing. Every post-warmup book produces
    // exactly one disposition per eligible binding, including NO_ORDER.
    let mut blocked = None;
    let terms = session
        .account
        .contract
        .listings
        .values()
        .next()
        .ok_or(bad("covered listing"))?;
    let mut decisions = 0;
    for binding in bindings.as_array().ok_or(bad("covered bindings"))? {
        let warmup = binding.uint_field::<usize>("warmup_samples")?;
        decisions += rows.len().saturating_sub(warmup);
        // The choice of action remains private to the strategy. Cover every
        // potential admission and every arrival that could legally fill.
        let delay = binding.int_field("delay_ns")?;
        for row in rows.iter().skip(warmup) {
            let at = row.int_field("visible_ns")?;
            if !terms.fees.effective_at(at) {
                blocked.get_or_insert("FEE_UNAVAILABLE");
            }
            let arrival = at.checked_add(delay).ok_or(bad("arrival overflow"))?;
            let covered = terms.calendar.at(arrival).and_then(|session_at_arrival| {
                if session_at_arrival.require_depth(at).is_err() {
                    return Ok(());
                }
                let due = terms.calendar.delivery_ns(arrival, terms.days)?;
                session.account.contract.check_clock(due)
            });
            if covered.is_err() {
                blocked.get_or_insert("DELIVERY_UNAVAILABLE");
            }
        }
    }
    if decisions > 512 {
        return Err(bad("covered decision limit"));
    }

    // Exercise the same clock, sequence, session and depth checks as the
    // executable stream. Never call apply_inner, react, or a Worker here.
    let mut events = Vec::with_capacity(rows.len() + 1);
    for row in rows {
        if row.get("type").is_some() {
            return Err(bad("unexpected event in observation"));
        }
        session.clock(row.int_field("visible_ns")?)?;
        let event = row.clone().set("type", Json::str("BOOK"));
        session.book(&event)?;
        events.push(event);
    }
    let advance = !events.is_empty() && as_of > session.now;
    session.clock(as_of)?;
    if advance {
        if events.len() == 1024 {
            return Err(bad("covered program clock exceeds event limit"));
        }
        events.push(
            Json::object()
                .set("type", Json::str("CLOCK"))
                .set("at_ns", Json::int(as_of)),
        );
    }
    // Empty inputs still validate the profile, but cannot open a stream.
    let header = Json::object()
        .set("schema", Json::str("local-covered-stream/1"))
        .set("template", template.clone())
        .set("count", Json::int(events.len() as i64));
    let program = template.set("events", Json::array(events));
    if program.canonical_bytes().len() > 1 << 20 || header.canonical_bytes().len() > 1 << 20 {
        return Err(bad("covered program tape limit"));
    }
    Ok((program, blocked))
}

/// Recover the frozen catalog program at its original cut. After that cut the
/// only admissible inputs are delivery clocks. No peer, order or new book.
pub fn settle_catalog_program(program: &Json, previous: Digest, clocks: &[i64]) -> Result<Json> {
    // Keep the economic clock history separate from the immutable market
    // tape. Even a full 1,024-event catalog must be able to deliver.
    const MAX_CLOCKS: usize = 1023;
    let (next, history) = clocks.split_last().ok_or(bad("missing delivery clock"))?;
    let events = program
        .config_array("events")?
        .filter(|rows| (1..=1024).contains(&rows.len()))
        .ok_or(bad("invalid delivery prefix"))?;
    if history.len() > MAX_CLOCKS
        || program.str_field("schema")? != "local-covered-program/2"
        || program.str_field("model")? != "levels-ioc/1"
    {
        return Err(bad("expected dated strategy"));
    }
    let original = program.canonical_bytes();
    if original.len() > 1 << 20 {
        return Err(bad("delivery tape limit"));
    }
    let input = Digest::of(&original);
    let mut session = Session::open(program)?;
    for (index, event) in events.iter().enumerate() {
        session.apply(event, index)?;
    }
    if !session.arrivals.is_empty() || session.account.pending.is_empty() {
        return Err(bad("expected pending delivery without queued arrivals"));
    }
    let advance = |s: &mut Session, index: usize, at: i64| -> Result<()> {
        if at <= s.now || index >= MAX_CLOCKS || s.account.pending.is_empty() {
            return Err(bad("invalid delivery clock"));
        }
        let event = Json::object()
            .set("type", Json::str("CLOCK"))
            .set("at_ns", Json::int(at));
        s.apply(&event, events.len() + index)?;
        // Leave room for the value date. A rejected inspection cannot leave
        // the caller holding a published prefix with no valid continuation.
        if index + 1 == MAX_CLOCKS && !s.account.pending.is_empty() {
            return Err(bad("last delivery clock must complete settlement"));
        }
        Ok(())
    };
    let report = |s: &Session, times: &[i64]| -> Result<Json> {
        let pin = if times.is_empty() {
            input
        } else {
            let history = Json::object()
                .set("schema", Json::str("local-delivery-clocks/1"))
                .set("program", Json::str(input.hex()))
                .set(
                    "clocks_ns",
                    Json::array(times.iter().copied().map(Json::int).collect()),
                );
            Digest::of_json(&history)
        };
        let count = events.len() + times.len();
        s.report(pin, count, count)
    };
    for (index, &at) in history.iter().enumerate() {
        advance(&mut session, index, at)?;
    }
    let prior = report(&session, history)?;
    if Digest::of_json(&prior) != previous {
        return Err(bad("previous delivery result changed"));
    }
    // A repeated time returns the witnessed state even after the last posting.
    if *next == session.now {
        return Ok(prior);
    }
    advance(&mut session, history.len(), *next)?;
    report(&session, clocks)
}
