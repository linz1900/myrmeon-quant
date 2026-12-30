//! Verify a private historical inventory without opening a Service or
//! interpreting any archive field as a path or an executable command.
use super::{Digest, EconError, Json, Path, Result};
use myrmeon_core::migration::{checked_closed_copy, Comparison};
use myrmeon_core::{
    event::MarketCut, json::MAX_DOCUMENT_BYTES, sha256::Sha256, strategy::StrategyManifest,
};
use std::{collections::BTreeSet, fs, io::Read};

const HISTORIES: [&str; 5] = [
    "worker",
    "commands",
    "authority",
    "external_delivery",
    "published_checkpoints",
];

fn invalid() -> EconError {
    EconError::Conflict {
        what: "HISTORICAL_INPUT_UNVERIFIED",
    }
}

fn field<'a>(v: &'a Json, key: &str) -> Result<&'a Json> {
    v.get(key).ok_or_else(invalid)
}

fn pin(value: &Json) -> Result<Digest> {
    let raw = value.as_str().ok_or_else(invalid)?;
    let digest = Digest::parse_hex(raw)?;
    if digest == Digest::ZERO || raw != digest.hex() {
        return Err(invalid());
    }
    Ok(digest)
}

fn ordinary(path: &Path, directory: bool) -> Result<u64> {
    let m = fs::symlink_metadata(path).map_err(|_| invalid())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    if m.file_type().is_symlink()
        || if directory {
            !m.is_dir()
        } else {
            !m.is_file() || m.len() == 0
        }
    {
        return Err(invalid());
    }
    Ok(m.len())
}

struct Inventory<'a> {
    root: &'a Path,
    checked: BTreeSet<Digest>,
    bytes: u64,
}

impl Inventory<'_> {
    // Read and hash the same bytes. The inventory contains only digest names.
    // Read large binaries and opaque frontier captures in bounded chunks.
    fn read(&mut self, reference: &Json, json: bool) -> Result<Vec<u8>> {
        self.read_limit(reference, json.then_some(MAX_DOCUMENT_BYTES as u64))
    }

    fn read_limit(&mut self, reference: &Json, collect: Option<u64>) -> Result<Vec<u8>> {
        let expected = pin(reference)?;
        if collect.is_none() && self.checked.contains(&expected) {
            return Ok(Vec::new());
        }
        let path = self.root.join(expected.hex());
        let size = ordinary(&path, false)?;
        self.bytes = self.bytes.checked_add(size).ok_or_else(invalid)?;
        if self.bytes > 8 << 30 || collect.is_some_and(|cap| size > cap) {
            return Err(invalid());
        }
        let mut input = fs::File::open(&path).map_err(|_| invalid())?.take(size + 1);
        let mut hash = Sha256::new();
        let mut bytes = Vec::new();
        let mut count = 0;
        let mut buf = [0u8; 32768];
        loop {
            let n = input.read(&mut buf).map_err(|_| invalid())?;
            if n == 0 {
                break;
            }
            count += n as u64;
            hash.update(&buf[..n]);
            if collect.is_some() {
                bytes.extend_from_slice(&buf[..n]);
            }
        }
        if count != size
            || Digest::from_bytes(hash.finalize()) != expected
            || ordinary(&path, false)? != size
        {
            return Err(invalid());
        }
        self.checked.insert(expected);
        Ok(bytes)
    }

    fn doc(&mut self, reference: &Json) -> Result<Json> {
        let bytes = self.read(reference, true)?;
        Json::parse(std::str::from_utf8(&bytes).map_err(|_| invalid())?)
    }

    fn check(&mut self, copy: &Json, mut observed: Option<&mut Inventory<'_>>) -> Result<Json> {
        let frontiers = field(copy, "frontiers")?;
        let manifest = self.doc(field(frontiers, "run_manifest")?)?;
        let opening = field(copy, "opening")?;
        let config = field(opening, "config")?;
        let descriptor = field(config, "descriptor")?;
        manifest.config_fields(
            "run inventory",
            &[
                "schema",
                "opening",
                "configuration",
                "event_schema",
                "features",
                "service",
                "journal",
                "worker",
                "models",
                "rules",
                "strategies",
                "schedules",
                "cuts",
            ],
        )?;
        if manifest.str_field("schema")? != "myrmeon-run-manifest/1"
            || pin(field(&manifest, "opening")?)? != Digest::of_json(opening)
            || pin(field(&manifest, "configuration")?)? != Digest::of_json(config)
            || manifest.str_field("event_schema")? != "myrmeon-domain-event/2"
            || descriptor.str_field("mode")? != "LIVE_CONTROLLED"
        {
            return Err(invalid());
        }

        let mut features = BTreeSet::new();
        for name in field(&manifest, "features")?
            .as_array()
            .ok_or_else(invalid)?
        {
            let name = name.as_str().ok_or_else(invalid)?;
            if name.is_empty() || name.trim() != name || !features.insert(name) {
                return Err(invalid());
            }
        }
        for name in ["service", "worker", "journal", "models"] {
            self.read(field(&manifest, name)?, false)?;
        }
        for name in HISTORIES {
            let witness = field(frontiers, name)?;
            match observed.as_deref_mut() {
                Some(later) => later.read(witness, false)?,
                None => self.read(witness, false)?,
            };
        }
        let mut schedules = BTreeSet::new();
        for key in field(&manifest, "schedules")?
            .as_array()
            .ok_or_else(invalid)?
        {
            let id = pin(key)?;
            if !schedules.insert(id) {
                return Err(invalid());
            }
            self.read(key, false)?;
        }
        let rules = field(&manifest, "rules")?.as_object().ok_or_else(invalid)?;
        for (revision, key) in rules {
            if revision.trim().is_empty() {
                return Err(invalid());
            }
            let rule = self.doc(key)?;
            rule.config_fields(
                "rule input",
                &[
                    "schema",
                    "revision",
                    "venue",
                    "instrument",
                    "product",
                    "definition",
                ],
            )?;
            if rule.str_field("schema")? != "myrmeon-rule-input/1"
                || rule.str_field("revision")? != revision
                || ["venue", "instrument", "product"]
                    .iter()
                    .any(|key| rule.get(key) != descriptor.get(key))
            {
                return Err(invalid());
            }
            self.read(field(&rule, "definition")?, false)?;
        }
        let mut versions = std::collections::BTreeMap::new();
        let strategies = field(&manifest, "strategies")?
            .as_object()
            .ok_or_else(invalid)?;
        for (id, key) in strategies {
            let artifact = self.doc(key)?;
            let scope = field(&artifact, "execution_scope")?;
            let original = StrategyManifest::from_json(field(&artifact, "manifest")?)?;
            myrmeon_core::strategy::Program::from_json(field(&artifact, "program")?)?;
            let product = descriptor.str_field("product")?;
            versions.insert(id.as_str(), original.strategy_version.clone());
            if artifact.str_field("schema")? != "myrmeon-manifest-validation-request/1"
                || original.strategy_id.as_str() != id
                || !original
                    .product_compat
                    .iter()
                    .any(|p| p.as_str() == product)
                || original
                    .calculation_plan
                    .as_ref()
                    .is_none_or(|plan| plan.digest() != original.artifact_digest)
                || !original.mode_compat.iter().any(|v| v == "LIVE_CONTROLLED")
                || ["venue", "instrument", "product"]
                    .iter()
                    .any(|key| scope.get(key) != descriptor.get(key))
            {
                return Err(invalid());
            }
        }
        let cuts = field(&manifest, "cuts")?.as_object().ok_or_else(invalid)?;
        for (id, key) in cuts {
            let doc = self.doc(key)?;
            let cut = MarketCut::from_json(&doc)?;
            if cut.to_json() != doc
                || cut.cut_ref.apply_sequence == 0
                || cut.cut_ref.apply_sequence > i64::MAX as u64
                || cut.cut_ref.source_generation > i64::MAX as u64
                || cut.cut_ref.digest().hex() != *id
                || !rules.contains_key(&cut.cut_ref.rules_version)
                || !schedules.contains(&cut.cut_ref.schedule_digest)
                || cut.venue.as_str() != descriptor.str_field("venue")?
                || cut.instrument.as_str() != descriptor.str_field("instrument")?
                || cut.cut_ref.logical_time.timeline_id.as_str() != opening.str_field("timeline")?
            {
                return Err(invalid());
            }
        }
        let mut decisions = 0;
        for event in field(copy, "events")?.as_array().ok_or_else(invalid)? {
            if event.str_field("schema")? != manifest.str_field("event_schema")?
                || event.get("logical_run") != config.get("logical_run")
                // DomainEvent/2 uses the risk domain as its stream identity,
                // which can differ from the configuration's domain_id.
                || event.get("domain_id") != descriptor.get("risk_domain")
            {
                return Err(invalid());
            }
            let payload = field(event, "payload")?;
            if let Some(proposal) = payload.get("original_proposal") {
                let raw = field(proposal, "cut_ref")?;
                let cut = myrmeon_core::event::ExactCutRef::from_json(raw)?;
                let owner = proposal.str_field("strategy_instance")?;
                let decision = field(proposal, "decision_key")?;
                let trigger = field(proposal, "trigger_key")?;
                if decision.str_field("strategy_id")? != owner
                    || versions.get(owner).map(String::as_str)
                        != Some(decision.str_field("strategy_version")?)
                    || trigger.get("schedule_digest") != raw.get("schedule_digest")
                    || trigger.get("scope") != raw.get("scope")
                    || trigger.get("mode") != descriptor.get("mode")
                    || trigger.get("logical_run") != config.get("logical_run")
                    || cut.to_json() != *raw
                    || !cuts.contains_key(&cut.digest().hex())
                    || event.str_field("strategy_instance")? != owner
                    || proposal.get("logical_run") != config.get("logical_run")
                {
                    return Err(invalid());
                }
                decisions += 1;
            } else if matches!(
                event.str_field("type")?,
                "DECISION_ACCEPTED" | "DECISION_REJECTED"
            ) {
                return Err(invalid());
            }
        }
        Ok(Json::object()
            .set("objects", Json::int(self.checked.len() as i64))
            .set("features", Json::int(features.len() as i64))
            .set("cuts", Json::int(cuts.len() as i64))
            .set("strategies", Json::int(strategies.len() as i64))
            .set("decisions", Json::int(decisions)))
    }
}

fn inventory(root: &Path) -> Result<Inventory<'_>> {
    if !root.is_absolute()
        || root
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(invalid());
    }
    #[cfg(windows)]
    if !matches!(root.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return Err(invalid());
    }
    for ancestor in root.ancestors() {
        ordinary(ancestor, true)?;
    }
    Ok(Inventory {
        root,
        checked: BTreeSet::new(),
        bytes: 0,
    })
}

pub(super) fn inspect(data: &[u8], expected: Digest, root: &Path) -> Result<(Json, Comparison)> {
    let (verification, comparison) = checked_closed_copy(data, expected)?;
    let copy =
        Json::parse_persisted_economic_state(std::str::from_utf8(data).map_err(|_| invalid())?)?;
    let evidence = inventory(root)?.check(&copy, None)?;
    Ok((
        Json::object()
            .set("schema", Json::str("myrmeon-closed-archive-result/1"))
            .set("verification", verification)
            .set("inventory", evidence)
            .set("send_authority", Json::Bool(false)),
        comparison,
    ))
}

/// The later observer must supply actual bytes for the five outside histories,
/// the fresh stopped copy and the installed diagnostic. Never infer absence.
pub(super) fn recheck(
    data: &[u8],
    expected: Digest,
    root: &Path,
    observed: Digest,
    later: &Path,
    repair: bool,
) -> Result<Json> {
    use myrmeon_core::migration::{Publication, ReadOnlyPath, CLOSED_COPY_LIMIT};
    let (receipt, original) = inspect(data, expected, root)?;
    let mut fresh = inventory(later)?;
    if fs::canonicalize(root).map_err(|_| invalid())?
        == fs::canonicalize(later).map_err(|_| invalid())?
    {
        return Err(invalid());
    }
    let observation = fresh.doc(&Json::str(observed.hex()))?;
    let transition = match observation.str_field("schema")? {
        "myrmeon-interrupted-archive/1" => {
            observation.config_fields(
                "later observation",
                &["schema", "original", "current", "histories", "comparison"],
            )?;
            None
        }
        "myrmeon-interrupted-archive/2" if repair => {
            observation.config_fields(
                "later observation",
                &["schema", "original", "current", "histories", "comparison", "transition"],
            )?;
            Some(field(&observation, "transition")?)
        }
        _ => return Err(invalid()),
    };
    if pin(field(&observation, "original")?)? != expected {
        return Err(invalid());
    }
    let current = field(&observation, "current")?;
    let current_pin = pin(current)?;
    if (current_pin != expected) != repair {
        return Err(invalid());
    }
    let raw = fresh.read_limit(current, Some(CLOSED_COPY_LIMIT))?;
    let (now, check) = checked_closed_copy(&raw, current_pin)?;
    let histories = field(&observation, "histories")?;
    histories.config_fields("fresh histories", &HISTORIES)?;
    let mut prior = inventory(root)?;
    for name in HISTORIES {
        let witness = field(histories, name)?;
        if witness != field(check.report(), name)? {
            return Err(invalid());
        }
        let before = field(original.report(), name)?;
        if repair && witness != before {
            // Changed opaque histories need literal append-only custody.
            let old = prior.read_limit(before, Some(CLOSED_COPY_LIMIT))?;
            let new = fresh.read_limit(witness, Some(CLOSED_COPY_LIMIT))?;
            if !history_extends(&old, &new) {
                return Err(invalid());
            }
        } else {
            fresh.read(witness, false)?;
        }
    }
    let published = field(&observation, "comparison")?;
    if pin(published)? != Digest::of_json(original.report()) {
        return Err(invalid());
    }
    let raw_report = fresh.read_limit(published, Some(CLOSED_COPY_LIMIT))?;
    let report = Json::parse_persisted_economic_state(
        std::str::from_utf8(&raw_report).map_err(|_| invalid())?,
    )?;
    if repair {
        if &report != original.report() {
            return Err(invalid());
        }
        let latest = Json::parse_persisted_economic_state(
            std::str::from_utf8(&raw).map_err(|_| invalid())?,
        )?;
        let before = field(field(&receipt, "verification")?, "run_manifest")?;
        let after = field(&now, "run_manifest")?;
        if let Some(boundary) = transition {
            // Version 2 carries a complete second inventory. Never fall back
            // to a prior object if the successor did not retain that input.
            check_transition(boundary, &report, before, after)?;
            let old = prior.doc(before)?;
            let new = fresh.doc(after)?;
            check_historical_inputs(&old, &new)?;
            fresh.check(&latest, None)?;
        } else {
            if before != after {
                return Err(invalid());
            }
            prior.check(&latest, Some(&mut fresh))?;
        }
        return original.forward_closed_copy(&check, latest);
    }
    if original.after_interruption(&check, Publication::Published(&report))?
        != ReadOnlyPath::PublishedCopy
    {
        return Err(invalid());
    }
    Ok(Json::object()
        .set("schema", Json::str("myrmeon-interrupted-archive-result/1"))
        .set("path", Json::str("READ_ONLY_COMPARISON"))
        .set("original", Json::str(expected.hex()))
        .set("observation", Json::str(observed.hex()))
        .set("comparison", published.clone())
        .set("sequence", field(&report, "end_sequence")?.clone())
        .set("send_authority", Json::Bool(false)))
}

// Both manifests are independently validated by Inventory::check. A new
// executable or an additional observation may extend the same history.
// A new interpretation of an old definition cannot.
fn check_historical_inputs(old: &Json, new: &Json) -> Result<()> {
    for key in [
        "schema", "event_schema", "opening", "configuration", "features", "models",
        "strategies", "rules", "schedules",
    ] {
        if field(old, key)? != field(new, key)? {
            return Err(invalid());
        }
    }
    let cuts = field(new, "cuts")?.as_object().ok_or_else(invalid)?;
    for (id, digest) in field(old, "cuts")?.as_object().ok_or_else(invalid)? {
        if cuts.get(id) != Some(digest) {
            return Err(invalid());
        }
    }
    Ok(())
}

fn check_transition(boundary: &Json, report: &Json, before: &Json, after: &Json) -> Result<()> {
    boundary.config_fields(
        "stopped program transition",
        &["previous_manifest", "next_manifest", "end_sequence", "end_event", "journal"],
    )?;
    if pin(before)? == pin(after)?
        || field(boundary, "previous_manifest")? != before
        || field(boundary, "next_manifest")? != after
    {
        return Err(invalid());
    }
    for key in ["end_sequence", "end_event", "journal"] {
        if field(boundary, key)? != field(report, key)? {
            return Err(invalid());
        }
    }
    Ok(())
}

fn history_extends(old: &[u8], new: &[u8]) -> bool {
    !old.is_empty() && new.len() > old.len() && new.starts_with(old)
}

#[test]
fn m14_forward_history_keeps_every_original_byte() {
    assert!(history_extends(b"one\n", b"one\ntwo\n"));
    for wrong in [b"one".as_slice(), b"one\n", b"two\none\n", b"onE\ntwo\n"] {
        assert!(!history_extends(b"one\n", wrong));
    }
    assert!(!history_extends(b"", b"two\n"));
}

#[test]
fn m14_program_change_keeps_historical_rules_and_all_original_cuts() {
    let mut before = Json::object().set("cuts", Json::object().set("a", Json::str("first")));
    for k in ["schema", "event_schema", "opening", "configuration", "features",
              "models", "strategies", "rules", "schedules", "service"] {
        before = before.set(k, Json::str(k));
    }
    let more = field(&before, "cuts").unwrap().clone().set("b", Json::str("next"));
    let next = before.clone().set("service", Json::str("other")).set("cuts", more);
    assert!(check_historical_inputs(&before, &next).is_ok());
    for key in ["rules", "models", "features", "configuration", "strategies", "schedules"] {
        assert!(check_historical_inputs(&before, &next.clone().set(key, Json::Null)).is_err());
    }
    for cuts in [Json::object(), Json::object().set("a", Json::str("second"))] {
        assert!(check_historical_inputs(&before, &next.clone().set("cuts", cuts)).is_err());
    }
}
