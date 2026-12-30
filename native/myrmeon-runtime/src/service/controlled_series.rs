//! Rolling registration and opt-in restart of the exact approved series.
//! Ordinary Live lanes retain manual recovery.
use super::*;
#[cfg(feature = "polymarket-native")]
#[path = "series_reader.rs"]
mod series_reader;
pub(super) fn policy(c: &ServiceConfig) -> Option<String> {
    let r = c.recovery.as_ref()?;
    let v = c.polymarket.as_ref()?;
    let spec = c.interval_paper.as_ref()?;
    let [grant] = c.execution_authorizations.as_slice() else {
        return None;
    };
    if c.mode != Mode::LiveControlled
        || !c.allow_auto_recovery
        || r.str_field("interval_resume") != Ok("CONTROLLED_NEXT_WINDOW")
        || v.str_field("adapter") != Ok("POLYMARKET_NATIVE_LOOPBACK")
        || spec.str_field("schema") != Ok("interval-controlled/3")
        || !crate::interval_paper::local(&c.bind)
        || !crate::interval_paper::local(&c.journal_addr)
        || !crate::interval_paper::local(v.str_field("addr").ok()?)
        || !crate::interval_paper::local(v.str_field("polygon_rpc_addr").ok()?)
        || !r
            .get("pg")?
            .str_field("host")
            .ok()?
            .parse::<std::net::IpAddr>()
            .ok()?
            .is_loopback()
        || r.str_field("account_witness").is_err()
        || r.str_field("venue_tape").is_err()
        || Digest::parse_hex(&grant.authorization_ref).is_err()
    {
        return None;
    }
    Some(grant.authorization_ref.clone())
}
pub(super) fn live_waiting(rt: &Runtime) -> bool {
    rt.config.mode == Mode::Live
        && rt.restore.epoch > 1
        && rt.stopped
        && rt.send_control == "AWAITING_SEND_GRANT"
        && !rt.config.stop_file.try_exists().unwrap_or(true)
        && rt.config.rolling_source.is_some()
        && rt.config.live_config_digest.is_some()
        && rt
            .config
            .interval_paper
            .as_ref()
            .is_some_and(|s| s.str_field("schema") == Ok("interval-live/3"))
}
pub(super) fn managed(c: &ServiceConfig) -> bool {
    c.rolling_source
        .as_ref()
        .is_some_and(|s| s.str_field("series_reader") == Ok("PUBLIC_READ_ONLY"))
}
fn live_auto(c: &ServiceConfig) -> bool {
    c.mode == Mode::Live
        && managed(c)
        && c.allow_auto_recovery
        && crate::interval_paper::local(&c.bind)
        && crate::interval_paper::local(&c.journal_addr)
        && c.recovery
            .as_ref()
            .is_some_and(|r| r.str_field("interval_resume") == Ok("LIVE_NEXT_WINDOW"))
        && protection::watching(c) == Ok(true)
}
pub(super) fn awaiting_window(rt: &Runtime) -> bool {
    live_waiting(rt)
        || (rt.config.mode == Mode::LiveControlled
            && managed(&rt.config)
            && rt.restore.epoch > 1
            && rt.stopped
            && rt.send_control == "AWAITING_SEND_GRANT"
            && policy(&rt.config).is_some()
            && !rt.config.stop_file.try_exists().unwrap_or(true))
}
fn safe(rt: &Runtime, strategy: &StrategyId) -> bool {
    if rt.restore.epoch <= 1
        || !(rt.config.mode == Mode::LiveControlled && policy(&rt.config).is_some()
            || live_waiting(rt))
        || !rt.stopped
        || rt.send_control != "AWAITING_SEND_GRANT"
        || rt.restore.previous_writer.is_none()
        || rt.restore.current_writer.is_none()
        || !rt.economic_restore_complete
        || rt.core().is_stopped()
        || rt.core().has_unresolved_settlement()
        || rt.core().has_pending_prediction_redemptions()
        || rt.stopped_strategies.contains(strategy)
        || rt.config.stop_file.try_exists().unwrap_or(true)
        || !rt.restart_grants.is_empty()
        || rt.journal.durable_prefix() != rt.core().seq()
        || rt.gateway_disconnected
        || rt.backpressure
        || journal_admission_blocked(rt)
        || !rt.groups.is_empty()
        || !rt
            .config
            .execution_authorizations
            .iter()
            .any(|grant| &grant.strategy_id == strategy)
    {
        return false;
    }
    rt.restore.diagnostics.as_ref().is_some_and(|d| {
        let now = rt.authority.utc_now_ns();
        d.str_field("account_authority") == Ok("EXTERNAL")
            && d.str_field("account_witness_digest").is_ok()
            && d.get("account_coverage")
                .and_then(|a| a.int_field("through_ns").ok())
                .is_some_and(|t| {
                    t <= now
                        && (now.saturating_sub(t) <= 30_000_000_000
                            || (live_auto(&rt.config)
                                && t >= rt.start_wall.saturating_sub(30_000_000_000)
                                && rt.protection.restart_matched(rt)))
                })
    })
}
// A surviving economic owner retains its original pin, budget, attempts and orders.
// Reattachment does not consume or mint a Service restart authorization.
pub(super) struct WorkerOwner {
    pub(super) id: u64,
    generation: u64,
    pub(super) rejoined: bool,
}
fn enabled(c: &ServiceConfig) -> bool {
    managed(c) && (live_auto(c) || (policy(c).is_some() && protection::watching(c) == Ok(true)))
}
pub(super) fn worker_safe(rt: &Runtime, strategy: &StrategyId) -> bool {
    !rt.stopped
        && !rt.core().is_stopped()
        && !rt.gateway.is_stopped()
        && !rt.gateway.is_strategy_stopped(strategy)
        && !rt.stopped_strategies.contains(strategy)
        && rt.economic_restore_complete
        && !rt.gateway_disconnected
        && !rt.backpressure
        && !rt.historical_read_pending
        && !journal_admission_blocked(rt)
        && rt.pending_series.is_empty()
        && rt.journal.durable_prefix() == rt.core().seq()
        && !rt.core().has_unresolved_settlement()
        && !rt.core().has_pending_prediction_redemptions()
        && !rt.core().capital_domain_uncertain()
        && rt.protection.restart_matched(rt)
        && (rt.config.mode != Mode::Live || rt.gateway.strategy_lease_active(strategy))
}

pub(super) fn worker_rejoin(rt: &Runtime, strategy: &StrategyId, msg: &Json) -> Option<i64> {
    let owner = rt.series_worker.as_ref()?;
    let pin = rt.interval_paper.as_ref()?;
    if &pin.strategy != strategy
        || pin.install != *msg
        || !enabled(&rt.config)
        || rt.worker_by_strategy.contains_key(strategy)
        || rt.sessions.contains_key(&owner.id)
        || owner.generation != rt.core().auth_generation()
        || rt.config.stop_file.try_exists().unwrap_or(true)
        || !worker_safe(rt, strategy)
        || rt
            .core()
            .orders()
            .any(|(_, order)| rt.core().order_obligation_open(order))
    {
        return None;
    }
    pin.next_worker_window(rt.authority.utc_now_ns())
}

pub(super) fn installed(
    rt: &mut Runtime,
    strategy: &StrategyId,
    id: u64,
    rejoin: Option<i64>,
    welcome: Json,
) -> Json {
    if !enabled(&rt.config)
        || !rt
            .interval_paper
            .as_ref()
            .is_some_and(|p| &p.strategy == strategy)
    {
        return welcome;
    }
    rt.series_worker = Some(WorkerOwner {
        id,
        generation: rt.core().auth_generation(),
        rejoined: rejoin.is_some(),
    });
    let Some(start) = rejoin else { return welcome };
    rt.interval_paper
        .as_mut()
        .unwrap()
        .advance_recovery_cut(rt.authority.utc_now_ns().max(start - 1));
    #[cfg(feature = "polymarket-native")]
    if let Some(state) = &rt.rolling {
        state
            .reader_refresh
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    rt.diagnostics.append(
        rt.config.status_file.with_extension("management.log"),
        &Json::object()
            .set("event", Json::str("SERIES_WORKER_REATTACHED"))
            .set("session", Json::int(id as i64))
            .set("first_window_ns", Json::int(start))
            .set("epoch", Json::int(rt.restore.epoch as i64)),
    );
    welcome.set("series_rejoin_session", Json::int(id as i64))
}
pub(super) fn prepare(rt: &mut Runtime, strategy: &StrategyId, msg: &Json) -> Option<i64> {
    if !safe(rt, strategy) || rt.worker_by_strategy.contains_key(strategy) {
        return None;
    }
    let pin = rt.interval_paper.as_mut()?;
    if pin.strategy != *strategy || pin.used || pin.install != *msg {
        return None;
    }
    pin.restore_pair_orders(rt.domains.core(&rt.risk_domain)?, rt.authority.utc_now_ns())
        .ok()
}
pub(super) fn ready(rt: &mut Runtime, strategy: &StrategyId, id: u64) {
    let live = rt.config.mode == Mode::Live;
    if !(rt.config.mode == Mode::LiveControlled || live_auto(&rt.config))
        || !safe(rt, strategy)
        || rt.worker_by_strategy.get(strategy) != Some(&id)
        || !rt
            .interval_paper
            .as_ref()
            .is_some_and(|p| p.used && &p.strategy == strategy)
    {
        return;
    }
    let Some(session) = rt.sessions.get(&id) else {
        return;
    };
    let (Some(manifest), Some(program)) = (session.manifest_digest, session.program_digest) else {
        return;
    };
    let current = rt.core().auth_generation();
    if session.reader_closed.load(std::sync::atomic::Ordering::Acquire)
        || session.ready_generation != Some(current)
        || session.installed_auth_generation != Some(current)
    {
        return;
    }
    if managed(&rt.config) {
        let [grant] = rt.config.execution_authorizations.as_slice() else {
            return;
        };
        if &grant.strategy_id != strategy
            || grant.manifest_digest != manifest
            || !fresh_execution_source(rt, session)
            || rt.core().capital_domain_uncertain()
            || rt.protection.uncertain(rt)
        {
            return;
        }
        if (live || protection::watching(&rt.config).unwrap_or(true))
            && !rt.protection.restart_matched(rt)
        {
            return;
        }
        if live
            && (!rt.gateway.strategy_lease_active(strategy)
                || rt.config.live_programs.get(strategy) != Some(&program)
                || rt
                    .config
                    .live_config_digest
                    .is_none_or(|digest| grant.authorization_ref != digest.hex()))
        {
            return;
        }
        rt.interval_paper
            .as_mut()
            .unwrap()
            .advance_recovery_cut(rt.authority.utc_now_ns());
    }
    let Some(next) = current.checked_add(1) else {
        return;
    };
    install_scoped_restart(rt, strategy, manifest, program, next, true);
    if let Some(owner) = rt.series_worker.as_mut().filter(|w| w.id == id) {
        owner.generation = next;
    }
    rt.sessions.get_mut(&id).unwrap().ready_generation = Some(next);
    if managed(&rt.config) {
        rt.protection.refresh_after_restart();
        let receipt = Json::object()
            .set("event", Json::str("SERIES_NEXT_WINDOW_AUTHORIZED"))
            .set("epoch", Json::int(rt.restore.epoch as i64))
            .set("generation", Json::int(next as i64))
            .set("manifest", Json::str(manifest.hex()))
            .set("program", Json::str(program.hex()))
            .set("strategy", Json::str(strategy.as_str()))
            .set("time_ns", Json::int(rt.authority.utc_now_ns()));
        rt.diagnostics.append(
            rt.config.status_file.with_extension("management.log"),
            &receipt,
        );
    }
    write_status(rt);
}

// Worker readiness, fresh books and trusted account observations can arrive in any order.
pub(super) fn check_resume(rt: &mut Runtime) {
    if !rt.stopped
        || rt.restore.epoch <= 1
        || !managed(&rt.config)
        || rt.send_control != "AWAITING_SEND_GRANT"
    {
        return;
    }
    let Some(pin) = rt.interval_paper.as_ref().filter(|pin| pin.used) else {
        return;
    };
    let Some(&id) = rt.worker_by_strategy.get(&pin.strategy) else {
        return;
    };
    let strategy = pin.strategy.clone();
    ready(rt, &strategy, id)
}

#[cfg(feature = "polymarket-native")]
pub(super) mod rolling {
    use super::*;
    use crate::interval_paper::Pin;
    use crate::interval_rollover::authority;
    use crate::polymarket::transport::Transport;
    use myrmeon_core::core::IntervalPair;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Window {
        spec: Json,
        claims: Json,
        pair: IntervalPair,
        pin: Pin,
        sources: Vec<MarketSource>,
        proof: String,
    }
    struct Delivery {
        spec: Json,
        bindings: Vec<SourceBinding>,
    }
    pub(in crate::service) struct State {
        pub(in crate::service) reader_token: Option<String>,
        service_addr: String,
        venue: Arc<Transport>,
        inbox: mpsc::Receiver<Option<Window>>,
        pending: Option<Window>,
        restored: Vec<Window>,
        deferred_books: Vec<(IntervalPair, Json)>,
        pub(super) reader_refresh: Arc<std::sync::atomic::AtomicU64>,
        delivered: Vec<Delivery>,
        cancel: Arc<AtomicBool>,
        pub(in crate::service) awaiting: bool,
    }
    impl Drop for State {
        fn drop(&mut self) {
            self.cancel.store(true, Ordering::Release);
        }
    }
    fn derive(src: &Json, index: i64, proof: String) -> Result<Window> {
        let full = authority::derive_window(src, index, &proof)
            .map_err(|e| EconError::InvalidInput(e.to_string()))?;
        let spec = full
            .get("interval_paper")
            .ok_or(EconError::Unsupported("rolling spec"))?
            .clone();
        let pin = Pin::compile(&spec, src.str_field("logical_run")?)?;
        let pair = pin.rolling_pair()?;
        let claims = full
            .get("venue")
            .and_then(|v| v.get("claims"))
            .ok_or(EconError::Unsupported("rolling claims"))?
            .clone();
        let sources: Vec<_> =
            parse_market_sources(&full, "polymarket", Product::PredictionClaim, "")?
                .into_iter()
                .filter(|s| {
                    s.venue == "polymarket"
                        && s.product == Product::PredictionClaim
                        && pair
                            .instruments
                            .iter()
                            .any(|id| id.as_str() == s.instrument)
                })
                .collect();
        if sources.len() != 2 {
            return Err(EconError::Unsupported("rolling source scope"));
        }
        Ok(Window {
            spec,
            pin,
            pair,
            claims,
            sources,
            proof,
        })
    }
    pub(in crate::service) struct Replay {
        restored: Vec<Window>,
        next_index: i64,
    }

    /// Derive each past window only from the sealed series and its durable
    /// proof. Discovery and opening-inventory checks belong to future slots.
    pub(in crate::service) fn replay(
        c: &ServiceConfig,
        core: &EconomicCore,
        markets: &mut crate::polymarket::transport::MarketRegistry,
    ) -> Result<Option<Replay>> {
        let Some(src) = c.rolling_source.as_ref() else {
            if !core.rolling_proofs().is_empty() {
                return Err(EconError::Unsupported("missing rolling authority"));
            }
            return Ok(None);
        };
        let p = src.get("series_authority")
            .ok_or(EconError::Unsupported("missing rolling authority"))?;
        let first = p.int_field("first_ns")?;
        let period = p.int_field("period_ns")?;
        let mut next_index = 1;
        let mut restored = Vec::new();
        for (pair, proof) in core.rolling_proofs() {
            let n = pair.start_ns.checked_sub(first).and_then(|d| d.checked_div(period))
                .ok_or(EconError::Unsupported("invalid restored rolling period"))?;
            let w = derive(src, n, proof.clone())?;
            if w.pair != *pair || n < next_index {
                return Err(EconError::Unsupported("restored rolling claim mismatch"));
            }
            markets.restore_pair(pair, &w.claims, c.fee_bps)?;
            restored.push(w);
            next_index = n + 1;
        }
        Ok(Some(Replay { restored, next_index }))
    }

    pub(in crate::service) fn open(
        c: &ServiceConfig,
        venue: Arc<Transport>,
        replay: Option<Replay>,
        service_addr: String,
    ) -> Result<Option<State>> {
        let Some(src) = c.rolling_source.clone() else {
            return Ok(None);
        };
        let p = src.get("series_authority")
            .ok_or(EconError::Unsupported("missing rolling authority"))?;
        let first = p.int_field("first_ns")?;
        let period = p.int_field("period_ns")?;
        let count = p.int_field("count")?;
        let Replay { restored, next_index: mut index } = replay
            .ok_or(EconError::Unsupported("missing verified rolling claims"))?;
        let (tx, inbox) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let discovery_venue = venue.clone();
        std::thread::Builder::new()
            .name("series-discovery".into())
            .spawn(move || {
                let mut waiting = false;
                while index < count && !stop.load(Ordering::Acquire) {
                    let at = first + index * period;
                    let now = jsonutil::now_ns();
                    if now >= at + period {
                        index += 1;
                        continue;
                    }
                    if now >= at - period {
                        if let Some(window) = authority::discover(&src, index)
                            .ok()
                            .and_then(|proof| derive(&src, index, proof).ok())
                            .filter(|w| {
                                discovery_venue
                                    .verify_rolling_opening(&w.pair, &w.claims)
                                    .is_ok()
                            })
                        {
                            if tx.send(Some(window)).is_err() {
                                break;
                            }
                            index += 1;
                            waiting = false;
                            continue;
                        }
                        if !waiting && tx.send(None).is_err() {
                            break;
                        }
                        waiting = true;
                    }
                    let delay = if now >= at - period
                        && (src.str_field("mode") == Ok("LIVE")
                            || src.str_field("controlled_discovery") == Ok("PUBLIC_READ_ONLY"))
                    {
                        2000
                    } else {
                        100
                    };
                    std::thread::sleep(Duration::from_millis(delay));
                }
            })
            .map_err(|_| EconError::Unsupported("rolling discovery thread"))?;
        let reader_token = if managed(c) {
            let mut random = [0u8; 32];
            getrandom::fill(&mut random)
                .map_err(|_| EconError::Unsupported("Reader identity unavailable"))?;
            Some(Digest::of(&random).hex())
        } else {
            None
        };
        Ok(Some(State {
            reader_token,
            service_addr,
            venue,
            inbox,
            pending: None,
            restored,
            deferred_books: Vec::new(),
            reader_refresh: Default::default(),
            delivered: vec![],
            cancel,
            awaiting: false,
        }))
    }
    pub(in crate::service) fn poll(rt: &mut Runtime) -> Result<()> {
        if !rt.economic_restore_complete
            || (rt.stopped && !super::awaiting_window(rt))
            || rt.core().is_stopped()
            || journal_admission_blocked(rt)
        {
            return Ok(());
        }
        let Some(state) = rt.rolling.as_mut().filter(|s| s.pending.is_none()) else {
            return Ok(());
        };
        let Ok(msg) = state.inbox.try_recv() else {
            return Ok(());
        };
        let Some(w) = msg else {
            state.awaiting = true;
            write_status(rt);
            return Ok(());
        };
        if rt.authority.utc_now_ns() >= w.pair.end_ns {
            return Ok(());
        }
        if rt
            .core_mut()
            .queue_discovered_pair(w.pair.clone(), w.proof.clone())
            .is_err()
        {
            rt.rolling.as_mut().unwrap().awaiting = true;
            write_status(rt);
            return Ok(());
        }
        rt.rolling.as_mut().unwrap().pending = Some(w);
        Ok(())
    }
    fn notify(rt: &mut Runtime, id: u64, from: usize) -> Result<()> {
        let Some(state) = &rt.rolling else {
            return Ok(());
        };
        for row in &state.delivered[from..] {
            let session = rt
                .sessions
                .get_mut(&id)
                .ok_or(EconError::Unsupported("missing rolling Worker"))?;
            for b in &row.bindings {
                if session.subscription_aliases.insert(b.alias.clone()) {
                    session.subscriptions.push(b.clone());
                    session.subscription_channels.insert(b.channel);
                } else if !session.subscriptions.contains(b) {
                    return Err(EconError::Unsupported("conflicting source alias"));
                }
            }
            if !send_to_id(
                &rt.sessions,
                id,
                &protocol::message("INTERVAL_PAIR_EXTENSION").set("spec", row.spec.clone()),
            ) {
                return Err(EconError::Unsupported("rolling Worker delivery failed"));
            }
        }
        Ok(())
    }
    pub(in crate::service) fn catch_up(
        rt: &mut Runtime,
        id: u64,
        strategy: &StrategyId,
    ) -> Result<()> {
        if rt
            .interval_paper
            .as_ref()
            .is_some_and(|pin| &pin.strategy == strategy)
        {
            notify(rt, id, 0)?;
            // The first complete snapshot must reach the installed Worker.
            // Waiting here would block ingress, so only start the supervisors.
            if let Some(state) = &mut rt.rolling {
                let deferred = std::mem::take(&mut state.deferred_books);
                for (pair, claims) in deferred {
                    let state = rt.rolling.as_ref().unwrap();
                    super::series_reader::subscribe(
                        rt,
                        &state.service_addr,
                        &pair,
                        &claims,
                        state.cancel.clone(),
                    )?;
                }
            }
        }
        Ok(())
    }
    fn activate(rt: &mut Runtime, w: Window) -> Result<()> {
        let strategy = w.pin.strategy.clone();
        rt.domains
            .extend_controlled_pair(&rt.risk_domain, &strategy, &w.pair)?;
        let bindings = w.pin.bindings.clone();
        rt.interval_paper
            .as_mut()
            .ok_or(EconError::Unsupported("missing pin"))?
            .append_window(w.pin)?;
        rt.authorized_sources.extend(w.sources.clone());
        rt.config.market_sources.extend(w.sources);
        for id in &w.pair.instruments {
            protection::loss::published(rt, id)?;
        }
        let state = rt.rolling.as_mut().unwrap();
        let index = state.delivered.len();
        state.delivered.push(Delivery {
            spec: w.spec,
            bindings,
        });
        state.awaiting = false;
        if let Some(id) = rt.worker_by_strategy.get(&strategy).copied() {
            notify(rt, id, index)?;
        } else {
            if state.reader_token.is_some() && w.pair.end_ns > jsonutil::now_ns() {
                state.deferred_books.push((w.pair, w.claims));
            }
            return Ok(());
        }
        let state = rt.rolling.as_ref().unwrap();
        super::series_reader::subscribe(
            rt,
            &state.service_addr,
            &w.pair,
            &w.claims,
            state.cancel.clone(),
        )
    }
    pub(in crate::service) fn restore(rt: &mut Runtime) -> Result<()> {
        if let Some(state) = rt.rolling.as_mut().filter(|s| s.reader_token.is_some()) {
            let opening = rt
                .interval_paper
                .as_ref()
                .ok_or(EconError::Unsupported("missing opening"))?
                .rolling_pair()?;
            let claims = rt
                .config
                .polymarket
                .as_ref()
                .and_then(|v| v.get("claims"))
                .ok_or(EconError::Unsupported("missing claims"))?;
            state.deferred_books.push((opening, claims.clone()));
        }
        if let Some(state) = &mut rt.rolling {
            for w in std::mem::take(&mut state.restored) {
                activate(rt, w)?;
            }
        }
        Ok(())
    }
    pub(in crate::service) fn released(rt: &mut Runtime) -> Result<()> {
        let Some(state) = rt.rolling.as_mut() else {
            return Ok(());
        };
        let w = state
            .pending
            .take()
            .ok_or(EconError::Unsupported("missing staged window"))?;
        state.venue.extend_rolling(&w.pair, &w.claims)?;
        protection::registered_pair(rt);
        activate(rt, w)?;
        write_status(rt);
        Ok(())
    }
}
