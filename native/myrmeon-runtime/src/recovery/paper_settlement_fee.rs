//! Check both statements and the generated receipts in these fixtures.
//! A TRADE_FEE confirms a native debit. The separate first-charge schema
//! requires the original hold and its own economic event.
use super::*;
use myrmeon_core::event::SpotFeePolicy;

pub(in crate::recovery) const MUTATIONS: [&str; 10] = [
    "fee-owner",
    "fee-amount",
    "fee-missing-copy",
    "fee-repeat-conflict",
    "fee-row-header",
    "fee-other-trade",
    "fee-refresh-missing",
    "fee-refresh-changed",
    "fee-refresh-extra",
    "fee-refresh-other-trade",
];

fn expected_row(core: &EconomicCore) -> Option<Json> {
    let config = core.config();
    if config.descriptor.mode != Mode::Paper
        || config.descriptor.product != Product::Spot
        || config.descriptor.spot_fees != SpotFeePolicy::Quote
        || config.fee_bps.raw() != 10
        || config.descriptor.instrument.as_str() != "BTCUSDT"
        || config.base.as_str() != "BTC"
        || config.quote.as_str() != "USDT"
        || core.orders().count() != 3
        || core.has_unresolved_settlement()
        || core
            .orders()
            .any(|(_, order)| core.order_obligation_open(order))
    {
        return None;
    }
    for (owner, cash, lots) in [
        ("example-paper", "198.899", 3),
        ("second-paper", "98.899", 1),
    ] {
        let strategy = StrategyId::new(owner).ok()?;
        let book = core.ledger().strategy(&strategy)?;
        if book.lots.len() != lots
            || book.fees_paid != Cash::parse("0.101").ok()?
            || !book.non_quote_fees.is_empty()
            || book.lot_cost(&config.base).ok()? != Cash::parse("101").ok()?
        {
            return None;
        }
        for (asset, amount) in [(&config.quote, cash), (&config.base, "1")] {
            let balance = book.assets.balance(asset);
            if balance.free != Cash::parse(amount).ok()?
                || !balance.reserved.is_zero()
                || !balance.settlement_due.is_zero()
            {
                return None;
            }
        }
    }
    let mut row = None;
    for (ordinal, owner, qty, charge) in [
        (1, "second-paper", "1", "0.101"),
        (2, "example-paper", "0.2", "0.0202"),
        (3, "example-paper", "0.2", "0.0202"),
        (4, "example-paper", "0.6", "0.0606"),
    ] {
        let trade = format!("{}t{ordinal}", config.descriptor.venue.as_str());
        let (_, order) = core.orders().find(|(_, o)| o.has_fill(&trade).is_some())?;
        let fill = order.has_fill(&trade)?;
        if order.side != Side::Buy
            || order.state != OrderState::Filled
            || order.strategy.as_str() != owner
            || order.instrument != config.descriptor.instrument
            || order.venue_order_id.as_ref() != Some(&fill.venue_order_id)
            || fill.qty != Cash::parse(qty).ok()?
            || fill.price != Price::parse("101").ok()?
            || fill.fee_asset != config.quote
            || fill.fee != Cash::parse(charge).ok()?
            || fill.at_ns <= 0
        {
            return None;
        }
        if ordinal == 3 {
            row = Some(
                Json::object()
                    .set("kind", Json::str("TRADE_FEE"))
                    .set("id", Json::str("late-fee-t3"))
                    .set("at_ns", Json::int(fill.at_ns))
                    .set("asset", Json::str("USDT"))
                    .set("amount", Json::str("-0.0202"))
                    .set("instrument", Json::str("BTCUSDT"))
                    .set("strategy", Json::str(owner))
                    .set("client_order_id", Json::str(order.client_order_id.as_str()))
                    .set("venue_order_id", Json::str(&fill.venue_order_id))
                    .set("native_trade_id", Json::str(trade)),
            );
        }
    }
    row
}

pub(super) fn statement_matches(core: &EconomicCore, statement: &Json, previous: i64) -> bool {
    let Some(row) = expected_row(core) else {
        return false;
    };
    let Ok(cut) = statement.int_field("cutoff_ns") else {
        return false;
    };
    let Some(coverage) = statement.get("coverage") else {
        return false;
    };
    cut > previous
        && coverage.bool_field("complete") == Ok(true)
        && coverage.int_field("from_ns") == Ok(0)
        && coverage.int_field("through_ns") == Ok(cut)
        && core
            .orders()
            .flat_map(|(_, o)| &o.fills)
            .all(|f| f.at_ns <= cut)
        && statement.get("positions") == Some(&Json::array(vec![]))
        && statement
            .get("balances")
            .and_then(Json::as_array)
            .is_some_and(|rows| {
                rows.len() == 2 && rows.iter().all(|r| r.str_field("locked") == Ok("0"))
            })
        && statement.get("settlements") == Some(&Json::array(vec![row.clone(), row]))
}

fn changed(rows: &Json, case: &str) -> Option<Json> {
    let row = rows.as_array()?.first()?.clone();
    let duplicate = |r: Json| vec![r.clone(), r];
    let (amount, value, id) = if row.get("hold").is_some() {
        ("fee", "0.0201", "fact_id")
    } else {
        ("amount", "-0.0201", "id")
    };
    Some(Json::array(match case {
        "fee-other-trade" | "fee-refresh-other-trade" | "fee-owner" => {
            let identity = row.get("hold").unwrap_or(&row);
            let changed = if case == "fee-owner" {
                identity.clone().set("strategy", Json::str("second-paper"))
            } else {
                let venue = identity
                    .str_field("native_trade_id")
                    .ok()?
                    .strip_suffix("t3")?;
                identity
                    .clone()
                    .set("native_trade_id", Json::str(format!("{venue}t2")))
            };
            duplicate(if row.get("hold").is_some() {
                row.set("hold", changed)
            } else {
                changed
            })
        }
        "fee-amount" => duplicate(row.set(amount, Json::str(value))),
        "fee-missing-copy" => vec![row],
        "fee-repeat-conflict" => vec![row.clone(), row.set(amount, Json::str(value))],
        "fee-refresh-missing" => vec![],
        "fee-refresh-changed" => duplicate(row.set(id, Json::str("fresh-id"))),
        "fee-refresh-extra" => vec![row.clone(), row.clone(), row],
        _ => return None,
    }))
}

pub(super) fn challenge_history(
    opening: &EconomicCore,
    epochs: &[DurableEpoch],
    schema: &str,
) -> Option<()> {
    let (rows_key, payload_key, wrong_owner) = if schema == FIRST_SCHEMA {
        (first::ROWS, "fact", "second-paper")
    } else {
        ("settlements", "settlement", "example-paper")
    };
    for case in &MUTATIONS[..6] {
        let mut copy = epochs.to_vec();
        let second = &mut copy[1];
        let [fee, account] = second.events.as_mut_slice() else {
            return None;
        };
        if *case == "fee-row-header" {
            fee.strategy_instance = Some(StrategyId::new(wrong_owner).ok()?);
        } else {
            let statement = account.payload.get("witness")?.clone();
            let rows = changed(statement.get(rows_key)?, case)?;
            fee.payload = fee
                .payload
                .clone()
                .set(payload_key, rows.as_array()?.first()?.clone());
            account.payload = account
                .payload
                .clone()
                .set("witness", statement.set(rows_key, rows));
        }
        for event in &mut second.events {
            event.payload_digest = Digest::of_json(&event.payload);
            event.event_id = event.compute_event_id();
        }
        second.durable_digest = second.events.last()?.event_id;
        assert_ne!(copy, epochs, "unchanged fee fixture {case}");
        assert!(
            prove(opening, &copy, schema).is_none(),
            "accepted fee fixture {case}"
        );
    }
    Some(())
}

// The durable proof only reaches epoch two. Guard the fresh statement both
// before normal reconciliation and against the exact outbox it produces.
pub(in crate::recovery) struct Guard {
    shadow: EconomicCore,
    statement: Json,
    first_fact: Option<Json>,
    epoch: u64,
}

impl Guard {
    // A cut after the debit has no /6 proof. Verify the only history
    // eligible for a wallet observation without creating a resumption proof.
    #[cfg(feature = "paper-fee-fixtures")]
    pub(in crate::recovery) fn wallet_only(
        opening: &EconomicCore,
        epochs: &[DurableEpoch],
        epoch: u64,
        fresh: &Json,
        pin: &Json,
    ) -> Option<Self> {
        let [one, two, rest @ ..] = epochs else {
            return None;
        };
        let [debit] = two.events.as_slice() else {
            return None;
        };
        if !matches!(epoch, 3 | 4)
            || epochs.len() as u64 + 1 != epoch
            || two.epoch != 2
            || two.durable_prefix != debit.sequence
            || two.durable_digest != debit.event_id
            || debit.logical_time.ticks_ns < one.events.last()?.logical_time.ticks_ns
            || pin.str_field("schema").ok()? != "myrmeon-paper-wallet-only/1"
            || pin.str_field("debit_event").ok()? != debit.event_id.hex()
            || pin.as_object()?.len() != 4
        {
            return None;
        }
        let old = pin.get("original_statement")?;
        let raw = format!("{}\n", old.canonical_string());
        // The retry cannot supply both the statement and its authority.
        // Compare the raw bytes with the retained epoch-two configuration.
        let config = jsonutil::load(Path::new("service-2.json")).ok()?;
        let source = config.get("recovery")?;
        let expected_pin = Digest::of(raw.as_bytes()).hex();
        if pin.str_field("raw_sha256").ok()? != expected_pin
            || source.str_field("account_witness_digest_format").ok()? != "RAW_BYTES_V1"
            || source.str_field("account_witness_sha256").ok()? != expected_pin
        {
            return None;
        }
        let (mut image, _) = rebuild(opening, one, FIRST_SCHEMA)?;
        let fact = first::fact(&image, one, true)?;
        if !first::statement_matches(&image, old, &fact, 0) {
            return None;
        }
        // Regenerate the historical events, then replay only the one
        // actually committed. Never install the old uncommitted wallet.
        let mut expected = image.clone();
        expected.set_stream_epoch(2);
        if crate::recovery::paper_first_adapter::reconcile(
            &mut expected,
            old,
            &debit.logical_time,
            &debit.mono_time,
        )
        .ok()?
            != 1
        {
            return None;
        }
        let generated = expected.drain_events();
        if generated.len() != 2 || &generated[0] != debit {
            return None;
        }
        image = image.replay_owned_batch(&two.events).ok()?;
        if ledger(&image) != ledger(&expected) || first::fact(&image, one, false)? != fact {
            return None;
        }
        let mut previous = old.int_field("cutoff_ns").ok()?;
        for prior in rest {
            let [account] = prior.events.as_slice() else {
                return None;
            };
            let observed = account.payload.get("witness")?;
            if prior.epoch != 3
                || prior.durable_prefix != account.sequence
                || prior.durable_digest != account.event_id
                || account.logical_time.ticks_ns < debit.logical_time.ticks_ns
                || !first::statement_matches(&image, observed, &fact, previous)
            {
                return None;
            }
            first::reconcile(&mut image, observed, &fact, 3, &prior.events)?;
            previous = observed.int_field("cutoff_ns").ok()?;
        }
        if !first::statement_matches(&image, fresh, &fact, previous) {
            return None;
        }
        Some(Self {
            shadow: image,
            statement: fresh.clone(),
            first_fact: Some(fact),
            epoch,
        })
    }

    pub(in crate::recovery) fn prepare(
        core: &EconomicCore,
        epochs: &[DurableEpoch],
        epoch: u64,
        statement: &Json,
        proof: Option<&Json>,
    ) -> Option<Self> {
        let schema = selected_schema()?;
        if !matches!(schema, FEE_SCHEMA | SIBLING_SCHEMA | FIRST_SCHEMA)
            || core.pending_event_count() != 0
            || !matches!(epoch, 2 | 3)
        {
            return None;
        }
        let (first_fact, rows_key) = if schema == FIRST_SCHEMA {
            if epoch == 3 && proof?.str_field("settled_ledger_digest").ok()? != ledger(core) {
                return None;
            }
            (
                Some(first::fact(core, epochs.first()?, epoch == 2)?),
                first::ROWS,
            )
        } else {
            (None, "settlements")
        };
        let valid = |input: &Json, previous| match &first_fact {
            Some(fact) => first::statement_matches(core, input, fact, previous),
            None => statement_matches(core, input, previous),
        };
        let previous = match (epoch, epochs) {
            (2, [first]) if first.epoch == 1 => 0,
            (3, [_, second]) if proof?.str_field("schema").ok()? == schema => {
                let old = second.events.last()?.payload.get("witness")?;
                if old.get(rows_key) != statement.get(rows_key) {
                    return None;
                }
                for case in &MUTATIONS[6..] {
                    let rows = changed(statement.get(rows_key)?, case)?;
                    let altered = statement.clone().set(rows_key, rows);
                    assert!(!valid(&altered, 0), "accepted fee fixture {case}");
                }
                old.int_field("cutoff_ns").ok()?
            }
            _ => return None,
        };
        if !valid(statement, previous) {
            return None;
        }
        Some(Self {
            shadow: core.clone(),
            statement: statement.clone(),
            first_fact,
            epoch,
        })
    }

    pub(in crate::recovery) fn matches(mut self, current: &EconomicCore) -> bool {
        let events = current.clone().drain_events();
        if let Some(fact) = self.first_fact {
            return first_fee()
                && first::reconcile(
                    &mut self.shadow,
                    &self.statement,
                    &fact,
                    self.epoch,
                    &events,
                )
                .is_some()
                && current.semantic_digest() == self.shadow.semantic_digest();
        }
        let Some(account) = events.last() else {
            return false;
        };
        let original = ledger(&self.shadow);
        self.shadow.set_stream_epoch(self.epoch);
        events.len() == if self.epoch == 2 { 2 } else { 1 }
            && account.payload.str_field("disposition") == Ok("ACCOUNT_DIFFERENCES")
            && (self.epoch != 2
                || events[0].payload.str_field("disposition") == Ok("ACCOUNT_SETTLEMENT"))
            && self
                .shadow
                .reconcile_account_witness(
                    &self.statement,
                    &account.logical_time,
                    &account.mono_time,
                )
                .is_ok_and(|issues| issues.is_empty())
            && self.shadow.drain_events() == events
            && ledger(&self.shadow) == original
            && ledger(current) == original
    }
}
