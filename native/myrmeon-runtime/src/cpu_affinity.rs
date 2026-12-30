//! Optional topology-aware placement at native process startup.
use crate::jsonutil;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::ids::Digest;
use myrmeon_core::json::Json;
use myrmeon_platform::cpu::{self, Core, Cpu, CpuSet, Topology};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub(crate) const PLAN_ENV: &str = "MYRMEON_CPU_AFFINITY_PLAN";
const PLAN_SCHEMA: &str = "myrmeon-cpu-affinity-plan/1";
const RECEIPT_SCHEMA: &str = "myrmeon-cpu-affinity-readback/1";

fn invalid(code: impl Into<String>) -> EconError {
    EconError::InvalidInput(code.into())
}

fn from_io(error: std::io::Error) -> EconError {
    invalid(format!("CPU_AFFINITY_OS_ERROR: {error}"))
}

#[derive(Clone, Copy)]
pub enum Role {
    Backend,
    Ui,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::Backend => "backend",
            Self::Ui => "ui",
        }
    }

    pub(crate) fn executable(program: &Path) -> Option<Self> {
        let name = program.file_stem()?.to_str()?;
        Some(match name {
            "myrmeon-trading-service"
            | "myrmeon-trading-service"
            | "myrmeon-strategy-worker"
            | "myrmeon-strategy-worker"
            | "myrmeon-journal"
            | "myrmeon-reader"
            | "myrmeon-sim-venue"
            | "myrmeon-journal"
            | "myrmeon-reader"
            | "myrmeon-sim-venue" => Self::Backend,
            _ => return None,
        })
    }
}

fn encode_set(values: &CpuSet) -> Json {
    Json::array(values.iter().map(|id| Json::str(id.id())).collect())
}

fn decode_set(value: &Json) -> Result<CpuSet> {
    let rows = value
        .as_array()
        .ok_or_else(|| invalid("CPU_AFFINITY_INVALID_PROCESSOR_SET"))?;
    let ids = rows
        .iter()
        .map(|value| {
            value
                .as_str()
                .and_then(Cpu::parse)
                .ok_or_else(|| invalid("CPU_AFFINITY_INVALID_PROCESSOR_ID"))
        })
        .collect::<Result<CpuSet>>()?;
    if ids.is_empty() || ids.len() != rows.len() {
        return Err(invalid("CPU_AFFINITY_EMPTY_OR_DUPLICATE_PROCESSOR_SET"));
    }
    Ok(ids)
}

fn topology_json(topology: &Topology) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-cpu-topology/1"))
        .set("platform", Json::str(topology.platform))
        .set("locality", Json::str(topology.locality))
        .set("allowed_processors", encode_set(&topology.allowed))
        .set(
            "constraint",
            topology.constraint.map(Json::str).unwrap_or(Json::Null),
        )
        .set(
            "cpuset_effective",
            topology
                .cpuset
                .as_ref()
                .map(encode_set)
                .unwrap_or(Json::Null),
        )
        .set(
            "cpuset_partition",
            topology
                .cpuset_partition
                .as_ref()
                .map(Json::str)
                .unwrap_or(Json::Null),
        )
        .set(
            "cores",
            Json::array(
                topology
                    .cores
                    .iter()
                    .map(|core| {
                        Json::object()
                            .set("core_id", Json::str(core.id()))
                            .set("kind", Json::str(core.kind))
                            .set(
                                "efficiency_class",
                                core.efficiency_class
                                    .map(|c| Json::int(i64::from(c)))
                                    .unwrap_or(Json::Null),
                            )
                            .set("logical_siblings", encode_set(&core.siblings))
                            .set(
                                "complete_in_allowed_set",
                                Json::Bool(core.siblings.is_subset(&topology.allowed)),
                            )
                    })
                    .collect(),
            ),
        )
}

pub fn topology() -> Result<Json> {
    Ok(topology_json(&cpu::inspect().map_err(from_io)?))
}

enum Selection<'a> {
    Explicit(BTreeSet<&'a str>),
    Count(usize, Option<&'a str>),
}

impl<'a> Selection<'a> {
    fn parse(value: &'a Json) -> Result<Self> {
        let object = value
            .as_object()
            .ok_or_else(|| invalid("CPU_AFFINITY_INVALID_SELECTION"))?;
        if let Some(cores) = object.get("cores") {
            if object.len() != 1 {
                return Err(invalid("CPU_AFFINITY_CHOOSE_COUNT_OR_CORE_IDS"));
            }
            let rows = cores
                .as_array()
                .ok_or_else(|| invalid("CPU_AFFINITY_INVALID_CORE_IDS"))?;
            let ids = rows
                .iter()
                .map(|row| {
                    row.as_str()
                        .filter(|id| Cpu::parse(id).is_some())
                        .ok_or_else(|| invalid("CPU_AFFINITY_INVALID_CORE_ID"))
                })
                .collect::<Result<BTreeSet<_>>>()?;
            if ids.is_empty() || ids.len() != rows.len() {
                return Err(invalid("CPU_AFFINITY_EMPTY_OR_DUPLICATE_CORE_IDS"));
            }
            return Ok(Self::Explicit(ids));
        }
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "count" | "kind"))
        {
            return Err(invalid("CPU_AFFINITY_UNKNOWN_SELECTION_FIELD"));
        }
        let count = usize::try_from(value.int_field("count")?)
            .ok()
            .filter(|count| (1..=65_536).contains(count))
            .ok_or_else(|| invalid("CPU_AFFINITY_INVALID_COUNT"))?;
        let kind = object
            .get("kind")
            .map(|kind| {
                kind.as_str()
                    .filter(|kind| matches!(*kind, "performance" | "efficiency"))
                    .ok_or_else(|| invalid("CPU_AFFINITY_UNKNOWN_CORE_KIND"))
            })
            .transpose()?;
        Ok(Self::Count(count, kind))
    }

    fn select<'b>(&self, free: &[&'b Core]) -> Result<Vec<&'b Core>> {
        match self {
            Self::Explicit(ids) => ids
                .iter()
                .map(|id| {
                    free.iter()
                        .find(|core| core.id() == *id)
                        .copied()
                        .ok_or_else(|| {
                            invalid(format!("CPU_AFFINITY_COMPLETE_CORE_UNAVAILABLE: {id}"))
                        })
                })
                .collect(),
            Self::Count(count, kind) => {
                let rows: Vec<_> = free
                    .iter()
                    .copied()
                    .filter(|core| kind.is_none_or(|kind| core.kind == kind))
                    .take(*count)
                    .collect();
                if rows.len() != *count {
                    return Err(invalid("CPU_AFFINITY_INSUFFICIENT_COMPLETE_CORES"));
                }
                Ok(rows)
            }
        }
    }
}

fn part(cpus: &CpuSet, cores: &[&Core]) -> Json {
    Json::object().set("processors", encode_set(cpus)).set(
        "core_ids",
        Json::array(cores.iter().map(|core| Json::str(core.id())).collect()),
    )
}

pub fn preview(config_path: &Path) -> Result<Json> {
    let doc = jsonutil::load(config_path)?;
    match doc.get("cpu_affinity") {
        Some(spec) => make_plan(spec, &cpu::inspect().map_err(from_io)?),
        None => Ok(Json::object()
            .set("schema", Json::str(PLAN_SCHEMA))
            .set("policy", Json::str("OS_DEFAULT"))),
    }
}

pub(crate) fn plan(config: Option<&Json>) -> Result<Option<Json>> {
    config
        .map(|spec| make_plan(spec, &cpu::inspect().map_err(from_io)?))
        .transpose()
}

fn make_plan(spec: &Json, topology: &Topology) -> Result<Json> {
    if let Some(reason) = topology.constraint {
        return Err(invalid(reason));
    }
    let eligible: Vec<_> = topology
        .cores
        .iter()
        .filter(|core| core.siblings.is_subset(&topology.allowed))
        .collect();
    let chosen = Selection::parse(spec)?.select(&eligible)?;
    let backend = chosen
        .iter()
        .flat_map(|core| core.siblings.iter().copied())
        .collect();
    let ui: CpuSet = topology.allowed.difference(&backend).copied().collect();
    if ui.is_empty() {
        return Err(invalid("CPU_AFFINITY_REQUIRES_UI_PROCESSORS"));
    }
    let ui_cores = eligible
        .into_iter()
        .filter(|core| core.siblings.is_subset(&ui))
        .collect::<Vec<_>>();
    let placements = BTreeMap::from([
        (Role::Backend.name().into(), part(&backend, &chosen)),
        (Role::Ui.name().into(), part(&ui, &ui_cores)),
    ]);
    Ok(Json::object()
        .set("schema", Json::str(PLAN_SCHEMA))
        .set("policy", Json::str("AFFINITY"))
        .set("platform", Json::str(topology.platform))
        .set("locality", Json::str(topology.locality))
        .set(
            "configuration_sha256",
            Json::str(Digest::of_json(spec).hex()),
        )
        .set("initial_allowed_processors", encode_set(&topology.allowed))
        .set(
            "cpuset_effective",
            topology
                .cpuset
                .as_ref()
                .map(encode_set)
                .unwrap_or(Json::Null),
        )
        .set(
            "cpuset_partition",
            topology
                .cpuset_partition
                .as_ref()
                .map(Json::str)
                .unwrap_or(Json::Null),
        )
        .set("placements", Json::Object(placements)))
}

fn target(plan: &Json, role: Role) -> Result<CpuSet> {
    if plan.str_field("schema") != Ok(PLAN_SCHEMA)
        || plan.str_field("platform") != Ok(std::env::consts::OS)
    {
        return Err(invalid("CPU_AFFINITY_WRONG_PLAN_PLATFORM_OR_SCHEMA"));
    }
    let initial = decode_set(
        plan.get("initial_allowed_processors")
            .ok_or_else(|| invalid("CPU_AFFINITY_MISSING_INITIAL_ALLOWED_SET"))?,
    )?;
    let rows = plan
        .get("placements")
        .and_then(Json::as_object)
        .filter(|value| value.len() == 2)
        .ok_or_else(|| invalid("CPU_AFFINITY_MISSING_ROLE_POSITIONS"))?;
    let mut union = CpuSet::new();
    let mut target = CpuSet::new();
    for entry in [Role::Backend, Role::Ui] {
        let selected = decode_set(
            rows.get(entry.name())
                .and_then(|row| row.get("processors"))
                .ok_or_else(|| invalid("CPU_AFFINITY_MISSING_ROLE_PROCESSORS"))?,
        )?;
        if !union.is_disjoint(&selected) {
            return Err(invalid("CPU_AFFINITY_OVERLAPPING_ROLE_PROCESSORS"));
        }
        union.extend(&selected);
        if entry.name() == role.name() {
            target = selected;
        }
    }
    if union != initial {
        return Err(invalid("CPU_AFFINITY_PLAN_OUTSIDE_ORIGINAL_ALLOWED_SET"));
    }
    Ok(target)
}

pub(crate) fn receipt_path(config: &Path) -> PathBuf {
    config.with_extension("cpu-affinity.json")
}

pub(crate) fn plan_path(config: &Path) -> PathBuf {
    config.with_extension("cpu-affinity-plan.json")
}

/// Applies the backend plan before this component creates runtime threads.
pub fn child_startup(role: Role, config: &Path) -> Result<()> {
    match std::env::var(PLAN_ENV) {
        Ok(value) if !value.is_empty() => {
            let plan = Json::parse(&value)?;
            bind(&plan, role, config).map(|_| ())
        }
        Ok(_) | Err(std::env::VarError::NotPresent) => Ok(()),
        Err(_) => Err(invalid("CPU_AFFINITY_INVALID_ENVIRONMENT")),
    }
}

pub(crate) fn bind(plan: &Json, role: Role, config: &Path) -> Result<CpuSet> {
    let before = cpu::current().map_err(from_io)?;
    let selected = target(plan, role)?;
    let topology = cpu::inspect().map_err(from_io)?;
    if let Some(reason) = topology.constraint {
        return Err(invalid(reason));
    }
    if topology
        .cpuset
        .as_ref()
        .is_some_and(|allowed| !selected.is_subset(allowed))
    {
        return Err(invalid("CPU_AFFINITY_ROLE_OUTSIDE_EFFECTIVE_CPUSET"));
    }
    let backend = target(plan, Role::Backend)?;
    let complete: CpuSet = topology
        .cores
        .iter()
        .filter(|core| core.siblings.is_subset(&backend))
        .flat_map(|core| core.siblings.iter().copied())
        .collect();
    if complete != backend {
        return Err(invalid("CPU_AFFINITY_PARTIAL_OR_UNAVAILABLE_PHYSICAL_CORE"));
    }
    if let Err(error) = cpu::apply_to_current(&selected) {
        cpu::apply_to_current(&before).map_err(from_io)?;
        return Err(from_io(error));
    }
    let receipt = readback(plan, role, std::process::id(), &before, &selected);
    if let Err(error) = jsonutil::save_durable(&receipt_path(config), &receipt) {
        cpu::apply_to_current(&before).map_err(from_io)?;
        return Err(error);
    }
    Ok(before)
}

fn readback(plan: &Json, role: Role, pid: u32, before: &CpuSet, selected: &CpuSet) -> Json {
    Json::object()
        .set("schema", Json::str(RECEIPT_SCHEMA))
        .set("status", Json::str("AFFINITY_VERIFIED"))
        .set("role", Json::str(role.name()))
        .set("pid", Json::int(i64::from(pid)))
        .set("observed_at_ns", Json::int(jsonutil::now_ns()))
        .set(
            "deployment_id",
            plan.get("deployment_id").cloned().unwrap_or(Json::Null),
        )
        .set("plan_sha256", Json::str(Digest::of_json(plan).hex()))
        .set("inherited_processors", encode_set(before))
        .set("effective_processors", encode_set(selected))
}

/// Start the private desktop bridge on the UI side of the deployed CPU plan.
/// Inherited stdio carries the same ready/hello exchange as the window host.
pub fn launch_bridge(config: &Path, python: &Path, bridge: &Path) -> Result<()> {
    let doc = jsonutil::load(config)?;
    let spec = doc
        .get("cpu_affinity")
        .ok_or_else(|| invalid("CPU_AFFINITY_NOT_CONFIGURED"))?;
    let plan = jsonutil::load(&plan_path(config))?;
    if plan.str_field("configuration_sha256") != Ok(Digest::of_json(spec).hex().as_str()) {
        return Err(invalid("CPU_AFFINITY_PLAN_STALE_START_SUPERVISOR"));
    }
    let selected = target(&plan, Role::Ui)?;
    let before = cpu::current().map_err(from_io)?;
    if !selected.is_subset(&before) {
        return Err(invalid("CPU_AFFINITY_UI_MASK_OUTSIDE_LAUNCHER_ALLOWED_SET"));
    }
    if !bridge.is_file() || bridge.file_name() != Some("workbench_bridge.py".as_ref()) {
        return Err(invalid("CPU_AFFINITY_INVALID_BRIDGE"));
    }
    let bridge = std::path::absolute(bridge).map_err(from_io)?;
    let anchor = config.with_extension("ui.json");
    if let Err(error) = cpu::apply_to_current(&selected) {
        cpu::apply_to_current(&before).map_err(from_io)?;
        return Err(from_io(error));
    }

    let spawned = (|| {
        let mut child = std::process::Command::new(python)
            .args(["-I", "-B", "-u"])
            .arg(&bridge)
            .current_dir(
                bridge
                    .parent()
                    .ok_or_else(|| invalid("CPU_AFFINITY_INVALID_BRIDGE"))?,
            )
            .env_remove(PLAN_ENV)
            .spawn()
            .map_err(from_io)?;
        let verified = (|| {
            let observed = cpu::child_affinity(&child).map_err(from_io)?;
            if observed != selected {
                return Err(invalid("CPU_AFFINITY_UI_CHILD_READBACK_MISMATCH"));
            }
            let receipt = readback(&plan, Role::Ui, child.id(), &before, &observed);
            jsonutil::save_durable(&receipt_path(&anchor), &receipt)
        })();
        if let Err(error) = verified {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(child)
    })();
    let restored = cpu::apply_to_current(&before).map_err(from_io);
    let mut child = spawned?;
    if let Err(error) = restored {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    if !child.wait().map_err(from_io)?.success() {
        return Err(invalid("CPU_AFFINITY_UI_PROCESS_FAILED"));
    }
    Ok(())
}

pub(crate) fn has_receipt(path: &Path, role: Role, pid: u32, plan: &Json) -> bool {
    let Ok(expected) = target(plan, role) else {
        return false;
    };
    jsonutil::load(&receipt_path(path)).is_ok_and(|row| {
        row.str_field("schema") == Ok(RECEIPT_SCHEMA)
            && row.str_field("status") == Ok("AFFINITY_VERIFIED")
            && row.str_field("role") == Ok(role.name())
            && row.int_field("pid") == Ok(i64::from(pid))
            && row.str_field("plan_sha256") == Ok(Digest::of_json(plan).hex().as_str())
            && row.get("effective_processors") == Some(&encode_set(&expected))
    })
}
