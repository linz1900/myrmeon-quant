use super::{DeliveryBook, Outcome};
use crate::{Digest, EconError, Json, Result};

fn mismatch() -> EconError {
    EconError::Conflict {
        what: "unverified delivery history",
    }
}

impl super::Delivery {
    pub(super) fn obligation(&self) -> Json {
        Json::object()
            .set("id", Json::str(self.id.hex()))
            .set("value_ns", Json::int(self.value_ns))
            .set("strategy", Json::str(self.strategy.as_str()))
            .set("pay", Json::str(self.pay.as_str()))
            .set("payable", Json::str(self.payable.to_canonical()))
            .set("receive", Json::str(self.receive.as_str()))
            .set("receivable", Json::str(self.receivable.to_canonical()))
            .set("quote_fee", Json::str(self.quote_fee.to_canonical()))
    }
}

impl DeliveryBook {
    pub(super) fn with_turnover(&self, report: Json) -> Json {
        if self.turnover.is_empty() {
            return report;
        }
        let mut listings = Json::object();
        for (listing, amount) in &self.turnover {
            listings = listings.set(listing.as_str(), Json::str(amount.to_canonical()));
        }
        report.set(
            "fee_turnover",
            Json::object()
                .set("basis", Json::str(super::contract::TIER_BASIS))
                .set("asset", Json::str(self.contract.quote.as_str()))
                .set("listings", listings),
        )
    }

    pub(super) fn pending_rows(&self) -> Vec<Json> {
        self.pending().map(super::Delivery::obligation).collect()
    }

    /// A complete bounded history for local experiments. Both independent
    /// pins are supplied by the caller. This is never a product checkpoint.
    pub fn history(&self) -> Json {
        let pending = self.pending_rows();
        let report = Json::object()
            .set("schema", Json::str("local-delivery-history/1"))
            .set("contract", Json::str(self.contract.pin.hex()))
            .set("as_of_ns", Json::int(self.clock))
            .set("facts", Json::array(self.facts.clone()))
            .set("pending", Json::array(pending))
            .set(
                "sales",
                Json::array(
                    self.sales
                        .iter()
                        .map(|(id, e)| e.to_json().set("id", Json::str(id.hex())))
                        .collect(),
                ),
            )
            .set("ledger", self.ledger.to_state_json());
        self.with_turnover(report)
    }

    pub fn restore(input: &Json, pin: Digest, history: &Json, expected: Digest) -> Result<Self> {
        if Digest::of_json(history) != expected
            || history.str_field("schema")? != "local-delivery-history/1"
            || history.str_field("contract")? != pin.hex()
        {
            return Err(mismatch());
        }
        let mut state = Self::open(input, pin)?;
        let facts = history
            .config_array("facts")?
            .filter(|f| f.len() <= 4096)
            .ok_or_else(mismatch)?;
        for fact in facts {
            if let Some(trade) = fact.get("trade") {
                if state.execute(trade)? == Outcome::Duplicate {
                    return Err(mismatch());
                }
            } else {
                state.advance(fact.int_field("through_ns")?)?;
            }
        }
        if &state.history() != history {
            return Err(mismatch());
        }
        Ok(state)
    }
}
