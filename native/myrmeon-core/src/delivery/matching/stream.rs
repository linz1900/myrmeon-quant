//! One visible input per step. The declared count only controls termination.
//! Rebuilding a historical prefix cannot publish an order or write a Journal.
use super::{bad, field, program::peer::Link, Digest, Json, ProgramPeer, Result, Session};

pub struct ProgramStream {
    pub(super) session: Session,
    template: Json,
    total: usize,
    events: Vec<Json>,
    header: Digest,
    visible: Option<Digest>,
    #[cfg(feature = "local-covered-journal")]
    recording: Option<super::journal::Recording>,
}

impl ProgramStream {
    pub fn open(header: &Json, pin: Digest) -> Result<Self> {
        Self::open_stream(header, pin, cfg!(feature = "client-range-fixtures"))
    }

    /// The local PAPER Service has already checked the registered pool and owner.
    /// Ordinary Replay cannot use this header in place of a standalone stream.
    pub fn open_registered_paper(header: &Json, pin: Digest) -> Result<Self> {
        if header.str_field("schema")? != "local-covered-stream/2" {
            return Err(bad("registered PAPER pool required"));
        }
        Self::open_stream(header, pin, true)
    }

    fn open_stream(header: &Json, pin: Digest, registered: bool) -> Result<Self> {
        let template = field(header, "template")?;
        match header.str_field("schema")? {
            "local-covered-stream/1" => {
                header.config_fields("covered stream", &["schema", "template", "count"])?;
            }
            "local-covered-stream/2" if registered => {
                // Offline reconstruction validates identity only. The Service
                // owns the external registry, account locks and authorization.
                header.config_fields("registered stream", &["schema", "template", "count", "custody"])?;
                let route = field(header, "custody")?;
                route.config_fields("PAPER route", &["venue", "wallet", "registry_sha256"])?;
                crate::VenueId::new(route.str_field("venue")?)?;
                crate::ids::AccountId::new(route.str_field("wallet")?)?;
                Digest::parse_hex(route.str_field("registry_sha256")?)?;
                if field(template, "account")?.str_field("mode")? != "PAPER" {
                    return Err(bad("registered stream requires PAPER"));
                }
            }
            _ => return Err(bad("covered program stream contract")),
        }
        let total = header.uint_field::<usize>("count")?;
        if !matches!(
            template.str_field("schema")?,
            "local-covered-program/1" | "local-covered-program/2" | "local-covered-program/3"
        )
            || template.get("events").is_some()
            || !(1..=1024).contains(&total)
            || header.canonical_bytes().len() > 1 << 20
            || Digest::of_json(header) != pin
        {
            return Err(bad("covered program stream contract"));
        }
        Ok(Self {
            session: Session::open(template)?,
            template: template.clone(),
            total,
            events: Vec::new(),
            header: pin,
            visible: None,
            #[cfg(feature = "local-covered-journal")]
            recording: None,
        })
    }

    /// Check all dates, depths and potential decisions in a merged catalog.
    /// This consumes a fresh stream without observing a strategy or starting a peer.
    pub fn check_portfolio_schedule(mut self, events: &[Json]) -> Result<()> {
        if !self.events.is_empty()
            || events.len() != self.total
            || self.template.str_field("schema")? != "local-covered-program/2"
            || self.template.str_field("model")? != "levels-ioc/1"
        {
            return Err(bad("expected fresh portfolio stream"));
        }
        let bindings = self
            .template
            .config_array("bindings")?
            .ok_or(bad("missing portfolio bindings"))?;
        let mut decisions = 0;
        let mut samples = vec![0usize; bindings.len()];
        for event in events {
            match event.str_field("type")? {
                "CLOCK" => {
                    event.config_fields("portfolio clock", &["type", "at_ns"])?;
                    self.session.clock(event.int_field("at_ns")?)?;
                }
                "BOOK" => {
                    let now = event.int_field("visible_ns")?;
                    self.session.clock(now)?;
                    let cut = self.session.book(event)?;
                    let contract = &self.session.account.contract;
                    let terms = &contract.listings[&cut.instrument];
                    for (count, binding) in samples.iter_mut().zip(bindings) {
                        if binding.str_field("listing")? != cut.instrument.as_str() {
                            continue;
                        }
                        *count += 1;
                        if *count <= binding.uint_field::<usize>("warmup_samples")? {
                            continue;
                        }
                        decisions += 1;
                        if decisions > 512 || binding.int_field("delay_ns")? != 0 {
                            return Err(bad("portfolio decision count or delay"));
                        }
                        if !terms.fees.effective_at(now) {
                            return Err(bad("portfolio fee unavailable"));
                        }
                        if terms.calendar.at(now)?.require_depth(now).is_ok() {
                            contract.check_clock(terms.calendar.delivery_ns(now, terms.days)?)?;
                        }
                    }
                }
                _ => return Err(bad("unexpected portfolio input")),
            }
        }
        Ok(())
    }

    /// Record the actual admitted transitions, including Worker decisions and
    /// clock-only delivery. Reconstructing a cursor never publishes these rows.
    #[cfg(feature = "local-covered-journal")]
    pub fn record(mut self) -> Result<Self> {
        if !self.events.is_empty() || self.recording.is_some() || self.total > 128 {
            return Err(bad("covered recording boundary"));
        }
        self.recording = Some(super::journal::Recording::new(&mut self.session));
        Ok(self)
    }

    #[cfg(feature = "local-covered-journal")]
    pub fn recorded(&self) -> Result<&[crate::event::DomainEvent]> {
        self.recording
            .as_ref()
            .map(|r| r.rows.as_slice())
            .ok_or(bad("missing covered recording"))
    }

    /// Consume the old state. Failure cannot leave a partly advanced session.
    pub fn advance(self, event: Json) -> Result<Self> {
        self.advance_inner(event, None)
    }

    fn advance_inner(mut self, event: Json, link: Option<Link<'_>>) -> Result<Self> {
        if self.finished() {
            return Err(bad("end of covered program stream"));
        }
        // Each listing in this synthetic profile starts at one, independently
        // of the account clock and of books already seen on other listings.
        if event.str_field("type")? == "BOOK" {
            let listing = crate::InstrumentId::new(event.str_field("listing")?)?;
            let pool = self
                .session
                .pools
                .get(&listing)
                .ok_or(bad("stream listing"))?;
            if pool.last.is_none() && event.int_field("sequence")? != 1 {
                return Err(bad("missing first program book"));
            }
        }
        let index = self.events.len();
        self.events.push(event);
        let visible = self
            .template
            .clone()
            .set("events", Json::array(self.events.clone()));
        let bytes = visible.canonical_bytes();
        if bytes.len() > 1 << 20 {
            return Err(bad("covered program tape limit"));
        }
        #[cfg(feature = "local-covered-journal")]
        let before = self.session.fills.len();
        self.session.apply_inner(&self.events[index], index, link)?;
        self.visible = Some(Digest::of(&bytes));
        #[cfg(feature = "local-covered-journal")]
        if let Some(mut recording) = self.recording.take() {
            let report = self.report()?;
            recording.push(
                &mut self.session,
                &self.events[index],
                &report,
                before,
                self.header,
            )?;
            self.recording = Some(recording);
        }
        Ok(self)
    }

    /// Bind a new peer only after any prior cursor has been fully verified.
    /// Only the rule definitions and current private states cross this boundary.
    pub fn attach<P: ProgramPeer>(
        self,
        start: impl FnOnce(&Json) -> Result<P>,
    ) -> Result<WorkerStream<P>> {
        let end = self.total;
        self.attach_until(end, start)
    }

    pub(super) fn attach_until<P: ProgramPeer>(
        self,
        end: usize,
        start: impl FnOnce(&Json) -> Result<P>,
    ) -> Result<WorkerStream<P>> {
        if end <= self.events.len() || end > self.total {
            return Err(bad("program stream exhausted"));
        }
        let programs = self
            .session
            .programs
            .as_ref()
            .ok_or(bad("missing worker bindings"))?;
        let source = field(&self.template, "source")?;
        let install = Json::object()
            .set("schema", Json::str("covered-install/1"))
            .set("header_sha256", Json::str(self.header.hex()))
            .set("program_schema", field(&self.template, "schema")?.clone())
            .set("bindings", field(&self.template, "bindings")?.clone())
            .set("states", programs.private_states()?)
            .set(
                "mode",
                Json::str(self.session.account.contract.mode.as_str()),
            )
            .set(
                "venue",
                Json::str(self.session.account.contract.venue.as_str()),
            )
            .set("alias", field(source, "alias")?.clone())
            .set("generation", field(source, "generation")?.clone())
            .set("through", Json::int(self.events.len() as i64))
            .set("count", Json::int(end as i64))
            .set("now_ns", Json::int(self.session.now))
            .set("prefix", Json::str(self.session.prefix.hex()));
        let install = programs.with_fee_install(install);
        let peer = start(&install)?;
        Ok(WorkerStream {
            inner: self,
            peer,
            chain: Digest::of_json(&install),
        })
    }

    /// A stopped stream may post committed obligations. A queued arrival
    /// would require an independent terminal outcome before clock movement.
    pub fn can_post_stopped(&self) -> bool {
        !self.finished()
            && !self.has_queued()
            && (!self.session.account.pending.is_empty() || self.has_fee_exposure())
    }

    fn has_fee_exposure(&self) -> bool {
        self.session.model == super::Model::Reported && !self.session.fills.is_empty()
    }

    /// A stopped owner can still observe an exact fee for an earlier fill.
    /// Never advance a queued order or consume another market observation.
    pub fn permits_passive(&self, event: &Json, stopped: bool) -> bool {
        !self.finished()
            && !self.has_queued()
            && match event.str_field("type") {
                Ok("CLOCK") => !stopped || !self.session.account.pending.is_empty(),
                Ok("FEE") => self.has_fee_exposure(),
                _ => false,
            }
    }

    pub fn has_queued(&self) -> bool {
        self.session
            .orders
            .values()
            .any(|order| matches!(order.status, super::Status::Queued))
    }

    pub fn finished(&self) -> bool {
        self.events.len() == self.total
    }

    pub fn last_frame(&self) -> bool {
        self.events.len() + 1 == self.total
    }

    pub fn report(&self) -> Result<Json> {
        self.session.report(
            self.visible.ok_or(bad("empty covered stream"))?,
            self.events.len(),
            self.total,
        )
    }

    pub fn cursor(&self) -> Result<Json> {
        Ok(Json::object()
            .set("schema", Json::str("local-covered-cursor/1"))
            .set("header_sha256", Json::str(self.header.hex()))
            .set("events", Json::array(self.events.clone()))
            .set("report", self.report()?))
    }

    pub fn restore(mut self, cursor: &Json) -> Result<Self> {
        let events = cursor
            .config_array("events")?
            .filter(|v| (1..=self.total).contains(&v.len()))
            .ok_or(bad("covered program cursor length"))?;
        if cursor.str_field("schema")? != "local-covered-cursor/1"
            || cursor.str_field("header_sha256")? != self.header.hex()
        {
            return Err(bad("covered program cursor identity"));
        }
        for event in events {
            self = self.advance(event.clone())?;
        }
        if self.cursor()? != *cursor {
            return Err(bad("covered program cursor reconstruction"));
        }
        Ok(self)
    }
}

/// A live peer cannot be swapped for the inline evaluator between frames.
pub struct WorkerStream<P> {
    inner: ProgramStream,
    peer: P,
    chain: Digest,
}

impl<P: ProgramPeer> WorkerStream<P> {
    pub fn advance(mut self, event: Json) -> Result<Self> {
        let link = Link::new(&mut self.peer, &mut self.chain);
        self.inner = self.inner.advance_inner(event, Some(link))?;
        Ok(self)
    }

    pub fn stream(&self) -> &ProgramStream {
        &self.inner
    }

    pub fn receipt_pin(&self) -> Digest {
        self.chain
    }

    /// End this peer only between complete exchanges. The caller must
    /// verify a clean process exit before publishing the pause proof.
    pub fn pause(mut self) -> Result<(ProgramStream, P, Json)> {
        use super::program::peer::{pause_request, paused};
        let through = self.inner.events.len();
        let actors = self
            .inner
            .session
            .programs
            .as_ref()
            .ok_or(bad("missing program worker"))?;
        if through == 0 || self.inner.finished() || self.inner.has_queued() {
            return Err(bad("worker not at a pause boundary"));
        }
        let request = pause_request(self.chain, through);
        let proof = self.peer.exchange(&request)?;
        if proof != paused(actors, self.chain, through) {
            return Err(bad("worker pause proof"));
        }
        Ok((self.inner, self.peer, proof))
    }

    pub fn into_peer(self) -> P {
        self.peer
    }

    #[cfg(feature = "local-covered-journal")]
    pub(super) fn close(self, finish: impl FnOnce(P) -> Result<()>) -> Result<ProgramStream> {
        finish(self.peer)?;
        Ok(self.inner)
    }
}
