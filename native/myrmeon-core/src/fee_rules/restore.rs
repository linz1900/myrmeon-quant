use super::{Fact, FeeOrder, FeePolicy, Record, Role};
use crate::{Cash, Digest, EconError, Json, Qty, Result};

impl Record {
    fn encode(&self) -> Json {
        let row = Json::object().set("id", Json::str(self.id.hex()));
        match self.fact {
            Fact::Fill(role, qty, notional) => row
                .set("kind", Json::str("fill"))
                .set(
                    "role",
                    Json::str(match role {
                        Role::Maker => "maker",
                        Role::Taker => "taker",
                    }),
                )
                .set("qty", Json::str(qty.to_string()))
                .set("notional", Json::str(notional.to_string())),
            Fact::Close => row.set("kind", Json::str("close")),
            Fact::Report(prior, amount) | Fact::Correction(prior, amount) => row
                .set(
                    "kind",
                    Json::str(if matches!(self.fact, Fact::Report(..)) {
                        "report"
                    } else {
                        "correction"
                    }),
                )
                .set("prior", Json::str(prior.hex()))
                .set("amount", Json::str(amount.to_string())),
        }
    }
}

impl FeeOrder {
    /// Preserve inputs only. All facts use the fee asset bound by the
    /// schedule. Pin the canonical image independently in the owner.
    pub fn snapshot(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-fee-order/1"))
            .set("policy", (*self.source).clone())
            .set("order", Json::str(self.order.hex()))
            .set("admitted_ns", Json::int(self.admitted_at))
            .set("tier_volume", Json::str(self.tier_volume.to_string()))
            .set("qty", Json::str(self.qty.to_string()))
            .set("notional_cap", Json::str(self.notional_cap.to_string()))
            .set("max_fills", Json::int(i64::from(self.max_fills)))
            .set(
                "facts",
                Json::array(self.facts.iter().map(Record::encode).collect()),
            )
    }

    /// Replay without returning historical effects for a second posting.
    pub fn restore(j: &Json, pinned: Digest) -> Result<Self> {
        if Digest::of_json(j) != pinned || j.str_field("schema")? != "myrmeon-fee-order/1" {
            return Err(EconError::Conflict {
                what: "fee history pin or schema",
            });
        }
        let policy = FeePolicy::from_json(
            j.get("policy")
                .ok_or(EconError::NotFound { what: "fee policy" })?,
        )?;
        let mut order = policy.bind(
            Digest::parse_hex(j.str_field("order")?)?,
            j.int_field("admitted_ns")?,
            Cash::parse(j.str_field("tier_volume")?)?,
            Qty::parse(j.str_field("qty")?)?,
            Cash::parse(j.str_field("notional_cap")?)?,
            j.uint_field("max_fills")?,
        )?;
        for row in j
            .config_array("facts")?
            .ok_or(EconError::NotFound { what: "fee facts" })?
        {
            let id = Digest::parse_hex(row.str_field("id")?)?;
            let fact = match row.str_field("kind")? {
                "fill" => Fact::Fill(
                    match row.str_field("role")? {
                        "maker" => Role::Maker,
                        "taker" => Role::Taker,
                        _ => return Err(EconError::Unsupported("fee role")),
                    },
                    Qty::parse(row.str_field("qty")?)?,
                    Cash::parse(row.str_field("notional")?)?,
                ),
                "close" => Fact::Close,
                "report" | "correction" => {
                    let prior = Digest::parse_hex(row.str_field("prior")?)?;
                    let amount = Cash::parse(row.str_field("amount")?)?;
                    if row.str_field("kind")? == "report" {
                        Fact::Report(prior, amount)
                    } else {
                        Fact::Correction(prior, amount)
                    }
                }
                _ => return Err(EconError::Unsupported("fee fact kind")),
            };
            if order.apply(id, fact)?.duplicate {
                return Err(EconError::Conflict {
                    what: "duplicate fee image row",
                });
            }
        }
        if order.snapshot() != *j {
            return Err(EconError::Conflict {
                what: "noncanonical fee history",
            });
        }
        Ok(order)
    }
}
