//! Local strategy proposals are advisory. The owner verifies them against its
//! current view and validates the receipt acknowledgement before publishing.
//! The child never receives an account ledger or a future book.
use super::*;
use crate::VenueId;

pub trait ProgramPeer {
    fn exchange(&mut self, request: &Json) -> Result<Json>;
}

impl Programs {
    pub(in crate::delivery::matching) fn private_states(&self) -> Result<Json> {
        let mut rows = Vec::new();
        for binding in &self.bindings {
            let bytes = binding.state.to_bytes();
            rows.push(Json::parse(
                std::str::from_utf8(&bytes).map_err(|_| bad("worker state"))?,
            )?);
        }
        Ok(Json::array(rows))
    }

    fn pins(&self) -> Json {
        Json::array(
            self.bindings
                .iter()
                .map(|b| Json::str(b.state.digest().hex()))
                .collect(),
        )
    }
}

fn view(slot: usize, account: AccountView) -> Json {
    let amount = |n| Json::str(Cash::from_raw(n).to_canonical());
    Json::object()
        .set("slot", Json::int(slot as i64))
        .set("cash_free", amount(account.cash_free))
        .set("base_free", amount(account.base_free))
        .set("position", amount(account.position))
}

fn observation(
    after: Digest,
    index: usize,
    now: i64,
    cut: Option<&MarketCut>,
    views: &[(usize, AccountView)],
) -> Json {
    Json::object()
        .set("schema", Json::str("covered-observation/1"))
        .set("after_sha256", Json::str(after.hex()))
        .set("through", Json::int((index + 1) as i64))
        .set("now_ns", Json::int(now))
        .set("cut", cut.map_or(Json::Null, MarketCut::to_json))
        .set(
            "views",
            Json::array(views.iter().map(|&(i, v)| view(i, v)).collect()),
        )
}

type Offers = Vec<(usize, Vec<CashIntent>)>;

fn proposal(request: &Json, offers: &[(usize, Vec<CashIntent>)], actors: &Programs) -> Json {
    let rows = offers
        .iter()
        .map(|(slot, intents)| {
            let orders = intents
                .iter()
                .map(|i| {
                    Json::object()
                        .set("side", Json::str(i.side.as_str()))
                        .set("qty", Json::str(i.qty.to_canonical()))
                        .set("price", Json::str(i.price.to_canonical()))
                })
                .collect();
            Json::object()
                .set("slot", Json::int(*slot as i64))
                .set("intents", Json::array(orders))
        })
        .collect();
    actors
        .with_fee_digest(Json::object())
        .set("schema", Json::str("covered-proposal/1"))
        .set(
            "observation_sha256",
            Json::str(Digest::of_json(request).hex()),
        )
        .set("offers", Json::array(rows))
        .set("states", actors.pins())
}

fn receipt(pin: Digest, statuses: Vec<Json>) -> Json {
    Json::object()
        .set("schema", Json::str("covered-receipt/1"))
        .set("proposal_sha256", Json::str(pin.hex()))
        .set("statuses", Json::array(statuses))
}

fn acknowledgement(request: &Json, actors: &Programs) -> Json {
    actors
        .with_fee_digest(Json::object())
        .set("schema", Json::str("covered-ack/1"))
        .set("receipt_sha256", Json::str(Digest::of_json(request).hex()))
        .set("states", actors.pins())
}

pub(in crate::delivery::matching) fn pause_request(after: Digest, through: usize) -> Json {
    Json::object()
        .set("schema", Json::str("covered-pause/1"))
        .set("after_sha256", Json::str(after.hex()))
        .set("through", Json::int(through as i64))
}

pub(in crate::delivery::matching) fn paused(
    actors: &Programs,
    after: Digest,
    through: usize,
) -> Json {
    pause_request(after, through)
        .set("schema", Json::str("covered-paused/1"))
        .set("receipt_cursor", Json::int(through as i64))
        .set("states", actors.pins())
}

fn rows<'a>(value: &'a Json, key: &'static str) -> Result<&'a [Json]> {
    field(value, key)?
        .as_array()
        .map(|a| a.as_slice())
        .ok_or(bad("covered worker array"))
}

pub(in crate::delivery::matching) struct Link<'a> {
    peer: &'a mut dyn ProgramPeer,
    chain: &'a mut Digest,
}

impl<'a> Link<'a> {
    pub(in crate::delivery::matching) fn new(
        peer: &'a mut dyn ProgramPeer,
        chain: &'a mut Digest,
    ) -> Self {
        Self { peer, chain }
    }

    pub(super) fn propose(
        &mut self,
        actors: &mut Programs,
        mode: Mode,
        cut: Option<&MarketCut>,
        index: usize,
        now: i64,
        views: &[(usize, AccountView)],
    ) -> Result<Offers> {
        let request = observation(*self.chain, index, now, cut, views);
        let response = self.peer.exchange(&request)?;
        let expected = actors.observe(mode, cut, views)?;
        if response != proposal(&request, &expected, actors) {
            return Err(bad("covered worker proposal mismatch"));
        }
        *self.chain = Digest::of_json(&response);
        let mut proposals = Vec::new();
        for row in rows(&response, "offers")? {
            let mut intents = Vec::new();
            for raw in rows(row, "intents")? {
                intents.push(CashIntent {
                    side: Side::parse(raw.str_field("side")?)?,
                    qty: Qty::parse(raw.str_field("qty")?)?,
                    price: Price::parse(raw.str_field("price")?)?,
                });
            }
            proposals.push((row.uint_field("slot")?, intents));
        }
        Ok(proposals)
    }

    pub(super) fn fee(self, actors: &Programs, notice: Json) -> Result<()> {
        let request = Json::object()
            .set("schema", Json::str("covered-fee-observation/1"))
            .set("after_sha256", Json::str(self.chain.hex()))
            .set("change", notice);
        let response = self.peer.exchange(&request)?;
        if response != proposal(&request, &[], actors) {
            return Err(bad("covered Worker fee mismatch"));
        }
        *self.chain = Digest::of_json(&response);
        self.receipt(actors, actors.decisions.len())
    }

    pub(super) fn receipt(self, actors: &Programs, first: usize) -> Result<()> {
        let outcomes = actors.decisions[first..]
            .iter()
            .map(|d| field(d, "status").cloned())
            .collect::<Result<Vec<_>>>()?;
        let request = receipt(*self.chain, outcomes);
        let reply = self.peer.exchange(&request)?;
        if reply != acknowledgement(&request, actors) {
            return Err(bad("covered worker receipt mismatch"));
        }
        *self.chain = Digest::of_json(&reply);
        Ok(())
    }
}

/// A pure native Worker session. The input and accepted cursors advance
/// independently. No operation in this type owns funds or submits orders.
pub struct ProgramWorker {
    actors: Programs,
    mode: Mode,
    generation: u64,
    scope: ScopeId,
    venue: VenueId,
    through: usize,
    total: usize,
    now: i64,
    chain: Digest,
    pending: Option<Offers>,
    failed: bool,
}

impl ProgramWorker {
    pub fn open(doc: &Json) -> Result<Self> {
        doc.config_fields(
            "covered worker",
            &[
                "schema",
                "header_sha256",
                "program_schema",
                "bindings",
                "states",
                "fee_states",
                "fee_orders",
                "mode",
                "venue",
                "alias",
                "generation",
                "through",
                "count",
                "now_ns",
                "prefix",
            ],
        )?;
        let mode = Mode::parse(doc.str_field("mode")?)?;
        let through = doc.uint_field::<usize>("through")?;
        let total = doc.uint_field::<usize>("count")?;
        let generation = doc.uint_field::<u64>("generation")?;
        let now = doc.int_field("now_ns")?;
        let bindings = rows(doc, "bindings")?;
        let states = rows(doc, "states")?;
        if !matches!(mode, Mode::Paper | Mode::Backtest)
            || doc.str_field("schema")? != "covered-install/1"
            || !(1..=1024).contains(&total)
            || through >= total
            || generation == 0
            || now < 0
            || !(1..=32).contains(&bindings.len())
            || bindings.len() != states.len()
        {
            return Err(bad("invalid covered worker installation"));
        }
        for key in ["header_sha256", "prefix"] {
            let raw = doc.str_field(key)?;
            if Digest::parse_hex(raw)?.hex() != raw {
                return Err(bad("worker digest"));
            }
        }
        let entry_exit = match doc.str_field("program_schema")? {
            "local-covered-program/1" => false,
            "local-covered-program/2" | "local-covered-program/3" => true,
            _ => return Err(bad("worker program schema")),
        };
        let mut actors = Programs::from_definitions(bindings, entry_exit)?;
        for (actor, raw) in actors.bindings.iter_mut().zip(states) {
            let bytes = raw.canonical_bytes();
            let state = WorkerState::from_bytes(&bytes)?;
            if state.schema != "myrmeon-state/1"
                || state.to_bytes() != bytes
                || state.samples > through as u64
                || state.accepted_cursor > through as u64
                || state.last_apply_sequence != state.samples
                || state.samples == 0 && state != actor.state
                || state.samples > 0 && state.last_source_generation != generation
                || state.samples <= actor.warmup && state.accepted_cursor != 0
                || !(0..=i64::MAX as i128).contains(&state.ema_fast)
                || !(0..=i64::MAX as i128).contains(&state.ema_slow)
            {
                return Err(bad("worker private state frontier"));
            }
            actor.state = state;
        }
        actors.restore_fees(doc, through)?;
        Ok(Self {
            actors,
            mode,
            generation,
            scope: ScopeId::new(doc.str_field("alias")?)?,
            venue: VenueId::new(doc.str_field("venue")?)?,
            through,
            total,
            now,
            chain: Digest::of_json(doc),
            pending: None,
            failed: false,
        })
    }

    pub fn exchange(&mut self, request: &Json) -> Result<Json> {
        if self.failed || self.through >= self.total {
            self.failed = true;
            return Err(bad("worker session closed"));
        }
        self.failed = true;
        if self.through > 0
            && self.pending.is_none()
            && request == &pause_request(self.chain, self.through)
        {
            let proof = paused(&self.actors, self.chain, self.through);
            self.total = self.through;
            self.failed = false;
            return Ok(proof);
        }
        let reply = if let Some(offers) = self.pending.take() {
            self.receive(request, offers)?
        } else if request.str_field("schema")? == "covered-fee-observation/1" {
            request.config_fields(
                "covered fee observation",
                &["schema", "after_sha256", "change"],
            )?;
            let change = field(request, "change")?;
            let now = change.int_field("at_ns")?;
            if now < self.now || request.str_field("after_sha256")? != self.chain.hex() {
                return Err(bad("fee observation predecessor"));
            }
            self.actors.apply_fee(change, self.through)?;
            self.pending = Some(vec![]);
            self.now = now;
            proposal(request, &[], &self.actors)
        } else {
            self.propose(request)?
        };
        self.chain = Digest::of_json(&reply);
        self.failed = false;
        Ok(reply)
    }

    fn propose(&mut self, request: &Json) -> Result<Json> {
        let now = request.int_field("now_ns")?;
        let cut = match field(request, "cut")? {
            Json::Null => None,
            raw => {
                let cut = MarketCut::from_json(raw)?;
                cut.validate()?;
                let r = &cut.cut_ref;
                if cut.venue != self.venue
                    || r.scope != self.scope
                    || r.source_generation != self.generation
                    || r.available_at_ns != now
                    || r.logical_time.ticks_ns != now
                    || r.occurred_at_ns
                        .is_none_or(|n| n < 0 || n > r.received_at_ns)
                    || r.received_at_ns > now
                    || r.original_deadline_ns < now
                    || cut.last_price.is_some()
                    || cut.bids.is_empty()
                    || cut.asks.is_empty()
                {
                    return Err(bad("worker observation scope"));
                }
                Some(cut)
            }
        };
        let supplied = rows(request, "views")?;
        let mut views = Vec::new();
        for (slot, binding) in self.actors.bindings.iter().enumerate() {
            let Some(cut) = cut.as_ref().filter(|c| c.instrument == binding.listing) else {
                continue;
            };
            if cut.cut_ref.apply_sequence != binding.state.samples + 1 {
                return Err(bad("worker book sequence"));
            }
            let row = supplied
                .get(views.len())
                .ok_or(bad("missing worker view"))?;
            let read = |key| -> Result<i128> {
                let n = Cash::parse(row.str_field(key)?)?.raw();
                if n < 0 {
                    return Err(bad("negative covered balance"));
                }
                Ok(n)
            };
            views.push((
                slot,
                AccountView {
                    cash_free: read("cash_free")?,
                    base_free: read("base_free")?,
                    position: read("position")?,
                    ..Default::default()
                },
            ));
        }
        if now < self.now
            || observation(self.chain, self.through, now, cut.as_ref(), &views) != *request
        {
            return Err(bad("worker observation predecessor"));
        }
        let offers = self.actors.observe(self.mode, cut.as_ref(), &views)?;
        let response = proposal(request, &offers, &self.actors);
        self.now = now;
        self.pending = Some(offers);
        Ok(response)
    }

    fn receive(&mut self, request: &Json, offers: Offers) -> Result<Json> {
        let statuses = rows(request, "statuses")?;
        if statuses.len() != offers.len() || receipt(self.chain, statuses.to_vec()) != *request {
            return Err(bad("worker receipt identity"));
        }
        for ((slot, intents), status) in offers.into_iter().zip(statuses) {
            match (intents.len(), status.as_str()) {
                (0, Some("NO_ORDER")) | (1, Some("QUEUED")) => {
                    self.actors.bindings[slot].state.accepted_cursor = (self.through + 1) as u64;
                    if status.as_str() == Some("QUEUED") {
                        self.actors.remember_order(slot, self.through + 1)?;
                    }
                }
                (
                    1,
                    Some("BELOW_STEP" | "RISK_LIMIT" | "FROZEN" | "INELIGIBLE" | "INSUFFICIENT"),
                )
                | (2, Some("CONFLICTING_INTENTS")) => {}
                _ => return Err(bad("invalid covered disposition")),
            }
        }
        self.through += 1;
        Ok(acknowledgement(request, &self.actors))
    }

    pub fn finish(self) -> Result<()> {
        if self.failed || self.pending.is_some() || self.through != self.total {
            return Err(bad("unfinished covered worker"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strategy::{Expr, Rule};

    fn opened() -> ProgramWorker {
        let rules = Program {
            rules: vec![Rule {
                id: "hold".into(),
                when: Expr::Always,
                action: RuleAction::NoOrder,
            }],
        };
        let binding = Json::object()
            .set("strategy", Json::str("alpha"))
            .set("listing", Json::str("stock"))
            .set("base", Json::str("AAPL"))
            .set("quote", Json::str("USD"))
            .set("fast", Json::int(2))
            .set("slow", Json::int(4))
            .set("delay_ns", Json::int(0))
            .set("max_order_notional", Json::str("50"))
            .set("program", rules.to_json());
        let states = Programs::from_definitions(std::slice::from_ref(&binding), false)
            .unwrap()
            .private_states()
            .unwrap();
        let install = Json::object()
            .set("schema", Json::str("covered-install/1"))
            .set("program_schema", Json::str("local-covered-program/1"))
            .set("header_sha256", Json::str(Digest::of(b"header").hex()))
            .set("prefix", Json::str(Digest::of(b"prefix").hex()))
            .set("mode", Json::str("PAPER"))
            .set("venue", Json::str("example"))
            .set("alias", Json::str("private"))
            .set("bindings", Json::array(vec![binding]))
            .set("states", states)
            .set("generation", Json::int(1))
            .set("through", Json::int(0))
            .set("count", Json::int(1))
            .set("now_ns", Json::int(0));
        ProgramWorker::open(&install).unwrap()
    }

    fn clock(worker: &mut ProgramWorker) -> Json {
        let frame = observation(worker.chain, 0, 5, None, &[]);
        let reply = worker.exchange(&frame).unwrap();
        assert_eq!(reply.get("offers"), Some(&Json::array(vec![])));
        receipt(Digest::of_json(&reply), vec![])
    }

    fn fee_worker() -> ProgramWorker {
        let mut worker = opened();
        worker.through = 2;
        worker.total = 3;
        worker.actors.begin_fees();
        let actor = &mut worker.actors.bindings[0];
        actor.warmup = 1;
        actor.state.samples = 2;
        actor.state.accepted_cursor = 2;
        worker
    }

    fn fee_frame(worker: &ProgramWorker, order: &str, charge: Json) -> Json {
        let change = Json::object()
            .set("schema", Json::str("covered-fee-change/1"))
            .set("through", Json::int(3))
            .set("at_ns", Json::int(1))
            .set("slot", Json::int(0))
            .set("strategy", Json::str("alpha"))
            .set("order", Json::str(order))
            .set("source_sha256", Json::str(Digest::of(b"test").hex()))
            .set("charge", charge);
        Json::object()
            .set("schema", Json::str("covered-fee-observation/1"))
            .set("after_sha256", Json::str(worker.chain.hex()))
            .set("change", change)
    }

    #[test]
    fn fee_requires_a_real_admission_even_after_hold_or_warmup() {
        for order in ["program-1-1", "program-2-1"] {
            let mut worker = fee_worker();
            let frame = fee_frame(&worker, order, Json::str("0"));
            assert!(worker.exchange(&frame).is_err());
            assert_eq!(worker.through, 2);
        }
        for duplicate in [true, false] {
            let mut worker = fee_worker();
            worker.actors.remember_order(0, 2).unwrap();
            let frame = if duplicate {
                fee_frame(&worker, "program-2-1", Json::Null)
            } else {
                fee_frame(&worker, "program-2-1", Json::str("0"))
                    .set("after_sha256", Json::str(Digest::ZERO.hex()))
            };
            assert!(worker.exchange(&frame).is_err());
            assert_eq!(worker.through, 2);
        }
    }

    #[test]
    fn confirmed_zero_pins_admission_without_advancing_a_decision() {
        let mut worker = fee_worker();
        worker.actors.remember_order(0, 2).unwrap();
        let initial = worker.actors.private_states().unwrap();
        let frame = fee_frame(&worker, "program-2-1", Json::str("0"));
        let reply = worker.exchange(&frame).unwrap();
        assert_eq!(reply.get("offers"), Some(&Json::array(vec![])));
        let ack = worker
            .exchange(&receipt(Digest::of_json(&reply), vec![]))
            .unwrap();
        assert_eq!(
            ack.str_field("fees_sha256").unwrap(),
            reply.str_field("fees_sha256").unwrap()
        );
        assert_eq!(initial, worker.actors.private_states().unwrap());
        let header = Json::object().set("program_schema", Json::str("local-covered-program/3"));
        let install = worker.actors.with_fee_install(header.clone());
        worker.finish().unwrap();

        let mut restored = fee_worker();
        restored.actors.restore_fees(&install, 3).unwrap();
        assert_eq!(restored.actors.with_fee_install(header), install);
        let missing = install
            .clone()
            .set("fee_orders", Json::array(vec![Json::array(vec![])]));
        assert!(restored.actors.restore_fees(&missing, 3).is_err());
        restored.actors.bindings[0].state.accepted_cursor = 0;
        assert!(restored.actors.restore_fees(&install, 3).is_err());
        let mut warmed = fee_worker();
        warmed.actors.bindings[0].warmup = 2;
        assert!(warmed.actors.restore_fees(&install, 3).is_err());
    }

    #[test]
    fn only_one_final_receipt_allows_a_clean_exit() {
        let mut clean = opened();
        let ack = clock(&mut clean);
        clean.exchange(&ack).unwrap();
        clean.finish().unwrap();

        let mut repeated = opened();
        let ack = clock(&mut repeated);
        repeated.exchange(&ack).unwrap();
        assert!(repeated.exchange(&ack).is_err());
        assert!(repeated.finish().is_err());
    }

    #[test]
    fn a_missing_or_wrong_receipt_cannot_advance() {
        let mut missing = opened();
        clock(&mut missing);
        assert!(missing.finish().is_err());

        let mut stale = opened();
        let ack = clock(&mut stale);
        assert!(stale.exchange(&receipt(Digest::ZERO, vec![])).is_err());
        assert_eq!(stale.through, 0);
        assert!(stale.exchange(&ack).is_err());
        assert!(stale.finish().is_err());
    }
}
