//! Compile one private funded strategy tape from independently validated registrations.
use super::*;
use myrmeon_core::delivery::ProgramStream;

impl Catalog {
    /// The caller supplies the complete private catalog. Never expose this
    /// document through public discovery. Equal visibility follows catalog order.
    pub fn portfolio(&self, expected: &str, action: &str, clocks: &[i64]) -> Result<Json> {
        let mode = match action {
            "BACKTEST" => Mode::Backtest,
            "PAPER" => Mode::Paper,
            _ => return Err(mismatch("portfolio mode")),
        };
        let report = self.capabilities(Some(expected))?;
        let entries = array(&self.document, "markets")?;
        if self.document.str_field("schema")? != "local-market-catalog/2"
            || !(2..=32).contains(&entries.len())
        {
            return Err(mismatch("portfolio entries"));
        }
        let mut listings = Vec::new();
        let mut bindings = Vec::new();
        let mut books = Vec::new();
        let mut shared = None;
        for (entry, market) in entries.iter().zip(array(report, "markets")?) {
            if !field(field(market, "operations")?, mode.as_str())?.bool_field("ready")? {
                return Err(mismatch("portfolio member not ready"));
            }
            let reference = field(entry, "reference")?;
            let (program, blocked) = catalog_program(reference, field(entry, "simulation")?, mode)?;
            if blocked.is_some() {
                return Err(mismatch("portfolio profile unavailable"));
            }
            let rows = array(&program, "events")?;
            if rows
                .first()
                .ok_or(mismatch("missing book"))?
                .int_field("sequence")?
                != 1
            {
                return Err(mismatch("incomplete portfolio tape"));
            }
            for event in rows {
                if event.str_field("type")? == "BOOK" {
                    books.push((event.int_field("visible_ns")?, event.clone()));
                }
            }
            for binding in array(&program, "bindings")? {
                if binding.int_field("delay_ns")? != 0 {
                    return Err(mismatch("portfolio requires immediate arrival"));
                }
                bindings.push(binding.clone());
            }
            let mut account = field(&program, "account")?.clone();
            let calendar = field(&account, "calendar")?.clone();
            for item in array(&account, "listings")? {
                listings.push(item.clone().set("calendar", calendar.clone()));
            }
            if let Json::Object(fields) = &mut account {
                fields.remove("calendar");
                fields.remove("listings");
            }
            let identity = (
                account,
                field(&program, "source")?.clone(),
                reference.int_field("as_of_ns")?,
            );
            if shared.get_or_insert_with(|| identity.clone()) != &identity {
                return Err(mismatch("portfolio wallet, source or clock differs"));
            }
        }
        let (account, source, cut) = shared.ok_or(mismatch("empty portfolio"))?;
        // A stable sort preserves every source sequence and the declared tie order.
        books.sort_by_key(|row| row.0);
        let first = books.first().ok_or(mismatch("empty portfolio tape"))?.0;
        if clocks.windows(2).any(|w| w[1] <= w[0])
            || clocks.iter().any(|&at| {
                at <= first || at == cut || books.binary_search_by_key(&at, |row| row.0).is_ok()
            })
        {
            return Err(mismatch("ambiguous portfolio clock order"));
        }
        // Explicit delivery clocks may fall in a gap between sessions. Never
        // interleave them with a tied group of books or duplicate the cut.
        let close = (books.last().is_some_and(|row| row.0 < cut)).then_some(cut);
        for at in clocks.iter().copied().chain(close) {
            let clock = Json::object()
                .set("type", Json::str("CLOCK"))
                .set("at_ns", Json::int(at));
            books.push((at, clock));
        }
        books.sort_by_key(|row| row.0);
        let events: Vec<_> = books.into_iter().map(|(_, event)| event).collect();
        let account = account
            .set("schema", Json::str("local-delivery/2"))
            .set("listings", Json::array(listings));
        let template = Json::object()
            .set("schema", Json::str("local-covered-program/2"))
            .set("model", Json::str("levels-ioc/1"))
            .set("source", source)
            .set("account", account)
            .set("bindings", Json::array(bindings));
        let header = Json::object()
            .set("schema", Json::str("local-covered-stream/1"))
            .set("template", template.clone())
            .set("count", Json::int(events.len() as i64));
        ProgramStream::open(&header, Digest::of_json(&header))?
            .check_portfolio_schedule(&events)?;
        let program = template.set("events", Json::array(events));
        if program.canonical_bytes().len() > INPUT_LIMIT {
            return Err(mismatch("portfolio tape size"));
        }
        Ok(program)
    }
}
