//! Delayed simulator fees for an explicitly configured managed PAPER lane.
//! The stored report is gross only. Reconstruct the exact unmodified terminal
//! for comparison with the independent venue tape on every replacement.
use super::*;

impl Entry {
    pub(super) fn valid_split_charge(&self, c: &Charge) -> bool {
        self.original.provenance != EconomicCore::SPLIT_BUY_GROSS
            || (c.fee == self.held && c.at_ns == self.original.time.ticks_ns)
    }
}

impl EconomicCore {
    pub const SPLIT_BUY_GROSS: &'static str = "sim-venue:split-buy-gross/1";

    pub fn stage_split_paper_buy(
        &mut self,
        native: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        if native.provenance != "sim-venue" || !native.fee.is_positive() {
            return Err(invalid());
        }
        let mut gross = native.clone();
        gross.provenance = Self::SPLIT_BUY_GROSS.into();
        gross.fee = Cash::ZERO;
        let mut candidate = self.clone();
        let hold = candidate.stage_paper_quote_fill(&gross, logical, mono)?;
        if hold.str_field("reserved")? != native.fee.to_canonical() {
            return Err(invalid());
        }
        *self = candidate;
        Ok(hold)
    }

    pub fn split_paper_terminals(&self) -> impl Iterator<Item = VenueReport> + '_ {
        self.paper_fees.entries.values()
            .filter(|entry| entry.original.provenance == Self::SPLIT_BUY_GROSS)
            .map(|entry| {
                let mut native = entry.original.clone();
                native.provenance = "sim-venue".into();
                native.fee = entry.held;
                native
            })
    }

    /// The caller verifies the original simulator tape and companion first.
    /// Only an exact, complete wallet can debit the existing reservation.
    pub fn reconcile_split_paper_quotes(
        &mut self,
        statement: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<usize> {
        let fees = statement.get("paper_first_fees").ok_or_else(invalid)?;
        if self.paper_fees.entries.is_empty()
            || self.paper_fees.entries.values().any(|e| e.original.provenance != Self::SPLIT_BUY_GROSS)
            || statement.get("balances").and_then(Json::as_array).is_none_or(|rows| rows.iter().any(|row| {
                row.str_field("locked").and_then(Cash::parse) != Ok(Cash::ZERO)
            }))
        {
            return Err(invalid());
        }
        let page = Json::object()
            .set("schema", Json::str("myrmeon-paper-first-fees/1"))
            .set("statement", statement.clone())
            .set("fees", fees.clone());
        self.reconcile_quote_page(&page, logical, mono)
    }
}
