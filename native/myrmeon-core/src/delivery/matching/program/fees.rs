//! Fee observations do not create price samples or trading decisions.
//! The host owns native identity, predecessor checks and cash movements.
//! Each Worker receives only the scoped change and observation digest.
use super::*;

#[derive(Clone)]
pub(super) struct State {
    last: usize,
    count: usize,
    charged: Cash,
    tip: Digest,
    // Accepted order input -> number of unique fee changes on that order.
    orders: BTreeMap<usize, usize>,
}

impl State {
    fn empty() -> Self {
        Self {
            last: 0,
            count: 0,
            charged: Cash::ZERO,
            tip: Digest::ZERO,
            orders: BTreeMap::new(),
        }
    }

    fn json(&self, slot: usize, actor: &Binding) -> Json {
        Json::object()
            .set("slot", Json::int(slot as i64))
            .set("strategy", Json::str(actor.strategy.as_str()))
            .set("listing", Json::str(actor.listing.as_str()))
            .set("last_applied", Json::int(self.last as i64))
            .set("count", Json::int(self.count as i64))
            .set("charged", Json::str(self.charged.to_canonical()))
            .set("tip", Json::str(self.tip.hex()))
    }
}

impl Programs {
    pub(super) fn begin_fees(&mut self) {
        self.fee_states = Some(vec![State::empty(); self.bindings.len()]);
    }

    fn fee_rows(&self) -> Option<Json> {
        self.fee_states.as_ref().map(|states| {
            Json::array(
                states
                    .iter()
                    .zip(&self.bindings)
                    .enumerate()
                    .map(|(i, (s, b))| s.json(i, b))
                    .collect(),
            )
        })
    }

    pub(in crate::delivery::matching) fn with_fees(&self, value: Json) -> Json {
        match self.fee_rows() {
            None => value,
            Some(rows) => value.set("fee_states", rows),
        }
    }

    pub(super) fn remember_order(&mut self, slot: usize, submitted: usize) -> Result<()> {
        if let Some(states) = &mut self.fee_states {
            let state = states.get_mut(slot).ok_or(bad("missing fee binding"))?;
            if state.orders.insert(submitted, 0).is_some() {
                return Err(bad("repeated fee admission"));
            }
        }
        Ok(())
    }

    pub(in crate::delivery::matching) fn with_fee_install(&self, value: Json) -> Json {
        let Some(states) = &self.fee_states else {
            return value;
        };
        let orders = states
            .iter()
            .map(|state| {
                Json::array(
                    state
                        .orders
                        .iter()
                        .map(|(&submitted, &changes)| {
                            Json::array(vec![
                                Json::int(submitted as i64),
                                Json::int(changes as i64),
                            ])
                        })
                        .collect(),
                )
            })
            .collect();
        self.with_fees(value).set("fee_orders", Json::array(orders))
    }

    pub(super) fn with_fee_digest(&self, value: Json) -> Json {
        if self.fee_states.is_none() {
            return value;
        }
        value.set(
            "fees_sha256",
            Json::str(Digest::of_json(&self.with_fee_install(Json::object())).hex()),
        )
    }

    pub(super) fn restore_fees(&mut self, doc: &Json, through: usize) -> Result<()> {
        let enabled = doc.str_field("program_schema")? == "local-covered-program/3";
        if !enabled {
            return if doc.get("fee_states").is_none() && doc.get("fee_orders").is_none() {
                Ok(())
            } else {
                Err(bad("unexpected program fee snapshot"))
            };
        }
        let rows = doc
            .config_array("fee_states")?
            .filter(|r| r.len() == self.bindings.len())
            .ok_or(bad("missing program fee snapshot"))?;
        let orders = doc
            .config_array("fee_orders")?
            .filter(|r| r.len() == rows.len())
            .ok_or(bad("missing fee order history"))?;
        let mut states = Vec::new();
        let mut used = BTreeSet::new();
        let mut total = 0usize;
        for (slot, (raw, actor)) in rows.iter().zip(&self.bindings).enumerate() {
            let mut state = State {
                last: raw.uint_field("last_applied")?,
                count: raw.uint_field("count")?,
                charged: Cash::parse(raw.str_field("charged")?)?,
                tip: Digest::parse_hex(raw.str_field("tip")?)?,
                orders: BTreeMap::new(),
            };
            let mut changes = 0;
            for pair in orders[slot]
                .as_array()
                .ok_or(bad("invalid fee admission"))?
            {
                let pair = pair
                    .as_array()
                    .filter(|p| p.len() == 2)
                    .ok_or(bad("fee order fields"))?;
                let number = |key: usize| {
                    pair[key]
                        .as_i64()
                        .and_then(|x| usize::try_from(x).ok())
                        .filter(|x| *x <= through)
                        .ok_or(bad("fee order range"))
                };
                let submitted = number(0)?;
                let count = number(1)?;
                if submitted <= actor.warmup as usize
                    || submitted > actor.state.accepted_cursor as usize
                    || (count > 0 && submitted >= state.last)
                    || state
                        .orders
                        .last_key_value()
                        .is_some_and(|(&n, _)| n >= submitted)
                {
                    return Err(bad("fee admission boundary"));
                }
                changes += count;
                state.orders.insert(submitted, count);
            }
            if state.last > through
                || state.count != changes
                || state.orders.len() > actor.state.samples.saturating_sub(actor.warmup) as usize
                || state.orders.contains_key(&state.last)
                || state.count > state.last
                || *raw != state.json(slot, actor)
                || (state.count == 0 && *raw != State::empty().json(slot, actor))
                || (state.count > 0
                    && (state.last <= state.count + actor.warmup as usize
                        || actor.state.samples <= actor.warmup
                        || state.tip == Digest::ZERO
                        || !used.insert(state.last)))
            {
                return Err(bad("program fee frontier"));
            }
            total += state.count;
            states.push(state);
        }
        if self.bindings.iter().zip(&states).any(|(actor, state)| {
            total + actor.state.samples as usize > through
                || state.orders.keys().any(|key| used.contains(key))
                || used.contains(&(actor.state.accepted_cursor as usize))
        }) {
            return Err(bad("program fee count"));
        }
        self.fee_states = Some(states);
        Ok(())
    }

    pub(in crate::delivery::matching) fn fee(
        &mut self,
        event: &Json,
        index: usize,
        change: Option<Cash>,
        link: Option<peer::Link<'_>>,
    ) -> Result<()> {
        let order = event.str_field("order")?;
        let slot = order
            .rsplit_once('-')
            .and_then(|(_, s)| s.parse::<usize>().ok())
            .and_then(|n| n.checked_sub(1))
            .ok_or(bad("program fee order slot"))?;
        let notice = Json::object()
            .set("schema", Json::str("covered-fee-change/1"))
            .set("through", Json::int((index + 1) as i64))
            .set("at_ns", field(event, "at_ns")?.clone())
            .set("slot", Json::int(slot as i64))
            .set("strategy", field(event, "strategy")?.clone())
            .set("order", Json::str(order))
            .set("source_sha256", Json::str(Digest::of_json(event).hex()))
            .set(
                "charge",
                change.map_or(Json::Null, |v| Json::str(v.to_canonical())),
            );
        self.apply_fee(&notice, index)?;
        if let Some(channel) = link {
            channel.fee(self, notice)?;
        }
        Ok(())
    }

    pub(super) fn apply_fee(&mut self, notice: &Json, index: usize) -> Result<()> {
        notice.config_fields(
            "covered fee change",
            &[
                "schema",
                "through",
                "at_ns",
                "slot",
                "strategy",
                "order",
                "source_sha256",
                "charge",
            ],
        )?;
        let slot = notice.uint_field::<usize>("slot")?;
        let actor = self.bindings.get(slot).ok_or(bad("fee binding"))?;
        let state = self
            .fee_states
            .as_mut()
            .and_then(|s| s.get_mut(slot))
            .ok_or(bad("unsupported Worker fee"))?;
        let order = notice.str_field("order")?;
        let submitted = order
            .strip_prefix("program-")
            .and_then(|v| v.split_once('-'))
            .and_then(|(n, _)| n.parse::<usize>().ok())
            .ok_or(bad("fee order input"))?;
        let source = notice.str_field("source_sha256")?;
        if notice.str_field("schema")? != "covered-fee-change/1"
            || notice.uint_field::<usize>("through")? != index + 1
            || notice.int_field("at_ns")? < 0
            || actor.strategy.as_str() != notice.str_field("strategy")?
            || submitted <= actor.warmup as usize
            || submitted > actor.state.accepted_cursor as usize
            || submitted > index
            || order != format!("program-{submitted}-{}", slot + 1)
            || Digest::parse_hex(source)?.hex() != source
            || actor.state.samples <= actor.warmup
            || state.last > index
        {
            return Err(bad("program fee binding"));
        }
        let changes = state
            .orders
            .get_mut(&submitted)
            .ok_or(bad("fee for unaccepted order"))?;
        if field(notice, "charge")? == &Json::Null {
            if *changes == 0 {
                return Err(bad("duplicate before first fee"));
            }
            return Ok(());
        }
        let amount = Cash::parse(notice.str_field("charge")?)?;
        if amount.to_canonical() != notice.str_field("charge")? {
            return Err(bad("fee change precision"));
        }
        state.charged = state.charged.checked_add(amount)?;
        state.last = index + 1;
        state.count += 1;
        *changes += 1;
        state.tip = Digest::of_json(&Json::array(vec![
            Json::str(state.tip.hex()),
            notice.clone(),
        ]));
        Ok(())
    }
}
