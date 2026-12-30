//! Grant-free continuation of a verified empty-prefix Spot observation.
//! Recovery inputs are pinned by the controlled lane before its first boot.
//! Only the leased loopback reader supplies the account and statement rows.
use super::*;
use crate::service::ServiceConfig;

mod custody;

// Stop the real owner before it can apply the durable reply. The parent
// independently joins this marker to the actual database row before killing it.
#[cfg(test)]
pub(crate) fn hold_test_reply(frame: &Json, prior: u64) {
    let Ok(raw) = std::env::var("MYRMEON_RV1_HOLD") else {
        return;
    };
    let Ok(ack) = crate::protocol::journal_ack_from(frame) else {
        return;
    };
    if ack.durable_prefix == prior || raw != ack.durable_prefix.to_string() {
        return;
    }
    assert_eq!(ack.durable_prefix, prior + 1);
    assert_eq!(ack.stream_id, "domain:operator");
    let marker = ack
        .to_json()
        .set("prior", Json::int(prior as i64))
        .set("pid", Json::int(std::process::id() as i64));
    jsonutil::save_durable(Path::new("before-reply.json"), &marker).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(45));
    panic!("RV1 parent failed to interrupt the owner");
}

fn reject() -> EconError {
    EconError::Conflict {
        what: "controlled Spot recovery archive does not match the verified lane",
    }
}
fn field<'a>(v: &'a Json, k: &str) -> Result<&'a Json> {
    v.get(k).ok_or_else(reject)
}
fn array<'a>(v: &'a Json, k: &str) -> Result<&'a [Json]> {
    Ok(field(v, k)?.as_array().ok_or_else(reject)?)
}
fn digest(v: &Json, k: &str) -> Result<Digest> {
    Digest::parse_hex(v.str_field(k)?)
}
fn pinned(v: &Json) -> Result<(Digest, Json)> {
    let pin = digest(v, "pin")?;
    let body = field(v, "body")?;
    if pin != Digest::of_json(body) {
        return Err(reject());
    }
    Ok((pin, body.clone()))
}

pub(crate) struct Archive {
    inputs: Json,
    funding: (Digest, Json),
}

impl Archive {
    pub(crate) fn load(config: &ServiceConfig, eligible: bool) -> Result<Option<Self>> {
        let Some(raw) = config
            .recovery
            .as_ref()
            .and_then(|v| v.get("controlled_spot_archive_sha256"))
        else {
            return Ok(None);
        };
        if !eligible
            || config.account != "synthetic"
            || config.venue_name != "binance"
            || config.allow_auto_recovery
            || !config.inventory.is_empty()
            || config.recovery_approval_file.is_some()
            || config.strategy_management.is_some()
            || config.balances.len() != 1
        {
            return Err(reject());
        }
        let pin = Digest::parse_hex(raw.as_str().ok_or_else(reject)?)?;
        let path = config.status_file.with_file_name("recovery-input.json");
        let inputs = jsonutil::load(&path)?;
        if Digest::of_json(&inputs) != pin
            || inputs.str_field("schema")? != "myrmeon-controlled-spot-archive/1"
            || !(2..=4096).contains(&array(&inputs, "cuts")?.len())
        {
            return Err(reject());
        }
        let funding = pinned(field(&inputs, "funding")?)?;
        let cuts = array(&inputs, "cuts")?;
        let claims = array(cuts.last().ok_or_else(reject)?, "origins")?;
        // A later correction must never legitimize an unverified earlier
        // assignment. This also rules out a v2 claim hidden in a v1 archive.
        let mut count = 0;
        for cut in cuts {
            let origins = array(cut, "origins")?;
            if origins.len() < count || !claims.starts_with(origins) {
                return Err(EconError::Conflict {
                    what: "controlled Spot capital history mismatch",
                });
            }
            count = origins.len();
        }
        let resolved = EconomicCore::verified_spot_funding(&funding.1, claims).map_err(|_| {
            EconError::Conflict {
                what: "controlled Spot capital history mismatch",
            }
        })?;
        // A self-consistent archive can still name a different placement or
        // omit the tail. Require the separate launcher's commitment on every
        // controlled import, including an exhausted restart.
        custody::require(&funding.1, claims, pin)?;
        let scope = field(&resolved, "scope")?;
        let books = field(&resolved, "books")?.as_object().ok_or_else(reject)?;
        if scope.int_field("native_account_uid")? != 7819
            || scope.int_field("writer_epoch")? != 1
            || scope.str_field("risk_domain")? != config.risk_domain
            || scope.str_field("account")? != config.account
            || scope.str_field("domain")? != config.domain_id
            || scope.str_field("run")? != config.logical_run
            || scope.str_field("timeline")? != config.timeline
            || scope.str_field("venue")? != config.venue_name
            || resolved.str_field("quote")? != config.quote
            || config.balances[0].0 != config.quote
            || config.balances[0].1 != Cash::parse(resolved.str_field("total")?)?
            || books.len() != config.allocations.len()
        {
            return Err(reject());
        }
        let mut seen = BTreeSet::new();
        for (book, asset, value) in &config.allocations {
            if !seen.insert(book)
                || *asset != config.quote
                || Cash::parse(books.get(book).ok_or_else(reject)?.str_field("cash")?)? != *value
            {
                return Err(reject());
            }
        }
        Ok(Some(Self { inputs, funding }))
    }

    fn cut(&self, seq: u64) -> Result<&Json> {
        let index = usize::try_from(seq)
            .map_err(|_| reject())?
            .checked_sub(1)
            .ok_or_else(reject)?;
        let cut = array(&self.inputs, "cuts")?.get(index).ok_or_else(reject)?;
        if cut.uint_field::<u64>("sequence")? != seq {
            return Err(reject());
        }
        Ok(cut)
    }

    fn verify_event(&self, event: &DomainEvent, previous: Option<&DomainEvent>) -> Result<()> {
        let payload = &event.payload;
        let cut = self.cut(event.sequence)?;
        let scan = field(payload, "scan")?;
        let [page] = array(scan, "pages")? else {
            return Err(reject());
        };
        if payload.str_field("schema")? != "myrmeon-spot-unranged-inventory/3"
            || payload.int_field("previous_writer_epoch")? != 1
            || scan.int_field("native_account_uid")? != 7819
            || field(scan, "wallet")? != field(scan, "after")?
            || digest(cut, "wallet")? != Digest::of_json(field(scan, "wallet")?)
            || digest(cut, "opens")? != Digest::of_json(field(page, "orders")?)
        {
            return Err(reject());
        }
        let statement = payload
            .get("historical_spot_evidence")
            .map(|e| field(field(e, "history")?, "body"))
            .transpose()?;
        // Use the independently retained full set even before discovery.
        let last = array(&self.inputs, "cuts")?.last().ok_or_else(reject)?;
        EconomicCore::verify_spot_funding_window(
            &self.funding.1,
            array(last, "origins")?,
            field(scan, "wallet")?.int_field("updateTime")?,
            statement,
        )?;
        if event.sequence == 1 {
            if previous.is_some()
                || event.stream_epoch != 2
                || cut.str_field("action")? != "QUARANTINE"
                || !array(cut, "orders")?.is_empty()
                || !array(cut, "origins")?.is_empty()
                || field(cut, "history")? != &Json::Null
                || payload.get("historical_spot_evidence").is_some()
            {
                return Err(reject());
            }
        } else {
            let prior = previous.ok_or_else(reject)?;
            if prior.sequence.checked_add(1) != Some(event.sequence)
                || prior.stream_epoch >= event.stream_epoch
            {
                return Err(reject());
            }
            let evidence = field(payload, "historical_spot_evidence")?;
            self.verify_action(cut, evidence, prior.payload.get("historical_spot_evidence"))?;
            if digest(field(evidence, "history")?, "pin")? != digest(cut, "history")?
                || field(evidence, "origins")? != field(cut, "origins")?
            {
                return Err(reject());
            }
        }
        Ok(())
    }

    // A different unfilled cancellation can preserve both cash and fees.
    // Check the actual change to held native keys at each replay boundary.
    fn verify_action(&self, cut: &Json, evidence: &Json, previous: Option<&Json>) -> Result<()> {
        const PAID: &str = "settled_spot_buys";
        const RETIRED: &str = "retired_unfilled";
        let old_paid = previous.and_then(|v| v.get(PAID));
        let old_retired = previous.and_then(|v| v.get(RETIRED));
        let current = field(field(evidence, "history")?, "body")?;
        let scope = field(current, "scope")?;
        let mut selected = BTreeSet::new();
        for order in array(cut, "orders")? {
            let id = order.int_field("orderId")?;
            let key = scope
                .clone()
                .set("instrument", Json::str(order.str_field("symbol")?))
                .set("native_id_type", Json::str("ORDER_ID"))
                .set("native_id", Json::str(id.to_string()));
            if id <= 0 || !selected.insert(Digest::of_json(&key).hex()) {
                return Err(reject());
            }
        }
        let union = |prior: Option<&Json>| -> Result<Json> {
            let mut all = selected.clone();
            if let Some(rows) = prior {
                for row in rows.as_array().ok_or_else(reject)? {
                    if !all.insert(row.as_str().ok_or_else(reject)?.to_owned()) {
                        return Err(reject());
                    }
                }
            }
            Ok(Json::array(all.into_iter().map(Json::str).collect()))
        };
        match cut.str_field("action")? {
            "DISCOVER"
                if selected.is_empty()
                    && evidence.get(PAID) == old_paid
                    && evidence.get(RETIRED) == old_retired =>
            {
                Ok(())
            }
            "RETIRE"
                if selected.len() == 1
                    && evidence.get(PAID) == old_paid
                    && field(evidence, RETIRED)? == &union(old_retired)? =>
            {
                Ok(())
            }
            "SETTLE" if !selected.is_empty() && evidence.get(RETIRED) == old_retired => {
                let paid = field(evidence, PAID)?;
                if field(paid, "funding")? != field(&self.inputs, "funding")?
                    || paid.str_field("policy")? != "owned-spot-executions/3"
                    || paid.int_field("settled_ms")? != current.int_field("through_ms")?
                    || field(paid, "batch")? != &union(None)?
                    || field(paid, "orders")? != &union(old_paid.and_then(|p| p.get("orders")))?
                {
                    return Err(reject());
                }
                Ok(())
            }
            _ => Err(reject()),
        }
    }

    pub(crate) fn check_first(&self, core: &EconomicCore) -> Result<()> {
        let events = core.clone().drain_events();
        let [event] = events.as_slice() else {
            return Err(reject());
        };
        if core.seq() != 1
            || Digest::of_json(&core.ledger().to_state_json()) != digest(self.cut(1)?, "ledger")?
        {
            return Err(reject());
        }
        self.verify_event(event, None)
    }

    pub(crate) fn advance(
        &self,
        service: &ServiceConfig,
        config: &RecoveryConfig,
        core: &mut EconomicCore,
        epoch: u64,
        clock: &AuthorityClockHandle,
        head: (u64, Digest),
    ) -> Result<RecoveryOutcome> {
        if head.0 == 0
            || head.1 == Digest::ZERO
            || core.seq() != 0
            || epoch < 3
            || !config
                .pg
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
            || config.stream_id != RecoveryConfig::stream_id_for_risk_domain(&service.risk_domain)
            || config.replay_through_epoch.is_some()
        {
            return Err(reject());
        }
        let mut pg = PgConnection::connect(&config.pg).map_err(|_| reject())?;
        let epochs = load_durable_epochs(&mut pg, &config.stream_id, None, config.max_events)?;
        let last = epochs.last().ok_or_else(reject)?;
        if (last.durable_prefix, last.durable_digest) != head || last.epoch >= epoch {
            return Err(reject());
        }
        let mut prior = None;
        for event in epochs.iter().flat_map(|e| &e.events) {
            self.verify_event(event, prior)?;
            prior = Some(event);
        }
        let mut staged = core.clone();
        let replay = replay_durable_epochs(&epochs, &mut staged)?;
        if replay.last_sequence != head.0
            || staged.seq() != head.0
            || staged.capital().confirmed_grant().is_some()
            || staged.orders().next().is_some()
            || staged.client_range_head().is_some()
            || Digest::of_json(&staged.ledger().to_state_json())
                != digest(self.cut(head.0)?, "ledger")?
        {
            return Err(reject());
        }
        staged.set_stream_epoch(epoch);
        let completed = head.0 == array(&self.inputs, "cuts")?.len() as u64;
        if !completed {
            let cut = self.cut(head.0 + 1)?;
            let pin = digest(cut, "history")?;
            let (scan, history) =
                crate::binance::BinanceTransport::leased_rv1_cut(service, core, pin)?;
            let logical = LogicalTime::new(
                TimelineId::new(config.timeline.clone())?,
                clock.utc_now_ns(),
            );
            let mono = clock.now();
            let origins = array(cut, "origins")?
                .iter()
                .map(pinned)
                .collect::<Result<Vec<_>>>()?;
            let keys = array(cut, "orders")?
                .iter()
                .map(|r| Ok((r.str_field("symbol")?, r.int_field("orderId")?)))
                .collect::<Result<Vec<_>>>()?;
            let changed = match (cut.str_field("action")?, keys.as_slice()) {
                ("DISCOVER", []) => staged
                    .reconcile_empty_spot_origins(&scan, history, pin, &origins, &logical, &mono)?,
                ("RETIRE", [(symbol, id)]) => staged.confirm_empty_spot_cancellation(
                    &scan, history, pin, symbol, *id, &logical, &mono,
                )?,
                ("SETTLE", [_, ..]) => staged.settle_empty_spot_orders(
                    &scan,
                    history,
                    pin,
                    self.funding.1.clone(),
                    self.funding.0,
                    &keys,
                    &logical,
                    &mono,
                )?,
                _ => return Err(reject()),
            };
            if !changed
                || staged.seq() != head.0 + 1
                || digest(cut, "ledger")? != Digest::of_json(&staged.ledger().to_state_json())
            {
                return Err(reject());
            }
            let pending = staged.clone().drain_events();
            let [event] = pending.as_slice() else {
                return Err(reject());
            };
            self.verify_event(event, prior)?;
        }
        let mut outcome = RecoveryOutcome::blocked(
            "CONTROLLED_SPOT_ARCHIVE_QUARANTINED",
            replay,
            ReconciliationOutcome::not_attempted(),
        );
        outcome.durable_prefix = head.0;
        outcome.durable_digest = head.1;
        let responsibilities = staged
            .controlled_spot_responsibilities()?
            .iter()
            .map(|row| {
                let book = row
                    .get("historical_owner")
                    .map(|v| v.str_field("book"))
                    .transpose()?;
                Ok(Json::object()
                    .set("native_key", field(row, "native_key")?.clone())
                    .set("attribution", field(row, "attribution")?.clone())
                    .set("asset", field(row, "asset")?.clone())
                    .set("principal", field(row, "principal")?.clone())
                    .set("fee_hold", field(row, "fee_hold")?.clone())
                    .set("required_hold", field(row, "required_hold")?.clone())
                    .set("book", book.map_or(Json::Null, Json::str)))
            })
            .collect::<Result<Vec<_>>>()?;
        outcome.diagnostics = outcome
            .diagnostics
            .set("spot_responsibilities", Json::array(responsibilities))
            .set("current_epoch", Json::int(epoch as i64))
            .set("stream_id", Json::str(&config.stream_id))
            .set("durable_prefix", Json::int(head.0 as i64))
            .set("durable_digest", Json::str(head.1.hex()))
            .set("correction_end", Json::int(staged.seq() as i64))
            .set("archive_exhausted", Json::Bool(completed))
            .set(
                "resources",
                field(
                    staged.last_spot_inventory().ok_or_else(reject)?,
                    "resources",
                )?
                .clone(),
            )
            .set(
                "ledger_digest",
                Json::str(Digest::of_json(&staged.ledger().to_state_json()).hex()),
            )
            .set(
                "external_order_count",
                Json::int(staged.external_order_obligations().len() as i64),
            )
            .set("liability_recovered", Json::Bool(false))
            .set("can_recheck_personal", Json::Bool(false))
            .set("narrow_personal_recovery_eligible", Json::Bool(false));
        if !empty_spot::native_inputs_only(
            config,
            WitnessFile::configured(service.recovery.as_ref().ok_or_else(reject)?)?,
        ) {
            return Err(reject());
        }
        *core = staged;
        Ok(outcome)
    }
}
