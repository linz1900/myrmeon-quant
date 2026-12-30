//! Strategy callbacks choose named values once per decision, never orders or receipts.
//! State flows through normal STATE/SET_STATE registers and native checkpoints.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub type Inputs = BTreeMap<String, i128>;
pub type Outputs = BTreeMap<String, Option<i128>>;
pub type External = fn(&Spec, &Inputs, i64, Digest) -> Result<Outputs>;
pub struct Definition {
    pub name: &'static str,
    pub version: i64,
    pub source: &'static [u8],
    pub inputs: &'static [&'static str],
    pub outputs: &'static [&'static str],
    pub on_event: fn(&Inputs, i64) -> Result<Outputs>,
}

pub mod inventory_target;
static REGISTRY: &[Definition] = &[inventory_target::DEFINITION];

pub fn catalog() -> Json {
    let list = |x: &[&str]| Json::array(x.iter().map(|v| Json::str(*v)).collect());
    Json::array(
        REGISTRY
            .iter()
            .map(|d| {
                Json::object()
                    .set("name", Json::str(d.name))
                    .set("version", Json::int(d.version))
                    .set("source_sha256", Json::str(Digest::of(d.source).hex()))
                    .set("inputs", list(d.inputs))
                    .set("outputs", list(d.outputs))
            })
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub name: String,
    pub version: i64,
    pub digest: Digest,
    pub inputs: BTreeMap<String, Operand>,
    pub outputs: BTreeSet<String>,
    index: Option<usize>,
    pub rust_process: bool,
    pub events: bool,
    pub paper_replay: Option<Json>,
}
fn invalid() -> EconError {
    EconError::Unsupported("invalid custom strategy name, version, digest, inputs or outputs")
}
fn valid_key(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
// An opt-in contract for a reviewed, side-effect-free external callback.
// Keep all fields in the program digest and reject ambiguous encodings.
fn validate_profile(p: &Json, source: Digest, language: &str) -> Result<()> {
    p.config_fields("PAPER replay", &["schema", "protocol", "source_sha256", "runtime", "registers"])?;
    if p.str_field("schema")? != "myrmeon-paper-reducer/1"
        || p.str_field("protocol")? != "myrmeon-strategy-step/2"
        || p.str_field("source_sha256")? != source.hex()
        || p.canonical_bytes().len() > 8192
    {
        return Err(invalid());
    }
    let runtime = p.get("runtime").and_then(Json::as_object).ok_or_else(invalid)?;
    let keys: &[&str] = if language == "PYTHON" {
        &["host", "interpreter", "profile", "sdk"]
    } else {
        &["executable"]
    };
    if !runtime.keys().map(String::as_str).eq(keys.iter().copied()) {
        return Err(invalid());
    }
    for (key, value) in runtime {
        let text = value.as_str().ok_or_else(invalid)?;
        let d = Digest::parse_hex(text)?;
        if d == Digest::ZERO || d.hex() != text || (key == "executable" && d != source) {
            return Err(invalid());
        }
    }
    let registers = p.get("registers").and_then(Json::as_array).ok_or_else(invalid)?;
    if !(1..=16).contains(&registers.len()) {
        return Err(invalid());
    }
    let mut fills = false;
    for register in registers {
        let rules = register.as_object().ok_or_else(invalid)?;
        if rules.is_empty() {
            return Err(invalid());
        }
        for (kind, rule) in rules {
            if !matches!(kind.as_str(), "FILL_APPLIED" | "ORDER_TERMINAL" | "ORDER_INSTALLED"
                | "TRANSPORT_INSTALLED" | "ORDER_SENT" | "ORDER_ACKNOWLEDGED" | "RESERVATION_RELEASED") {
                return Err(invalid());
            }
            fills |= kind == "FILL_APPLIED";
            rule.config_fields("PAPER transition", &["op", "value"])?;
            if !matches!(rule.str_field("op")?, "sum" | "set" | "min" | "max") {
                return Err(invalid());
            }
            let value = rule.str_field("value")?;
            if !matches!(value, "price" | "qty" | "fee" | "gross_quote" | "filled_qty" | "released")
                && crate::fixed::Cash::parse(value)?.to_canonical() != value
            {
                return Err(invalid());
            }
        }
    }
    if !fills {
        return Err(invalid());
    }
    Ok(())
}

impl Spec {
    pub fn external(&self) -> bool {
        self.index.is_none()
    }
    pub(super) fn parse(v: &Json) -> Result<Self> {
        v.config_fields(
            "CUSTOM_STRATEGY",
            &[
                "kind",
                "name",
                "version",
                "source_sha256",
                "language",
                "inputs",
                "outputs",
                "events",
                "paper_replay",
            ],
        )?;
        let name = v.str_field("name")?;
        let version = v.int_field("version")?;
        let digest = Digest::parse_hex(v.str_field("source_sha256")?)?;
        let args = v
            .get("inputs")
            .and_then(Json::as_object)
            .ok_or_else(invalid)?;
        let raw = v
            .get("outputs")
            .and_then(Json::as_array)
            .ok_or_else(invalid)?;
        if !valid_key(name)
            || version < 1
            || digest == Digest::ZERO
            || args.len() > 64
            || raw.is_empty()
            || raw.len() > 32
        {
            return Err(invalid());
        }
        let mut inputs = BTreeMap::new();
        for (key, operand) in args {
            if !valid_key(key) || uses_output(operand) {
                return Err(invalid());
            }
            inputs.insert(key.clone(), Operand::from_json(operand)?);
        }
        let mut outputs = BTreeSet::new();
        for key in raw {
            let key = key.as_str().ok_or_else(invalid)?;
            if !valid_key(key) || !outputs.insert(key.to_owned()) {
                return Err(invalid());
            }
        }
        let index = match v.str_field("language")? {
            "PYTHON" | "RUST_PROCESS" => None,
            "RUST" => {
                let mut entries = REGISTRY
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| d.name == name && d.version == version);
                let (i, d) = entries.next().ok_or_else(invalid)?;
                if entries.next().is_some()
                    || digest != Digest::of(d.source)
                    || d.inputs.len() != inputs.len()
                    || d.inputs.iter().any(|k| !inputs.contains_key(*k))
                    || d.outputs.len() != outputs.len()
                    || d.outputs.iter().any(|k| !outputs.contains(*k))
                {
                    return Err(invalid());
                }
                Some(i)
            }
            _ => return Err(invalid()),
        };
        let events = match v.get("events") {
            None => false,
            Some(Json::Bool(true)) if index.is_none() => true,
            _ => return Err(invalid()),
        };
        let paper_replay = v.get("paper_replay").cloned();
        if let Some(profile) = &paper_replay {
            if !events || index.is_some() {
                return Err(invalid());
            }
            validate_profile(profile, digest, v.str_field("language")?)?;
        }
        Ok(Self {
            paper_replay,
            events,
            name: name.into(),
            version,
            digest,
            inputs,
            outputs,
            index,
            rust_process: v.str_field("language")? == "RUST_PROCESS",
        })
    }
    pub(super) fn json(&self) -> Json {
        let mut base = Json::object();
        if let Some(profile) = &self.paper_replay {
            base = base.set("paper_replay", profile.clone());
        }
        (if self.events { base.set("events", Json::Bool(true)) } else { base })
            .set("kind", Json::str("CUSTOM_STRATEGY"))
            .set("name", Json::str(&self.name))
            .set("version", Json::int(self.version))
            .set(
                "language",
                Json::str(if self.rust_process {
                    "RUST_PROCESS"
                } else if self.external() {
                    "PYTHON"
                } else {
                    "RUST"
                }),
            )
            .set("source_sha256", Json::str(self.digest.hex()))
            .set(
                "inputs",
                Json::Object(
                    self.inputs
                        .iter()
                        .map(|(k, v)| (k.clone(), v.to_json()))
                        .collect(),
                ),
            )
            .set(
                "outputs",
                Json::array(self.outputs.iter().map(Json::str).collect()),
            )
    }
    pub(super) fn invoke(
        &self,
        resolve: impl Fn(&Operand) -> Result<Option<i128>>,
        time: i64,
        trigger: &TriggerKey,
        host: Option<External>,
    ) -> Result<Option<Outputs>> {
        let mut args = Inputs::new();
        for (key, value) in &self.inputs {
            let Some(v) = resolve(value)? else {
                // No callback observed this input. A successful idle callback
                // instead returns its declared keys with absent values.
                return Ok(None);
            };
            args.insert(key.clone(), v);
        }
        let result = match self.index {
            Some(i) => std::panic::catch_unwind(|| (REGISTRY[i].on_event)(&args, time))
                .map_err(|_| EconError::Unsupported("custom Rust strategy panicked"))??,
            None => host.ok_or(EconError::Unsupported(
                "External strategy requires an explicit callback driver",
            ))?(self, &args, time, trigger.digest())?,
        };
        if !result.keys().eq(self.outputs.iter()) {
            return Err(invalid());
        }
        Ok(Some(result))
    }
}
fn uses_output(value: &Json) -> bool {
    match value {
        Json::Object(items) => {
            value.get("kind").and_then(Json::as_str) == Some("STRATEGY_OUTPUT")
                || items.values().any(uses_output)
        }
        Json::Array(items) => items.iter().any(uses_output),
        _ => false,
    }
}
impl Program {
    pub fn custom(&self) -> Option<&Spec> {
        self.rules.first().and_then(|r| match &r.action {
            RuleAction::Custom(spec) => Some(spec),
            _ => None,
        })
    }
    /// The existing with_economic_events SDK emits this exact contiguous
    /// block after CUSTOM_STRATEGY. Identify it once without changing program
    /// bytes or treating arbitrary state with an event_ prefix as a baseline.
    /// Return the exclusive end of the prefix, or zero for ordinary programs.
    pub(super) fn callback_baseline_end(&self) -> usize {
        use EconomicField::*;
        let Some(spec) = self.custom().filter(|spec| spec.external()) else {
            return 0;
        };
        let fields = [
            ("initialized", Operand::Const(crate::fixed::SCALE)),
            ("settled", Operand::Position),
            ("working", Operand::Economic(GrossOpen)),
            ("reserved", Operand::Economic(Reserved)),
            ("fees", Operand::Economic(QuoteFeesPaid)),
            ("funding", Operand::Economic(SettledFunding)),
        ];
        for (i, (key, source)) in fields.iter().enumerate() {
            let name = format!("event_{key}");
            let assigned = self.rules.get(i + 1).is_some_and(|rule| {
                rule.id == name
                    && rule.when == Expr::Always
                    && matches!(&rule.action, RuleAction::SetState { name: dest, value }
                        if dest == &name && value == source)
            });
            let previous = spec.inputs.get(&format!("previous_{key}"));
            if !assigned
                || spec.inputs.get(*key) != Some(source)
                || !matches!(previous, Some(Operand::State { name: saved, initial: 0 }) if saved == &name)
            {
                return if *key == "funding" { i + 1 } else { 0 };
            }
        }
        fields.len() + 1
    }

    pub fn requires_external_strategy(&self) -> bool {
        self.custom().is_some_and(Spec::external)
    }
}

#[cfg(test)]
mod economic_baselines {
    use super::*;

    #[test]
    fn s03_only_the_sdk_block_is_conditional_on_callback_success() {
        let mut spec = Spec {
            name: "fixture".into(),
            version: 1,
            digest: Digest::of(b"fixture"),
            inputs: BTreeMap::new(),
            outputs: BTreeSet::from(["sample".into()]),
            index: None,
            rust_process: false,
            events: false,
            paper_replay: None,
        };
        let mut rules = Vec::new();
        for (key, value) in [
            ("initialized", Operand::Const(crate::fixed::SCALE)),
            ("settled", Operand::Position),
            ("working", Operand::Economic(EconomicField::GrossOpen)),
            ("reserved", Operand::Economic(EconomicField::Reserved)),
            ("fees", Operand::Economic(EconomicField::QuoteFeesPaid)),
            ("funding", Operand::Economic(EconomicField::SettledFunding)),
        ] {
            let name = format!("event_{key}");
            spec.inputs.insert(key.into(), value.clone());
            spec.inputs.insert(
                format!("previous_{key}"),
                Operand::State { name: name.clone(), initial: 0 },
            );
            rules.push(Rule {
                id: name.clone(),
                when: Expr::Always,
                action: RuleAction::SetState { name, value },
            });
        }
        rules.insert(0, Rule {
            id: "callback".into(),
            when: Expr::Always,
            action: RuleAction::Custom(spec),
        });
        let mut program = Program { rules };
        assert_eq!(program.callback_baseline_end(), 7);
        program.rules[6].action = RuleAction::SetState {
            name: "event_funding".into(),
            value: Operand::Position,
        };
        assert_eq!(program.callback_baseline_end(), 6);
        let RuleAction::Custom(spec) = &mut program.rules[0].action else { unreachable!() };
        spec.inputs.remove("previous_settled");
        assert_eq!(program.callback_baseline_end(), 0);
        program.rules.remove(0);
        assert_eq!(program.callback_baseline_end(), 0);
    }
}

#[test]
fn paper_profile_is_opt_in_and_part_of_the_program_identity() {
    let wire = r#"{"kind":"CUSTOM_STRATEGY","language":"RUST_PROCESS","version":7,
        "name":"independent","events":true,"inputs":{},"outputs":["edge"],"source_sha256":"PIN",
        "paper_replay":{"schema":"myrmeon-paper-reducer/1","protocol":"myrmeon-strategy-step/2",
        "source_sha256":"PIN","runtime":{"executable":"PIN"},
        "registers":[{"FILL_APPLIED":{"op":"sum","value":"qty"}}]}}"#
        .replace("PIN", &Digest::of(b"external").hex());
    let parse = |s: &str| Spec::parse(&Json::parse(s).unwrap());
    let original = parse(&wire).unwrap();
    assert_eq!(original.json(), Json::parse(&wire).unwrap());
    assert_ne!(original.json(), parse(&wire.replace("qty", "price")).unwrap().json());
    for invalid in [
        wire.replace("true", "false"),
        wire.replace("qty", "funds"),
        wire.replace("sum", "outside"),
        wire.replace("FILL_APPLIED", "ORDER_SENT"),
        wire.replace("RUST_PROCESS", "PYTHON"),
        wire.replacen(&original.digest.hex(), &Digest::of(b"other").hex(), 1),
    ] {
        assert!(parse(&invalid).is_err());
    }
}
