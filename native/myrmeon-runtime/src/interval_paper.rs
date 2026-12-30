//! Opt-in interval Worker for an isolated simulated venue.
mod group;
use crate::backtest::interval::{binding_key, book_key, field, invalid, project};
use crate::{jsonutil, protocol};
use myrmeon_core::strategy::interval::fingerprint;
use myrmeon_core::{
    component::CalculationPlan,
    error::Result,
    event::{Action, BuyBudget, DecisionProposal, MarketCut},
    fixed::{Bps, Cash, Price, Qty},
    ids::{
        ChannelId, DecisionKey, DecisionSlot, Digest, LogicalRunId, Mode, Product, Side,
        StrategyId, TriggerKey,
    },
    json::Json,
    market::{ChannelKind, MarketPayload, NormalizedMarketEvent, QualityStatus, SourceBinding},
    strategy::{
        builtins,
        interval::{Engine, Plan},
        StrategyManifest,
    },
};
use myrmeon_platform::{
    clock::boot_namespace,
    ipc::{handshake_client, read_frame, write_frame, PeerRole},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Instant,
};
use std::{
    net::{SocketAddr, TcpStream},
    sync::mpsc,
    time::Duration,
};

pub(crate) const INSTALL: &str = "INTERVAL_PAPER_INSTALL_V1";

#[derive(Debug, Clone, Copy)]
pub(crate) struct Terms {
    full: bool,
    tick: Price,
    fees: Bps,
}

impl Terms {
    pub fn encode(self, msg: Json) -> Json {
        msg.set("type", Json::str(protocol::INTERVAL_PAPER_ORDER))
            .set(
                "time_in_force",
                Json::str(if self.full { "FOK" } else { "FAK" }),
            )
            .set("tick", Json::str(self.tick.to_canonical()))
            .set("fee_bps", Json::int(self.fees.raw()))
    }

    pub fn decode(
        msg: &Json,
        product: Product,
        side: Side,
        limit: Price,
        qty: Qty,
        budget: Option<BuyBudget>,
        rate: Bps,
    ) -> Result<(Option<BuyBudget>, bool)> {
        let tick = Price::parse(msg.str_field("tick")?)?;
        if product != Product::PredictionClaim
            || side != Side::Buy
            || tick.raw() <= 0
            || limit.raw() % tick.raw() != 0
            || limit.raw() < tick.raw()
            || limit.raw() > 100000000 - tick.raw()
            || msg.int_field("fee_bps")? != rate.raw()
            || qty.is_zero() != budget.is_some()
        {
            return Err(invalid("Paper order terms mismatch"));
        }
        let full = match msg.str_field("time_in_force")? {
            "FAK" => false,
            "FOK" => true,
            _ => return Err(invalid("invalid Paper time in force")),
        };
        let budget = budget
            .map(|b| {
                if BuyBudget::fund(b.total, rate)? != b {
                    return Err(invalid("Paper reservation mismatch"));
                }
                b.on_prediction_grid(limit, tick)
            })
            .transpose()?;
        Ok((budget, full))
    }
}

pub(crate) struct Pin {
    group: Option<Box<group::Group>>,
    native: Option<myrmeon_core::native_order::NativeOrder>,
    native_asset: Option<String>,
    pub terms: Option<Terms>,
    budget: Option<BuyBudget>,
    min_qty: Qty,
    pub strategy: StrategyId,
    pub install: Json,
    pub used: bool,
    plan: Plan,
    plan_id: String,
    digest: Digest,
    pub bindings: Vec<SourceBinding>,
    book_ready: bool,
    pub target: SourceBinding,
    qty: Qty,
    tick: Price,
    max_price: Price,
    run: LogicalRunId,
}

pub(crate) fn local(addr: &str) -> bool {
    addr.parse::<SocketAddr>()
        .is_ok_and(|a| a.ip().is_loopback())
}

impl Pin {
    pub fn compile(spec: &Json, logical_run: &str) -> Result<Self> {
        if matches!(
            spec.str_field("schema")?,
            "interval-paper/3"
                | "interval-controlled/3"
                | "interval-controlled/2"
                | "interval-live/2" | "interval-live/3"
        ) {
            return Self::schedule(spec, logical_run);
        }
        let live = spec.str_field("schema")? == "interval-live/1";
        let controlled = live || spec.str_field("schema")? == "interval-controlled/1";
        let execution_mode = if live { "LIVE" } else { "LIVE_CONTROLLED" };
        if !controlled && spec.get("market").is_some() {
            return Err(invalid("unexpected market metadata"));
        }
        const KEYS: &[&str] = &[
            "market",
            "schema",
            "strategy",
            "plan",
            "bindings",
            "time_in_force",
            "tick",
            "step",
            "min_qty",
            "max_price",
            "fee_bps",
            "order_deadline_ns",
        ];
        if spec
            .as_object()
            .is_none_or(|obj| obj.keys().any(|k| !KEYS.contains(&k.as_str())))
        {
            return Err(invalid("unknown interval Paper option"));
        }
        let plan: Plan =
            serde_json::from_str(&field(spec, "plan")?.canonical_string()).map_err(invalid)?;
        let engine = Engine::compile(plan.clone()).map_err(invalid)?;
        let [rule] = plan.actions.as_slice() else {
            return Err(invalid("one interval Paper rule required"));
        };
        let v2 = match spec.str_field("schema")? {
            "interval-paper/1" => false,
            "interval-paper/2" | "interval-controlled/1" | "interval-live/1" => true,
            _ => return Err(invalid("unsupported interval Paper version")),
        };
        let full = match spec.str_field("time_in_force")? {
            "FAK" => false,
            "FOK" if v2 => true,
            _ => {
                return Err(invalid(
                    "v1 supports fixed-share FAK only; select interval-paper/2 for FOK",
                ))
            }
        };
        if !engine.eligible_for_timer()
            || !engine.strict()
            || plan.clock.late_budget_ns <= 0
            || (plan.clock.end_ns - plan.clock.start_ns - 1) / plan.clock.period_ns >= 1_000_000
            || rule.attempts != 1
        {
            return Err(invalid(
                "one strict timer attempt and positive late budget required",
            ));
        }
        let rate = if v2 {
            Bps::new(spec.int_field("fee_bps")?)?
        } else {
            if rule.total_pusd.is_some()
                || spec.get("fee_bps").is_some()
                || spec.get("order_deadline_ns").is_some()
            {
                return Err(invalid("budget and fee pins require interval-paper/2"));
            }
            Bps::new(0)?
        };
        let (qty, budget) = match (&rule.shares, &rule.total_pusd) {
            (Some(s), None) => (Qty::parse(s)?, None),
            (None, Some(s)) if v2 => (Qty::ZERO, Some(BuyBudget::fund(Cash::parse(s)?, rate)?)),
            _ => return Err(invalid("choose one of shares or total_pusd")),
        };
        let tick = Price::parse(spec.str_field("tick")?)?;
        let step = Qty::parse(spec.str_field("step")?)?;
        let min = Qty::parse(spec.str_field("min_qty")?)?;
        let max_price = Price::parse(spec.str_field("max_price")?)?;
        if tick.raw() <= 0
            || step.raw() <= 0
            || min.raw() <= 0
            || budget.is_none() && (qty < min || qty.raw() % step.raw() != 0)
            || budget.is_some() && step.raw() != 100
            || v2 && max_price.raw() > 100000000 - tick.raw()
            || max_price.raw() <= 0
            || max_price.raw() >= 100000000
            || max_price.raw() % tick.raw() != 0
        {
            return Err(invalid("invalid interval Paper price/quantity grid"));
        }
        let bindings = field(spec, "bindings")?
            .as_array()
            .ok_or_else(|| invalid("bindings"))?
            .iter()
            .map(SourceBinding::from_json)
            .collect::<Result<Vec<_>>>()?;
        let mut required = std::collections::BTreeSet::new();
        for (name, s) in &plan.sources {
            if name == &rule.target {
                if !s.binding.ends_with("/BOOK") || s.unit != "pUSD" || s.role != "target" {
                    return Err(invalid("interval Paper requires a pUSD execution BOOK"));
                }
                for suffix in ["_SNAPSHOT", "_DELTA"] {
                    required.insert(format!("{}{suffix}", s.binding));
                }
            } else if s.role != "read_only"
                || !required.insert(s.binding.clone())
                || s.binding.ends_with("/BOOK")
                || s.binding.contains("/BOOK_")
            {
                return Err(invalid("expected distinct non-book read-only sources"));
            }
        }
        let mut aliases = std::collections::BTreeSet::new();
        if bindings
            .iter()
            .any(|b| !required.remove(&binding_key(b)) || !aliases.insert(&b.alias))
            || !required.is_empty()
        {
            return Err(invalid("interval Paper subscription mismatch"));
        }
        let target = bindings
            .iter()
            .find(|b| {
                b.channel == ChannelKind::BookSnapshot && b.product == Product::PredictionClaim
            })
            .ok_or_else(|| invalid("prediction book required"))?
            .clone();
        let digest = Digest::of_json(spec);
        let strategy = StrategyId::new(spec.str_field("strategy")?)?;
        let mut manifest = StrategyManifest::component_plan_manifest(
            strategy.as_str(),
            &fingerprint(&plan),
            CalculationPlan::empty(),
            bindings.clone(),
            vec![],
            target.product,
            if budget.is_some() {
                vec!["READ_MARKET".into(), "PREDICTION_BUDGET_BUY".into()]
            } else {
                vec!["READ_MARKET".into(), "PREDICTION_IOC".into()]
            },
            &builtins::registry()?,
        )?;
        manifest.mode_compat = vec!["PAPER".into()];
        manifest.parameters_digest = digest;
        if v2 {
            manifest.order_deadline_ns = Some(spec.int_field("order_deadline_ns")?);
        }
        let mut native = None;
        let mut native_asset = None;
        let mut program = None;
        if controlled {
            use myrmeon_core::{
                native_order::NativeOrder,
                strategy::{Expr, Operand, Program, Rule, RuleAction},
            };
            let total = budget
                .ok_or_else(|| invalid("native immediate BUY requires total_pusd"))?
                .total;
            let market = bound_outcomes(field(spec, "market")?)?;
            let claim = market
                .into_iter()
                .find(|claim| claim.instrument == target.instrument)
                .ok_or_else(|| invalid("unbound controlled market"))?;
            if target.venue.as_str() != "polymarket" {
                return Err(invalid("controlled venue mismatch"));
            }
            if live {
                let row = field(spec, "market")?;
                let boundary = |key: &str| {
                    chrono::DateTime::parse_from_rfc3339(row.str_field(key)?)
                        .ok()
                        .and_then(|v| v.timestamp_nanos_opt())
                        .ok_or_else(|| invalid("missing official market boundary"))
                };
                if plan.clock.start_ns < boundary("eventStartTime")?
                    || plan.clock.end_ns > boundary("endDate")?
                    || row.bool_field("closed")?
                    || !row.bool_field("acceptingOrders")?
                    || !row.bool_field("enableOrderBook")?
                    || !row.bool_field("active")?
                {
                    return Err(invalid("interval outside approved active market"));
                }
            }
            native_asset = Some(claim.asset_id);
            let order = NativeOrder {
                order_type: spec.str_field("time_in_force")?.to_owned(),
                ..Default::default()
            };
            // This envelope authorizes the exact native shape. Its rule is inert
            // in the ordinary event engine. The sealed interval plan owns timing.
            let p = Program {
                rules: vec![Rule {
                    id: "interval-budget".into(),
                    when: Expr::Not(Box::new(Expr::Always)),
                    action: RuleAction::PlaceNative {
                        dynamic: None,
                        side: Side::Buy,
                        price: Some(Operand::Const(max_price.raw().into())),
                        quantity: None,
                        total_pusd: Some(Operand::Const(total.raw())),
                        reduce_only: false,
                        native_order: order.clone(),
                    },
                }],
            };
            manifest
                .authorized_capabilities
                .push(NativeOrder::CAPABILITY.into());
            manifest.native_program_digest = Some(p.digest());
            manifest.mode_compat = vec![execution_mode.into()];
            native = Some(order);
            program = Some(p.to_json());
        }
        manifest.verify()?;
        let mut install = protocol::message(INSTALL)
            .set("strategy", Json::str(strategy.as_str()))
            .set("logical_run", Json::str(logical_run))
            .set("mode", Json::str("PAPER"))
            .set(
                "execution_instrument",
                Json::str(target.instrument.as_str()),
            )
            .set("manifest", manifest.to_json())
            .set("interval_digest", Json::str(digest.hex()));
        if let Some(program) = program {
            install = install
                .set("program", program)
                .set("mode", Json::str(execution_mode));
        }
        Ok(Self {
            group: None,
            native,
            native_asset,
            terms: v2.then_some(Terms {
                full,
                tick,
                fees: rate,
            }),
            min_qty: min,
            budget,
            strategy,
            install,
            used: false,
            plan_id: fingerprint(&plan),
            plan,
            digest,
            bindings,
            book_ready: false,
            target,
            qty,
            tick,
            max_price,
            run: LogicalRunId::new(logical_run)?,
        })
    }

    pub fn check_lane(&self, c: &crate::service::ServiceConfig) -> Result<()> {
        self.check_group(c)?;
        let scope_ok = if let Some(asset) = &self.native_asset {
            let peer = c
                .polymarket
                .as_ref()
                .ok_or_else(|| invalid("missing controlled CLOB"))?;
            let rows = peer
                .config_array("claims")?
                .ok_or_else(|| invalid("missing controlled claims"))?;
            c.mode == self.mode()
                && match c.mode {
                    Mode::Live => {
                        c.live_config_digest.is_some()
                            && peer.str_field("adapter")? == "POLYMARKET_NATIVE_LIVE"
                    }
                    Mode::LiveControlled => {
                        peer.str_field("adapter")? == "POLYMARKET_NATIVE_LOOPBACK"
                            && local(peer.str_field("polygon_rpc_addr")?)
                    }
                    _ => false,
                }
                && rows.iter().any(|r| {
                    r.str_field("asset_id") == Ok(asset.as_str())
                        && r.str_field("tick_size").and_then(Price::parse) == Ok(self.tick)
                        && r.int_field("fee_upper_bps") == Ok(c.fee_bps.raw())
                })
        } else {
            c.mode == Mode::Paper && c.polymarket.is_none()
        };
        if !scope_ok
            || c.binance.is_some()
            || c.strategy_management.is_some()
            || match self.terms {
                None => !c.execution_authorizations.is_empty(),
                Some(terms) => {
                    let manifest = StrategyManifest::from_json(field(&self.install, "manifest")?)?;
                    terms.fees != c.fee_bps
                        || manifest
                            .order_deadline_ns
                            .is_none_or(|d| d > c.order_deadline_ns)
                        || !matches!(c.execution_authorizations.as_slice(),[g] if g.validate(&manifest).is_ok())
                }
            }
            || !local(&c.bind)
            || (c.mode != Mode::Live && !local(&c.venue_addr))
            || !local(&c.journal_addr)
            || c.instrument != self.target.instrument.as_str()
            || c.venue_name != self.target.venue.as_str()
            || c.product != self.target.product
            || c.quote != "pUSD"
            || !c
                .allocations
                .iter()
                .any(|(id, _, _)| id == self.strategy.as_str())
        {
            return Err(invalid("interval execution requires a matching static lane, adapter, grants and allocation"));
        }
        Ok(())
    }

    // Only a verified snapshot can establish or restore continuity. A valid delta
    // may preserve it. A gap can arrive on the typed event path without a cut.
    pub fn observe(&mut self, events: &[NormalizedMarketEvent], cut: bool) {
        if let Some(group) = &mut self.group {
            group.observe(events, cut);
            return;
        }
        for event in events {
            if event.binding.venue != self.target.venue
                || event.binding.instrument != self.target.instrument
                || event.binding.product != self.target.product
                || book_key(&event.binding).is_none()
            {
                continue;
            }
            if event.continuity.status != QualityStatus::Complete || !cut {
                self.book_ready = false;
            } else if matches!(
                &event.payload,
                MarketPayload::Book {
                    is_snapshot: true,
                    ..
                }
            ) {
                self.book_ready = true;
            }
        }
    }

    // The signed cut ticket remains mandatory. The grid can only shorten its life.
    pub fn timing(&self, p: &DecisionProposal, msg: &Json, now: i64) -> Option<(i64, i64)> {
        let t = msg.int_field("interval_ns").ok()?;
        let clock = &self.plan.clock;
        let first = clock.start_ns.checked_add(clock.phase_ns)?;
        let r = &self.plan.actions[0];
        let id = fingerprint(&(
            &self.plan_id,
            &self.plan.session,
            &r.target,
            &r.group,
            "BUY",
            t,
            1u32,
        ));
        let (venue, instrument, product, price) = match (self.budget, p.actions.as_slice()) {
            (
                None,
                [Action::PlaceIoc {
                    venue,
                    instrument,
                    product,
                    price,
                    side: Side::Buy,
                    qty,
                }],
            ) if *qty == self.qty => (venue, instrument, product, price),
            (
                Some(b),
                [Action::BuyFakBudget {
                    venue,
                    instrument,
                    product,
                    price,
                    total,
                }],
            ) if self.native.is_none() && *total == b.total => {
                let executable = b.on_prediction_grid(*price, self.tick).ok()?;
                if executable.max_principal < price.mul_qty_ceil(self.min_qty).ok()? {
                    return None;
                }
                (venue, instrument, product, price)
            }
            (
                Some(b),
                [Action::PlaceNative {
                    venue,
                    instrument,
                    product,
                    side: Side::Buy,
                    price,
                    qty,
                    total_pusd: Some(total),
                    reduce_only: false,
                    native_order,
                }],
            ) if self.native.as_ref() == Some(native_order)
                && qty.is_zero()
                && *total == b.total
                && b.on_prediction_grid(*price, self.tick).ok()?.max_principal
                    >= price.mul_qty_ceil(self.min_qty).ok()? =>
            {
                (venue, instrument, product, price)
            }
            _ => return None,
        };
        let cut = &p.cut_ref;
        let age = self.plan.sources[&r.target].max_age_ns;
        if self.used
            || !self.book_ready
            || t < first
            || t >= clock.end_ns
            || t > now
            || (t - first) % clock.period_ns != 0
            || p.trigger_key.canonical_occurrence_key != id
            || p.trigger_key.schedule_digest != self.digest
            || p.trigger_key.scope != cut.scope
            || p.trigger_key.mode != self.mode()
            || p.logical_run != self.run
            || p.trigger_key.logical_run != self.run
            || venue != &self.target.venue
            || instrument != &self.target.instrument
            || *product != self.target.product
            || *price > self.max_price
            || price.raw() <= 0
            || price.raw() % self.tick.raw() != 0
            || cut.logical_time.ticks_ns >= t
            || cut.available_at_ns >= t
            || cut.received_at_ns >= t
        {
            return None;
        }
        let expiry = clock
            .end_ns
            .min(t.checked_add(clock.late_budget_ns)?)
            .min(cut.original_deadline_ns)
            .min(cut.received_at_ns.checked_add(age)?)
            .min(cut.occurred_at_ns?.checked_add(age)?);
        expiry
            .checked_sub(now)
            .filter(|v| *v > 0)
            .map(|remaining| (t, remaining))
    }
}

impl Pin {
    fn mode(&self) -> Mode {
        if self.install.str_field("mode") == Ok("LIVE") {
            Mode::Live
        } else if self.native.is_some() {
            Mode::LiveControlled
        } else {
            Mode::Paper
        }
    }
    fn proposal(&self, t: i64, a: &Json, cut: &MarketCut, ticket: &Json, rev: u64) -> Result<Json> {
        let id = a.str_field("intent_id")?;
        let trigger = TriggerKey {
            mode: self.mode(),
            logical_run: self.run.clone(),
            scope: cut.cut_ref.scope.clone(),
            schedule_digest: self.digest,
            channel: ChannelId::new("interval")?,
            canonical_occurrence_key: id.into(),
        };
        let proposal = DecisionProposal {
            decision_key: DecisionKey {
                strategy_id: self.strategy.clone(),
                strategy_version: self.plan_id.clone(),
                trigger_digest: trigger.digest(),
                predecessor_revision: rev,
                decision_slot: DecisionSlot(1),
            },
            trigger_key: trigger,
            cut_ref: cut.cut_ref.clone(),
            predecessor_revision: rev,
            state_before_ref: Digest::of_json(field(a, "before")?),
            proposed_state_after_ref: Digest::of_json(a),
            dependencies: vec![protocol::execution_price_ref(cut, self.target.product)],
            actions: vec![
                if let (Some(order), Some(b)) = (&self.native, self.budget) {
                    Action::PlaceNative {
                        venue: cut.venue.clone(),
                        instrument: cut.instrument.clone(),
                        product: self.target.product,
                        side: Side::Buy,
                        price: Price::parse(a.str_field("limit")?)?,
                        qty: Qty::ZERO,
                        total_pusd: Some(b.total),
                        reduce_only: false,
                        native_order: order.clone(),
                    }
                } else if let Some(b) = self.budget {
                    Action::BuyFakBudget {
                        venue: cut.venue.clone(),
                        instrument: cut.instrument.clone(),
                        product: self.target.product,
                        price: Price::parse(a.str_field("limit")?)?,
                        total: b.total,
                    }
                } else {
                    Action::PlaceIoc {
                        venue: cut.venue.clone(),
                        instrument: cut.instrument.clone(),
                        product: self.target.product,
                        side: Side::Buy,
                        price: Price::parse(a.str_field("limit")?)?,
                        qty: self.qty,
                    }
                },
            ],
            position_guard: None,
            perp_options: vec![],
            strategy_instance: self.strategy.clone(),
            logical_run: self.run.clone(),
            auth_generation: u64::try_from(field(ticket, "payload")?.int_field("generation")?)
                .map_err(invalid)?,
        };
        Ok(protocol::proposal_message(&proposal)
            .set("interval_ns", Json::int(t))
            .set("order_validity", ticket.clone()))
    }
}

pub fn worker() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let config = PathBuf::from(
        std::env::args_os()
            .nth(2)
            .ok_or("missing interval Paper config")?,
    );
    let c = jsonutil::load(&config)?;
    let addr = c.str_field("service_addr")?;
    let cmd = std::env::args().nth(1).ok_or("interval command")?;
    let live = matches!(cmd.as_str(), "--interval-live" | "--interval-live-manifest");
    if !local(addr) || live != (c.str_field("mode")? == "LIVE") {
        return Err("explicit interval mode mismatch or non-local service".into());
    }
    let mut pin = Pin::compile(field(&c, "interval_paper")?, c.str_field("logical_run")?)?;
    if c.str_field("mode")? != pin.mode().as_str() {
        return Err("interval mode mismatch".into());
    }
    if cmd.ends_with("-manifest") {
        let manifest = StrategyManifest::from_json(field(&pin.install, "manifest")?)?;
        println!(
            "{}",
            serde_json::json!({"strategy_id":pin.strategy.as_str(),"strategy_version":pin.plan_id,
            "manifest_digest":manifest.digest().hex(),"program_digest":pin.install.get("program").map(|p|Digest::of_json(p).hex()),"spec_digest":pin.digest.hex(),"order_deadline_ns":manifest.order_deadline_ns})
        );
        return Ok(());
    }
    crate::installed_selection::require_writer();
    crate::cpu_affinity::child_startup(crate::cpu_affinity::Role::Backend, &config)?;
    let mut engine = Engine::compile(pin.plan.clone())?;
    let path = Path::new(c.str_field("attempt_file")?);
    let existing_attempt=path.try_exists()?;
    let paired=matches!((pin.mode(),field(&c,"interval_paper")?.str_field("schema")?),
        (Mode::LiveControlled,"interval-controlled/3")|(Mode::Live,"interval-live/3"));
    if existing_attempt && !paired {
        return Err("prior interval attempt: reconcile before reuse".into());
    }
    let boot = boot_namespace(Path::new(c.str_field("boot_file")?))?;
    let mut socket = TcpStream::connect(addr)?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    handshake_client(
        &mut socket,
        PeerRole::Worker,
        c.str_field("token")?,
        &boot,
        pin.strategy.as_str(),
    )?;
    write_frame(&mut socket, &pin.install)?;
    let welcome = read_frame(&mut socket)?;
    if protocol::kind(&welcome)? != protocol::WORKER_INSTALLED {
        return Err(welcome.canonical_string().into());
    }
    let resume_from = welcome.config_int("controlled_resume_from_ns")?;
    let epoch_path;
    let path=if resume_from.is_some(){
        let epoch=field(&welcome,"worker_recovery")?.int_field("service_epoch")?;
        let mut name=path.as_os_str().to_owned();
        if let Some(session)=welcome.config_int("series_rejoin_session")? {
            if !paired || epoch<1 || session<=0 {return Err("invalid rejoin identity".into())}
            name.push(format!(".epoch-{epoch}.session-{session}"));
        }else{
            if epoch<=1{return Err("missing recovery epoch".into())}
            name.push(format!(".epoch-{epoch}"));
        }
        epoch_path=std::path::PathBuf::from(name);
        if epoch_path.try_exists()?{return Err("prior attempt in recovered epoch".into())}
        epoch_path.as_path()
    }else{
        if existing_attempt{return Err("prior interval attempt: reconcile before reuse".into())}
        path
    };
    if resume_from.is_some() {
        if !paired
        {
            return Err("invalid interval resume".into());
        }
        let ready = protocol::message("WORKER_RECOVERY_READY")
            .set(
                "manifest_digest",
                field(&welcome, "manifest_digest")?.clone(),
            )
            .set(
                "auth_generation",
                field(&welcome, "auth_generation")?.clone(),
            )
            .set("outcome", Json::str("APPROVED_REINITIALIZATION"));
        write_frame(&mut socket, &ready)?;
    } else if !field(&welcome, "worker_recovery")?.bool_field("first_start")? {
        return Err("interval attempt history requires reconciliation".into());
    }
    socket.set_read_timeout(None)?;
    let mut stream = socket.try_clone()?;
    let (tx, rx) = mpsc::sync_channel(256);
    std::thread::spawn(move || {
        while let Ok(msg) = read_frame(&mut stream) {
            if tx.send(msg).is_err() {
                break;
            }
        }
    });
    if let Some(file) = c.get("ready_file") {
        let ready = Json::object().set("status",Json::str("READY"))
            .set("pid",Json::int(i64::from(std::process::id())))
            .set("plan_id",Json::str(&pin.plan_id));
        jsonutil::save(Path::new(file.as_str().ok_or("invalid Worker ready_file")?), &ready)?;
    }
    println!(
        "{}",
        protocol::message("INTERVAL_READY")
            .set("plan_id", Json::str(&pin.plan_id))
            .canonical_string()
    );
    if let Some(group) = pin.group.take() {
        return group.run(&pin.plan_id, path, socket, rx, resume_from);
    }
    let mut book = None;
    let mut rev = 0;
    let mut waiting = None;
    let mut last = BTreeMap::new();
    let mut producers = BTreeMap::new();
    let mut outstanding = None;
    let mut pending: Option<Json> = None;
    let wall = jsonutil::now_ns();
    let origin = Instant::now();
    loop {
        let now = wall
            .checked_add(i64::try_from(origin.elapsed().as_nanos())?)
            .ok_or("clock overflow")?;
        let mut candidate = None;
        let calculation_start = now;
        engine.advance(now, Some(now), false, |tick| {
            let mut tick = tick;
            tick["calculation_start_ns"] = serde_json::json!(calculation_start);
            tick["calculation_end_ns"] =
                serde_json::json!(i64::try_from(origin.elapsed().as_nanos())
                    .ok()
                    .and_then(|ns| wall.checked_add(ns)));
            println!("{tick}");
            if tick["actions"][0]["intent_id"].is_string() {
                candidate = Some(tick);
            }
        })?;
        if let Some(tick) = candidate {
            let a = &tick["actions"][0];
            let (cut, ticket) = book.as_ref().ok_or("interval book missing")?;
            let msg = pin.proposal(
                tick["t"].as_i64().ok_or("decision time")?,
                &Json::parse(&a.to_string())?,
                cut,
                ticket,
                rev,
            )?;
            // Only the isolated Worker waits for the durable one-shot fence.
            // Loss before or after the IPC write never permits a blind retry.
            let mut fence = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)?;
            use std::io::Write;
            fence.write_all(field(&msg, "proposal")?.canonical_bytes().as_slice())?;
            fence.sync_all()?;
            let key = protocol::proposal_from(&msg)?.decision_key.as_string();
            write_frame(&mut socket, &msg)?;
            let submitted = wall
                .checked_add(i64::try_from(origin.elapsed().as_nanos())?)
                .ok_or("clock overflow")?;
            println!(
                "{}",
                serde_json::json!({"type":if pin.mode()==Mode::Live {"LIVE_SUBMITTED"} else if pin.native.is_some() { "CONTROLLED_SUBMITTED" } else { "PAPER_SUBMITTED" },"ipc_written_ns":submitted,"intent_id":a["intent_id"],"decision_key":key,"t":tick["t"],
                    "time_in_force":if pin.terms.is_some_and(|terms| terms.full) { "FOK" } else { "FAK" },
                    "shares":a["shares"],"total_pusd":a["total_pusd"],"limit":a["limit"]})
            );
            outstanding = Some(key);
            waiting = Some(Instant::now() + Duration::from_secs(8));
        }
        if let Some(msg) = pending.take() {
            let kind = protocol::kind(&msg)?;
            match kind {
                protocol::DECISION_RECEIPT => {
                    if outstanding.take() != Some(protocol::receipt_from(&msg)?.decision_key) {
                        return Err("unexpected Paper decision receipt".into());
                    }
                    println!("{}", msg.canonical_string());
                    waiting = None;
                }
                "ERROR" => return Err(msg.canonical_string().into()),
                protocol::MARKET_CUT | protocol::MARKET_EVENT => {
                    let cut = if kind == protocol::MARKET_CUT {
                        let cut = MarketCut::from_json(field(&msg, "cut")?)?;
                        if cut.venue != pin.target.venue || cut.instrument != pin.target.instrument
                        {
                            return Err("wrong execution book".into());
                        }
                        Some(cut)
                    } else {
                        None
                    };
                    rev = u64::try_from(field(&msg, "account")?.int_field("economic_revision")?)?;
                    let mut events = vec![];
                    let mut target = false;
                    for row in field(&msg, "events")?.as_array().ok_or("events")? {
                        let e = NormalizedMarketEvent::from_json(row)?;
                        e.validate()?;
                        let b = pin
                            .bindings
                            .iter()
                            .find(|b| binding_key(b) == binding_key(&e.binding))
                            .ok_or("unbound source")?;
                        if e.available_at_ns > now
                            || e.received_at_ns > e.available_at_ns
                            || e.schema_version != b.schema_version
                            || e.kind != b.channel
                            || e.binding.alias != b.alias
                            || e.binding.authorized_scope != b.authorized_scope
                            || e.digest().hex() != row.str_field("digest")?
                        {
                            return Err("invalid interval input identity or timestamp".into());
                        }
                        let name = pin
                            .plan
                            .sources
                            .iter()
                            .find(|(_, s)| {
                                s.binding == binding_key(b)
                                    || Some(&s.binding) == book_key(b).as_ref()
                            })
                            .ok_or("route")?
                            .0;
                        let producer = (
                            e.source_generation,
                            e.provenance.clone(),
                            e.rules_version.clone(),
                            e.logical_time.timeline_id.clone(),
                        );
                        if producers
                            .entry(name.clone())
                            .or_insert_with(|| producer.clone())
                            != &producer
                        {
                            return Err("interval Paper producer changed; rewarm required".into());
                        }
                        let identity = (e.source_generation, e.source_sequence);
                        if let Some((prior, hash)) =
                            last.insert(name.clone(), (identity, e.digest()))
                        {
                            if prior == identity && hash == e.digest() {
                                continue;
                            }
                            if prior >= identity {
                                return Err("conflicting interval input".into());
                            }
                        }
                        let is_target = name == &pin.plan.actions[0].target;
                        target |= is_target;
                        let ask = cut.as_ref().and_then(|b| b.asks.first()).map(|l| l.price);
                        let mut event = project(&pin.plan, name, &e, ask)?;
                        event.available_at_ns = Some(now);
                        events.push(event);
                    }
                    if target {
                        book = match cut {
                            Some(cut) => Some((cut, field(&msg, "order_validity")?.clone())),
                            None => None,
                        };
                    } else if cut.is_some() && !events.is_empty() {
                        return Err("missing book proof".into());
                    }
                    events
                        .sort_by(|a, b| (&a.source, a.seq, &a.id).cmp(&(&b.source, b.seq, &b.id)));
                    for event in events {
                        engine.ingest(event)?;
                    }
                }
                _ => {}
            }
        }
        let now = wall
            .checked_add(i64::try_from(origin.elapsed().as_nanos())?)
            .ok_or("clock overflow")?;
        let delay = match (engine.next_ns(), waiting) {
            (_, Some(end)) if Instant::now() >= end => {
                return Err("interval receipt unknown, reconcile".into())
            }
            (Some(t), _) => {
                Duration::from_nanos((t - now).max(0) as u64).min(Duration::from_millis(250))
            }
            (None, Some(end)) => end.saturating_duration_since(Instant::now()),
            (None, None) => break,
        };
        match rx.recv_timeout(delay) {
            Ok(msg) => pending = Some(msg),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return Err("interval service disconnected".into()),
        }
    }
    Ok(())
}

// The position ledger embeds the condition and outcome, even in a local
// simulation. Never infer a guaranteed pair from arbitrary opaque token IDs.
pub(crate) fn bound_outcomes(market: &Json) -> Result<Vec<crate::polymarket::OutcomeAsset>> {
    let rows = crate::polymarket::market_outcomes(market)?;
    for row in &rows {
        if row.version != crate::polymarket::MarketVersion::PositionManager {
            return Err(invalid(
                "interval binding requires verifiable V2 position identifiers",
            ));
        }
        crate::polymarket::v2_condition(row)?;
    }
    Ok(rows)
}
