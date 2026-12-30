//! One operator-owned, bounded synthetic catalog for all discovery clients.
//! A capability is a description at a logical cut. It never grants authority.
use super::*;
use myrmeon_core::{delivery::catalog_program, local_series::SessionObserver};
use std::collections::BTreeMap;

mod portfolio;

pub const STALE: &str = "stale local capabilities";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Research,
    Paper,
}

impl Access {
    pub fn parse(scope: &str) -> Result<Self> {
        match scope {
            "RESEARCH" => Ok(Self::Research),
            "PAPER" => Ok(Self::Paper),
            _ => Err(mismatch("local discovery scope")),
        }
    }
}

fn operation(configured: bool, authorized: bool, status: &str) -> Json {
    let reason = match (configured, authorized, status) {
        (false, _, _) => "NOT_CONFIGURED",
        (_, false, _) => "PAPER_PERMISSION_REQUIRED",
        (_, _, "FRESH") => "READY",
        _ => status,
    };
    Json::object()
        .set("supported", Json::Bool(true))
        .set("configured", Json::Bool(configured))
        .set("authorized", Json::Bool(authorized))
        .set("ready", Json::Bool(reason == "READY"))
        .set("reason", Json::str(reason))
}

fn operations(configured: bool, access: Access, status: &str, blocked: Option<&str>) -> Json {
    let execution = if status == "FRESH" {
        blocked.unwrap_or(status)
    } else {
        status
    };
    let live = Json::object()
        .set("supported", Json::Bool(false))
        .set("configured", Json::Bool(false))
        .set("authorized", Json::Bool(false))
        .set("ready", Json::Bool(false))
        .set("reason", Json::str("LOCAL_ONLY"));
    Json::object()
        .set("OBSERVE", operation(true, true, status))
        .set("BACKTEST", operation(configured, true, execution))
        .set(
            "PAPER",
            operation(configured, access == Access::Paper, execution),
        )
        .set("LIVE", live)
}

// Validate every entry before exposing any. Distinct reference tapes can
// include overlapping subsets of the same listing history. Merge identical
// revisions, then run the ordinary catalog invariants across their union.
#[derive(Default)]
struct Registry {
    ids: BTreeSet<String>,
    calendars: BTreeMap<(String, String), Digest>,
    // Feed identity is independent of the venue's listing and rule version.
    routes: BTreeSet<(String, String, String)>,
    definitions: BTreeMap<(String, String), (Digest, Option<Digest>, String)>,
    providers: BTreeMap<String, String>,
    history: BTreeMap<String, Json>,
}

impl Registry {
    fn spot<'a>(&mut self, doc: &'a Json, at: i64) -> Result<(&'a Json, &'static str)> {
        doc.config_fields(
            "spot reference",
            &["schema", "binding", "listings", "rows", "as_of_ns"],
        )?;
        let (catalog, reader) = inspect::source(doc, DepthRole::Reference)?;
        let binding = &reader.binding;
        let last = reader
            .events
            .as_slice()
            .last()
            .ok_or_else(|| mismatch("empty reference"))?;
        let mut active = None;
        for row in array(doc, "listings")? {
            let key = Digest::of_json(row).hex();
            if key == last.rules_version {
                active = Some(row);
            }
            self.history.entry(key).or_insert_with(|| row.clone());
        }
        let terms = active.ok_or_else(|| mismatch("reference terms"))?;
        let native = InstrumentId::new(terms.str_field("native")?)?;
        let current = catalog.resolve(&binding.venue, binding.product, &native, at, at)?;
        if current.digest().hex() != last.rules_version {
            return Err(mismatch("expired listing revision"));
        }
        // A snapshot already too old on its own arrival cannot be traded
        // by a historical strategy even if the final mark is fresh.
        let mut deadline = None;
        for event in reader.events.as_slice() {
            deadline = Some(
                cut_for_role(
                    event,
                    current,
                    binding,
                    &event.logical_time,
                    DepthRole::Reference,
                )?
                .cut_ref
                .original_deadline_ns,
            );
        }
        Ok((
            terms,
            if deadline.is_some_and(|t| at <= t) {
                "FRESH"
            } else {
                "STALE"
            },
        ))
    }

    fn describe(&mut self, entry: &Json, access: Access, sources: bool) -> Result<Json> {
        if sources {
            entry.config_fields(
                "market data route",
                &["id", "reference", "simulation", "name", "provider"],
            )?;
        } else {
            entry.config_fields("market entry", &["id", "reference", "simulation"])?;
        }
        let id = entry.str_field("id")?;
        ScopeId::new(id)?;
        if !id.as_bytes()[0].is_ascii_alphanumeric() || !self.ids.insert(id.to_owned()) {
            return Err(mismatch("ambiguous market id"));
        }
        let doc = field(entry, "reference")?;
        let at = doc.int_field("as_of_ns")?;
        let (terms, status) = match doc.str_field("schema")? {
            "local-depth-inspection/1" => self.spot(doc, at)?,
            "local-session-inspection/1" => {
                let mut observer = SessionObserver::open(doc)?;
                let calendar = field(doc, "calendar")?;
                let key = (
                    calendar.str_field("id")?.to_owned(),
                    calendar.str_field("revision")?.to_owned(),
                );
                let digest = Digest::of_json(calendar);
                if self
                    .calendars
                    .insert(key, digest)
                    .is_some_and(|old| old != digest)
                {
                    return Err(mismatch("conflicting calendar revision"));
                }
                for row in array(doc, "rows")? {
                    observer.push(row)?;
                }
                (field(doc, "terms")?, observer.status(at)?.0)
            }
            _ => return Err(mismatch("unknown reference market")),
        };
        let venue = terms.str_field("venue")?;
        let listing = terms.str_field("listing")?;
        let terms_digest = Digest::of_json(terms);
        let (source, name) = if sources {
            let source = match doc.str_field("schema")? {
                "local-depth-inspection/1" => field(doc, "binding")?,
                _ => field(doc, "source")?,
            }
            .str_field("alias")?;
            let name = entry.str_field("name")?;
            let provider = entry.str_field("provider")?;
            if name.is_empty()
                || name.trim() != name
                || name.len() > 128
                || name.chars().any(char::is_control)
                || source.is_empty()
                || source.trim() != source
                || source.len() > 128
                || source.chars().any(char::is_control)
                || provider.is_empty()
                || provider.trim() != provider
                || provider.len() > 128
                || provider.chars().any(char::is_control)
                || self
                    .providers
                    .insert(source.into(), provider.into())
                    .is_some_and(|old| old != provider)
            {
                return Err(mismatch("invalid data source or conflicting provider"));
            }
            // Only the independent observations may vary. A provider must not
            // replace venue terms or the session schedule for this listing.
            let identity = (
                terms_digest,
                doc.get("calendar").map(Digest::of_json),
                name.to_owned(),
            );
            if self
                .definitions
                .insert((venue.into(), listing.into()), identity.clone())
                .is_some_and(|prior| prior != identity)
            {
                return Err(mismatch("conflicting instrument definition"));
            }
            (source, name)
        } else {
            ("", "")
        };
        if !self
            .routes
            .insert((venue.to_owned(), listing.to_owned(), source.to_owned()))
        {
            return Err(mismatch("ambiguous local market"));
        }
        let profile = entry.get("simulation");
        let mut blocked = None;
        if let Some(config) = profile {
            for mode in [Mode::Backtest, Mode::Paper] {
                let (_, reason) = prepare(doc, config, mode, status)?;
                blocked = blocked.or(reason);
            }
        }
        let ops = operations(profile.is_some(), access, status, blocked);
        let mut result = Json::object();
        if sources {
            result = result
                .set("name", Json::str(name))
                .set("data_source", Json::str(source))
                .set("provider", Json::str(entry.str_field("provider")?));
        }
        Ok(result
            .set("id", Json::str(id))
            .set("venue", Json::str(venue))
            .set("listing", Json::str(listing))
            .set("native", terms.get("native").cloned().unwrap_or(Json::Null))
            .set("base", Json::str(terms.str_field("base")?))
            .set("quote", Json::str(terms.str_field("quote")?))
            .set("model", Json::str(terms.str_field("model")?))
            .set("terms_sha256", Json::str(terms_digest.hex()))
            .set(
                "revision",
                Json::str(terms.int_field("revision")?.to_string()),
            )
            .set("as_of_ns", Json::str(at.to_string()))
            .set("status", Json::str(status))
            .set("operations", ops))
    }
}

// A simulation needs a second, explicit source binding and its own funded
// program. Only verified reference data and terms may be shared.
fn prepare(
    reference: &Json,
    config: &Json,
    mode: Mode,
    status: &str,
) -> Result<(Json, Option<&'static str>)> {
    let (request, blocked) = match reference.str_field("schema")? {
        "local-depth-inspection/1" => {
            config.config_fields(
                "spot simulation profile",
                &[
                    "schema",
                    "binding",
                    "run",
                    "wallet",
                    "capital",
                    "max_order_notional",
                    "venue_base",
                    "venue_quote",
                    "strategies",
                ],
            )?;
            let binding = field(config, "binding")?;
            if config.str_field("schema")? != "local-spot-profile/1"
                || binding.str_field("authorized_scope")? != DepthRole::Simulation.scope()
                || &binding
                    .clone()
                    .set("authorized_scope", Json::str(DepthRole::Reference.scope()))
                    != field(reference, "binding")?
            {
                return Err(mismatch("spot simulation binding"));
            }
            let req = config
                .clone()
                .set("schema", Json::str("local-cash-run/3"))
                .set("mode", Json::str(mode.as_str()))
                .set("listings", field(reference, "listings")?.clone())
                .set("rows", field(reference, "rows")?.clone())
                .set("as_of_ns", field(reference, "as_of_ns")?.clone());
            let contract = Contract::read(&req, Digest::of_json(&req))?;
            if status == "FRESH" {
                contract.open(|_, _| Ok(()))?;
            } else {
                // Validate funding and programs for a stale entry without
                // substituting a different closing price or observation time.
                let (catalog, src) = inspect::source(&req, DepthRole::Simulation)?;
                let b = src.simulation_binding()?;
                let at = req.int_field("as_of_ns")?;
                let rows = array(&req, "rows")?;
                let sample = rows.first().ok_or_else(|| mismatch("empty spot tape"))?;
                let terms = catalog.resolve(
                    &b.venue,
                    b.product,
                    &InstrumentId::new(sample.str_field("native")?)?,
                    at,
                    at,
                )?;
                Run::open(&req, contract.pin, mode, terms, rows.len())?;
            }
            (req, None)
        }
        "local-session-inspection/1" => catalog_program(reference, config, mode)?,
        _ => return Err(mismatch("local simulation profile")),
    };
    if request.canonical_bytes().len() > INPUT_LIMIT {
        return Err(mismatch("local simulation size"));
    }
    Ok((request, blocked))
}

pub struct Catalog {
    document: Json,
    report: Json,
}

impl Catalog {
    /// Check the original file bytes separately from the effective capability
    /// pin. Whitespace changes invalidate a saved selection too.
    pub fn read(input: impl Read, pin: &str, access: Access) -> Result<Self> {
        let mut bytes = Vec::new();
        input
            .take(INPUT_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| mismatch("catalog input"))?;
        let document = verified(&bytes, pin, INPUT_LIMIT)?;
        document.config_fields("local catalog", &["schema", "markets"])?;
        let entries = array(&document, "markets")?;
        let sources = match document.str_field("schema")? {
            "local-market-catalog/1" => false,
            "local-market-catalog/2" => true,
            _ => return Err(mismatch("unknown local catalog")),
        };
        if !(1..=64).contains(&entries.len()) {
            return Err(mismatch("local catalog schema or count"));
        }
        let mut registry = Registry::default();
        let markets = entries
            .iter()
            .map(|e| registry.describe(e, access, sources))
            .collect::<Result<Vec<_>>>()?;
        if !registry.history.is_empty() {
            let history = Json::array(registry.history.into_values().collect());
            LocalListings::read(&history, Digest::of_json(&history))?;
        }
        let mut report = Json::object()
            .set(
                "schema",
                Json::str(if sources {
                    "local-market-capabilities/2"
                } else {
                    "local-market-capabilities/1"
                }),
            )
            .set(
                "scope",
                Json::str(match access {
                    Access::Research => "RESEARCH",
                    Access::Paper => "PAPER",
                }),
            )
            .set("catalog_sha256", Json::str(Digest::of(&bytes).hex()))
            .set("markets", Json::array(markets));
        let digest = Digest::of_json(&report);
        report = report.set("capabilities_sha256", Json::str(digest.hex()));
        Ok(Self { document, report })
    }

    pub fn capabilities(&self, expected: Option<&str>) -> Result<&Json> {
        if expected.is_some_and(|v| self.report.str_field("capabilities_sha256").ok() != Some(v)) {
            return Err(mismatch(STALE));
        }
        Ok(&self.report)
    }

    /// Select solely by catalog ID. No replacement terms, executable, order,
    /// clock, account or strategy may be supplied with a selection.
    pub fn run(&self, expected: &str, id: &str, action: &str) -> Result<Json> {
        self.execute(expected, id, action, None)
    }

    pub fn settle(
        &self,
        expected: &str,
        id: &str,
        action: &str,
        previous: &str,
        clocks: &[i64],
    ) -> Result<Json> {
        if !matches!(action, "BACKTEST" | "PAPER") {
            return Err(mismatch("delivery mode"));
        }
        self.execute(
            expected,
            id,
            action,
            Some((Digest::parse_hex(previous)?, clocks)),
        )
    }

    fn execute(
        &self,
        expected: &str,
        id: &str,
        action: &str,
        delivery: Option<(Digest, &[i64])>,
    ) -> Result<Json> {
        let report = self.capabilities(Some(expected))?;
        let markets = array(report, "markets")?;
        let index = markets
            .iter()
            .position(|m| m.str_field("id").ok() == Some(id))
            .ok_or_else(|| mismatch("unknown market"))?;
        let market = &markets[index];
        if !field(market, "operations")?
            .get(action)
            .ok_or_else(|| mismatch("unknown operation"))?
            .bool_field("ready")?
        {
            return Err(mismatch("local market not ready"));
        }
        let entry = &array(&self.document, "markets")?[index];
        let reference = field(entry, "reference")?;
        if action == "OBSERVE" {
            let data = reference.canonical_bytes();
            return inspect::inspect_reference(data.as_slice(), &Digest::of(&data).hex());
        }
        let mode = match action {
            "BACKTEST" => Mode::Backtest,
            "PAPER" => Mode::Paper,
            _ => return Err(mismatch("local operation")),
        };
        let (request, blocked) = prepare(
            reference,
            field(entry, "simulation")?,
            mode,
            market.str_field("status")?,
        )?;
        if blocked.is_some() {
            return Err(mismatch("local simulation unavailable"));
        }
        if let Some((previous, clocks)) = delivery {
            let report =
                myrmeon_core::delivery::settle_catalog_program(&request, previous, clocks)?;
            if report.canonical_bytes().len() > REPORT_LIMIT {
                return Err(mismatch("delivery report size"));
            }
            return Ok(report);
        }
        let data = request.canonical_bytes();
        run_pinned(data.as_slice(), &Digest::of(&data).hex(), None, None)
    }
}
