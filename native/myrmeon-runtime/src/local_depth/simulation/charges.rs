//! Finite, synthetic PAPER owner. Every Resume reconstructs original venue
//! responses and verified fee pages before dispatching a new input row.
//! The simulator's immutable history includes its charge even while the
//! strategy sees only gross settlement. No file paths or transports enter.
use super::*;
use std::collections::{BTreeMap, VecDeque};

#[cfg(test)]
mod tests;

pub(super) const RESULT: &str = "local-cash-fee-result/1";

struct Target {
    strategy: String,
    input: usize,
    reversible: bool,
    hold: Option<Json>,
    pending: bool,
}

pub(super) struct Charges {
    plan: Digest,
    targets: BTreeMap<String, Target>,
    deadlines: Vec<i64>,
    pages: Vec<Json>,
    history: VecDeque<Json>,
}

impl Charges {
    fn read(input: &Json, request: &Json) -> Result<Self> {
        let rows = array(request, "rows")?;
        let selected = array(input, "deferred")?;
        if selected.is_empty() || selected.len() > MAX_DECISIONS {
            return Err(mismatch("local charge plan size"));
        }
        let mut targets = BTreeMap::new();
        for row in selected {
            row.config_fields(
                "deferred execution",
                &["native_trade_id", "strategy", "input", "reversible"],
            )?;
            let trade = row.str_field("native_trade_id")?;
            let strategy = row.str_field("strategy")?;
            let input = row.uint_field::<usize>("input")?;
            if trade.is_empty()
                || trade.len() > 256
                || !(1..=rows.len()).contains(&input)
                || !array(request, "strategies")?
                    .iter()
                    .any(|a| a.str_field("id") == Ok(strategy))
                || targets
                    .insert(
                        trade.to_owned(),
                        Target {
                            strategy: strategy.into(),
                            input,
                            reversible: row.bool_field("reversible")?,
                            hold: None,
                            pending: false,
                        },
                    )
                    .is_some()
            {
                return Err(mismatch("local fee target identity"));
            }
        }
        let mut deadlines = rows
            .iter()
            .skip(1)
            .map(|row| row.int_field("available_at_ns"))
            .collect::<Result<Vec<_>>>()?;
        deadlines.push(request.int_field("as_of_ns")?);
        Ok(Self {
            plan: Digest::of_json(field(input, "deferred")?),
            targets,
            deadlines,
            pages: Vec::new(),
            history: VecDeque::new(),
        })
    }

    pub(super) fn schedule(&self, original: Digest) -> Digest {
        Digest::of_json(
            &Json::object()
                .set("schema", Json::str("local-cash-fee-schedule/1"))
                .set("original", Json::str(original.hex()))
                .set("deferred", Json::str(self.plan.hex())),
        )
    }

    pub(super) fn apply_report(
        &mut self,
        core: &mut EconomicCore,
        order: &ApprovedOrderRef,
        report: &VenueReport,
        input: usize,
        now: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        let Some(target) = report
            .native_trade_id
            .as_deref()
            .and_then(|key| self.targets.get_mut(key))
        else {
            core.apply_report(report, now, mono)?;
            return Ok(());
        };
        if target.input != input
            || target.strategy != order.strategy_instance.as_str()
            || target.hold.is_some()
            || order.client_order_id.as_str() != report.client_order_id
        {
            return Err(mismatch("local charge owner or fill"));
        }
        let hold = core.stage_local_paper_buy(report, now, mono)?;
        if hold.str_field("strategy")? != target.strategy
            || hold.str_field("logical_order_id")? != order.logical_order_id.hex()
        {
            return Err(mismatch("local charge origin"));
        }
        target.hold = Some(hold);
        target.pending = true;
        Ok(())
    }

    pub(super) fn held(&self, through: usize, owner: Option<&str>) -> Result<Cash> {
        let mut total = Cash::ZERO;
        for target in self.targets.values() {
            if target.input <= through && target.hold.is_none() {
                return Err(mismatch("missing planned charge execution"));
            }
            if target.pending && owner.is_none_or(|id| id == target.strategy) {
                let anchor = target
                    .hold
                    .as_ref()
                    .ok_or_else(|| mismatch("missing fee reserve"))?;
                total = total.checked_add(Cash::parse(anchor.str_field("reserved")?)?)?;
            }
        }
        Ok(total)
    }

    pub(super) fn project(&self, mut report: Json, through: usize) -> Result<Json> {
        let pending = self
            .targets
            .values()
            .filter(|t| t.pending)
            .filter_map(|t| t.hold.clone())
            .collect::<Vec<_>>();
        let mut portfolio = field(&report, "portfolio")?.clone();
        let mut books = field(&portfolio, "strategies")?.clone();
        for (id, book) in field(&portfolio, "strategies")?
            .as_object()
            .ok_or_else(|| mismatch("strategy books"))?
        {
            books = books.set(
                id,
                book.clone()
                    .set("reserved_quote", money(self.held(through, Some(id))?)),
            );
        }
        portfolio = portfolio
            .set("strategies", books)
            .set("reserved_quote", money(self.held(through, None)?));
        if !pending.is_empty() {
            report = report.set("status", Json::str("PENDING_FEES"));
            portfolio = portfolio
                .set("equity", Json::Null)
                .set("pnl", Json::Null)
                .set("valuation", Json::str("PENDING_FEES"));
        }
        Ok(report
            .set("portfolio", portfolio)
            .set("pending_fees", Json::array(pending))
            .set("charge_pages", Json::array(self.pages.clone())))
    }

    pub(super) fn queue_history(&mut self, prior: &Json) -> Result<()> {
        let pages = array(prior, "charge_pages")?;
        if pages.len() > self.targets.len() * 2 {
            return Err(mismatch("too many local charge pages"));
        }
        self.history.extend(pages.iter().cloned());
        Ok(())
    }

    fn verify_page(&self, page: &Json, run: &Run<'_>) -> Result<i64> {
        page.config_fields(
            "fee page",
            &[
                "schema",
                "input_sha256",
                "through",
                "journal_sha256",
                "statement",
                "reversals",
            ],
        )?;
        let journal = Json::array(run.journal.iter().map(DomainEvent::to_json).collect());
        if page.str_field("schema")? != "local-cash-charge-page/1"
            || page.str_field("input_sha256")? != run.request.hex()
            || page.uint_field::<usize>("through")? != run.processed
            || page.str_field("journal_sha256")? != Digest::of_json(&journal).hex()
        {
            return Err(mismatch("local charge frontier"));
        }
        let statement = field(page, "statement")?;
        statement.config_fields(
            "fee statement",
            &[
                "schema",
                "risk_domain",
                "venue",
                "account",
                "product",
                "cutoff_ns",
                "coverage",
                "balances",
                "positions",
                "settlements",
                "paper_first_fees",
            ],
        )?;
        let at = statement.int_field("cutoff_ns")?;
        if at > self.deadlines[run.processed - 1]
            || run
                .journal
                .last()
                .is_none_or(|e| e.logical_time.ticks_ns >= at)
            || field(statement, "coverage")?
                != &Json::object()
                    .set("from_ns", Json::int(0))
                    .set("through_ns", Json::int(at))
                    .set("complete", Json::Bool(true))
        {
            return Err(mismatch("local charge visibility or coverage"));
        }
        let (base, quote) = run.terms.assets();
        let balances = array(statement, "balances")?;
        if balances.len() != 2 {
            return Err(mismatch("expected both local balances"));
        }
        for row in balances {
            row.config_fields("fee balance", &["asset", "free", "locked"])?;
            let asset = row.str_field("asset")?;
            if (asset != base.as_str() && asset != quote.as_str())
                || row.str_field("locked")? != "0"
                || money(Cash::parse(row.str_field("free")?)?) != *field(row, "free")?
            {
                return Err(mismatch("local charge balance"));
            }
        }
        for row in array(page, "reversals")? {
            let key = field(row, "hold")?.str_field("native_trade_id")?;
            if !self.targets.get(key).is_some_and(|target| {
                target.reversible && !target.pending && target.hold.as_ref() == row.get("hold")
            }) {
                return Err(mismatch("unapproved local fee reversal"));
            }
        }
        Ok(at)
    }
}

impl Run<'_> {
    fn apply_charge_page(&mut self, page: Json, clock: &VirtualClock) -> Result<()> {
        let profile = self
            .charges
            .as_ref()
            .ok_or_else(|| mismatch("missing local charge plan"))?;
        if profile.pages.last() == Some(&page)
            && page.uint_field::<usize>("through")? == self.processed
        {
            return Ok(());
        }
        let at = profile.verify_page(&page, self)?;
        let logical = clock.advance_to(at)?;
        let (posted, refund) = self.core.reconcile_local_paper_quotes(
            field(&page, "statement")?,
            array(&page, "reversals")?,
            &logical,
            &MonoTime::new("local", at),
        )?;
        if posted == 0 {
            return Err(mismatch("empty local charge update"));
        }
        let quote = &self.venue.quote;
        self.venue.ledger.install_unallocated(
            quote,
            self.venue.ledger.unallocated(quote).checked_sub(refund)?,
        )?;
        self.journal.extend(self.core.drain_events());
        let profile = self.charges.as_mut().expect("verified charge profile");
        profile.pages.push(page);
        for target in profile.targets.values_mut() {
            target.pending = false;
        }
        self.balanced()
    }

    pub(super) fn replay_charge_pages(&mut self, clock: &VirtualClock) -> Result<()> {
        while let Some(page) = self.charges.as_ref().and_then(|p| p.history.front()) {
            if page.uint_field::<usize>("through")? != self.processed {
                break;
            }
            let page = self
                .charges
                .as_mut()
                .expect("fee profile")
                .history
                .pop_front()
                .expect("checked page");
            self.apply_charge_page(page, clock)?;
        }
        Ok(())
    }
}

/// Read one canonical request, optional checkpoint and optional independent
/// fee page on separate lines. Passing the same processed count is observation
/// only. Only a higher count may submit new simulated orders.
pub fn run_cash_paper(
    input: impl Read,
    pin: &str,
    through: usize,
    prior_pin: Option<&str>,
    page_pin: Option<&str>,
) -> Result<Json> {
    let limit = INPUT_LIMIT * 2 + REPORT_LIMIT + 6;
    let mut bytes = Vec::new();
    input
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| mismatch("local fee input"))?;
    if bytes.len() > limit || page_pin.is_some() && prior_pin.is_none() {
        return Err(mismatch("local fee input shape"));
    }
    let raw = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    let mut lines = raw.split(|b| *b == b'\n');
    let mut read = |pin: &str, size: usize| -> Result<Json> {
        let line = lines
            .next()
            .ok_or_else(|| mismatch("missing local fee document"))?;
        let raw = line.strip_suffix(b"\r").unwrap_or(line);
        let doc = verified(raw, pin, size)?;
        if doc.canonical_bytes() != raw {
            return Err(mismatch("noncanonical local fee document"));
        }
        Ok(doc)
    };
    let envelope = read(pin, INPUT_LIMIT)?;
    let prior = prior_pin.map(|p| read(p, REPORT_LIMIT)).transpose()?;
    let page = page_pin.map(|p| read(p, INPUT_LIMIT)).transpose()?;
    envelope.config_fields("local fee request", &["schema", "request", "deferred"])?;
    let request = field(&envelope, "request")?;
    if lines.next().is_some()
        || envelope.str_field("schema")? != "local-cash-paper/1"
        || request.str_field("schema")? != "local-cash-run/3"
        || request.str_field("mode")? != "PAPER"
        || !(1..=array(request, "rows")?.len()).contains(&through)
    {
        return Err(mismatch("local PAPER fee contract"));
    }
    let profile = Charges::read(&envelope, request)?;
    let contract = Contract::read(request, Digest::of_json(&envelope))?;
    contract.open_profile(Some(profile), |mut run, mut source| {
        let clock = VirtualClock::new(run.core.timeline().clone(), 0);
        if let Some(before) = prior {
            let restored = before.uint_field::<usize>("processed")?;
            if !(1..=through).contains(&restored) {
                return Err(mismatch("local fee continuation"));
            }
            run = run.restore(&before, &mut source, &clock, restored)?;
        }
        if let Some(page) = page {
            run.apply_charge_page(page, &clock)?;
        }
        let previous = run.responses.len();
        while run.processed < through {
            let (row, cut) = run.advance(&mut source, &clock)?;
            run.process(&row, &cut, &clock)?;
        }
        let result = run.report(run.responses.len() - previous)?;
        if result.canonical_bytes().len() > REPORT_LIMIT {
            return Err(mismatch("local fee result size"));
        }
        Ok(result)
    })
}
