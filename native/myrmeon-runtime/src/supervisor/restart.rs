//! Opt-in process recovery. Sending authority stays entirely with Service.
use super::*;
use myrmeon_core::ids::Digest;

#[derive(Default)]
pub(super) struct Policy {
    slots: BTreeMap<String, Slot>,
    limit: u32,
    base_ms: u64,
}
struct Slot {
    digest: Digest,
    ready: PathBuf,
    attempts: u32,
    due: Option<Instant>,
    starting: Option<Instant>,
}
fn put(rows: &mut Json, name: &str, v: Json) {
    if let Json::Object(map) = rows {
        map.insert(name.into(), v);
    }
}
fn mark(rows: &mut Json, name: &str, state: &str, count: u32) {
    let row = rows.get(name).cloned().unwrap_or_else(Json::object);
    put(
        rows,
        name,
        row.set("restart_state", Json::str(state))
            .set("restart_attempts", Json::int(count as i64)),
    );
}
impl Policy {
    pub(super) fn load(c: &SupervisorConfig) -> Result<Self> {
        let mut p = Self::default();
        let Some(raw) = &c.restart else { return Ok(p) };
        if raw.as_object().is_none_or(|m| {
            m.keys()
                .any(|k| !matches!(k.as_str(), "components" | "max_restarts" | "backoff_ms"))
        }) {
            return Err(EconError::Unsupported("invalid auto_restart fields"));
        }
        p.limit = raw.config_integer_in("max_restarts", 1, 16)?.unwrap_or(3) as u32;
        p.base_ms = raw
            .config_integer_in("backoff_ms", 200, 60000)?
            .unwrap_or(1000) as u64;
        for item in jsonutil::array(raw, "components")? {
            let name = item
                .as_str()
                .ok_or(EconError::Unsupported("invalid restart component"))?;
            if !matches!(name, "service" | "reader" | "worker") || p.slots.contains_key(name) {
                return Err(EconError::Unsupported(
                    "unsupported or repeated restart component",
                ));
            }
            let spec = c
                .components
                .get(name)
                .ok_or(EconError::Unsupported("restart component missing"))?;
            let doc = jsonutil::load(&spec.config)?;
            if name == "service" && doc.str_field("mode")? != c.mode.as_str()
                || spec.interval && doc.str_field("mode")? != c.mode.as_str()
            {
                return Err(EconError::Unsupported("restart mode mismatch"));
            }
            let ready = PathBuf::from(doc.str_field("ready_file")?);
            p.slots.insert(
                name.into(),
                Slot {
                    digest: Digest::of_json(&doc),
                    ready,
                    attempts: 0,
                    due: None,
                    starting: None,
                },
            );
        }
        if p.slots.is_empty() {
            return Err(EconError::Unsupported("empty restart components"));
        }
        Ok(p)
    }
    pub(super) fn schedule(&mut self, name: &str, rows: &mut Json) {
        let Some(slot) = self.slots.get_mut(name) else {
            return;
        };
        slot.starting = None;
        if slot.attempts >= self.limit {
            slot.due = None;
            mark(rows, name, "EXHAUSTED", slot.attempts);
            return;
        }
        let ms = (self.base_ms << slot.attempts).min(60000);
        slot.due = Some(Instant::now() + Duration::from_millis(ms));
        mark(rows, name, "BACKOFF", slot.attempts);
        let row = rows
            .get(name)
            .unwrap()
            .clone()
            .set("retry_delay_ms", Json::int(ms as i64));
        put(rows, name, row);
    }
    pub(super) fn poll(
        &mut self,
        managed: &mut BTreeMap<String, Managed>,
        rows: &mut Json,
        placement: Option<&Json>,
        faults: &crate::faults::Context,
        stop: &Path,
        shutdown: bool,
        worker_allowed: impl Fn(&Json, &Json) -> Option<bool>,
    ) -> bool {
        let mut changed = false;
        for name in ["service", "reader", "worker"] {
            let Some(slot) = self.slots.get_mut(name) else {
                continue;
            };
            if slot.due.is_none() && slot.starting.is_none() {
                continue;
            }
            let Some(child) = managed.get_mut(name) else {
                continue;
            };
            let now = Instant::now();
            if let Some(deadline) = slot.starting {
                if let Ok(doc) = jsonutil::load(&slot.ready) {
                    if doc.int_field("pid") == Ok(i64::from(child.handle.pid))
                        && doc.str_field("status") == Ok("READY")
                        && !child.handle.confirm_exit()
                    {
                        put(rows, name, doc);
                        mark(rows, name, "PROCESS_READY", slot.attempts);
                        slot.starting = None;
                        changed = true;
                        continue;
                    }
                }
                if now >= deadline {
                    // Never spawn a duplicate or kill an unready economic owner.
                    mark(rows, name, "READINESS_TIMEOUT", slot.attempts);
                    slot.starting = None;
                    changed = true;
                }
                continue;
            }
            if shutdown || stop.try_exists().unwrap_or(true) {
                slot.due = None;
                mark(rows, name, "STOP_OR_SHUTDOWN", slot.attempts);
                changed = true;
                continue;
            }
            if slot.due.is_some_and(|t| now < t) {
                continue;
            }
            if ["journal", "venue", "service"].iter().any(|&dep| {
                dep != name
                    && managed.get(dep).is_some_and(|c| {
                        c.exit_observed
                            || rows.get(dep).and_then(|d| d.str_field("status").ok())
                                != Some("READY")
                    })
            }) {
                continue;
            }
            let child = managed.get_mut(name).unwrap();
            if !child.exit_observed || !child.handle.confirm_exit() {
                continue;
            }
            slot.due = None;
            changed = true;
            let current = jsonutil::load(&child.spec.config).ok();
            if current.as_ref().map(Digest::of_json) != Some(slot.digest) {
                mark(rows, name, "CONFIG_CHANGED", slot.attempts);
                continue;
            }
            if name == "worker" {
                match rows.get("service").and_then(|ready| worker_allowed(current.as_ref()?, ready)) {
                    Some(true) if !stop.try_exists().unwrap_or(true) => {}
                    Some(_) => {
                        mark(rows, name, "STOPPED_OR_TERMINAL", slot.attempts);
                        continue;
                    }
                    None => {
                        slot.due = Some(Instant::now() + Duration::from_secs(1));
                        mark(rows, name, "AWAITING_SERVICE_STATUS", slot.attempts);
                        continue;
                    }
                }
            }
            slot.attempts += 1;
            match launch_component(name, &child.spec, placement, slot.attempts) {
                Ok(handle) => {
                    let pid = i64::from(handle.pid);
                    child.handle = handle;
                    child.exit_observed = false;
                    slot.starting = Some(Instant::now() + Duration::from_secs(30));
                    let row = Json::object()
                        .set("status", Json::str("STARTING"))
                        .set("pid", Json::int(pid));
                    put(rows, name, row);
                    mark(rows, name, "AWAITING_READY", slot.attempts);
                    faults.persist(
                        &faults
                            .observe(
                                "SUPERVISOR",
                                "COMPONENT_PROCESS",
                                "RESTARTED",
                                "PROCESS_SPAWNED_PROGRESS_UNKNOWN",
                            )
                            .set(
                                "evidence",
                                Json::object()
                                    .set("component", Json::str(name))
                                    .set("component_pid", Json::int(pid)),
                            ),
                    );
                }
                Err(err) => {
                    let row = Json::object()
                        .set("status", Json::str("FAILED"))
                        .set("detail", Json::str(err.to_string()));
                    put(rows, name, row);
                    self.schedule(name, rows);
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn policy() -> Policy {
        Policy {
            slots: BTreeMap::from([(
                "worker".into(),
                Slot {
                    digest: Digest::ZERO,
                    ready: "unused".into(),
                    attempts: 0,
                    due: None,
                    starting: None,
                },
            )]),
            limit: 3,
            base_ms: 1000,
        }
    }
    #[test]
    fn bounded_backoff_and_disabled_default() {
        let mut rows = Json::object();
        Policy::default().schedule("worker", &mut rows);
        assert!(rows.get("worker").is_none());
        let mut p = policy();
        for (attempt, ms) in [1000, 2000, 4000].into_iter().enumerate() {
            p.slots.get_mut("worker").unwrap().attempts = attempt as u32;
            p.schedule("worker", &mut rows);
            assert_eq!(
                rows.get("worker").unwrap().int_field("retry_delay_ms"),
                Ok(ms)
            );
        }
        p.slots.get_mut("worker").unwrap().attempts = 3;
        p.schedule("worker", &mut rows);
        assert!(p.slots["worker"].due.is_none());
        assert_eq!(
            rows.get("worker").unwrap().str_field("restart_state"),
            Ok("EXHAUSTED")
        );
    }
    #[test]
    fn stop_shutdown_and_changed_config_cancel_pending_spawn() {
        let folder = std::env::temp_dir().join(myrmeon_platform::ipc::new_session_token());
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("worker.json");
        std::fs::write(&path, "{}").unwrap();
        let faults = crate::faults::Context::beside(&path, None, None, None);
        let mut handle = ChildHandle::spawn(
            "worker",
            &std::env::current_exe().unwrap(),
            &["--list".into()],
            &[],
            None,
            None,
        )
        .unwrap();
        assert!(handle.wait_timeout(Duration::from_secs(10)).is_some());
        let spec = ComponentSpec {
            program: folder.join("absent"),
            config: path.clone(),
            log: folder.join("child.log"),
            autostart: true,
            interval: false,
        };
        let mut managed = BTreeMap::from([(
            "worker".into(),
            Managed {
                handle,
                spec,
                exit_observed: true,
            },
        )]);
        let missing = folder.join("absent");
        for (stop, shutdown, expected) in [
            (&path, false, "STOP_OR_SHUTDOWN"),
            (&missing, true, "STOP_OR_SHUTDOWN"),
            (&missing, false, "CONFIG_CHANGED"),
        ] {
            let mut p = policy();
            let mut rows = Json::object();
            p.slots.get_mut("worker").unwrap().due = Some(Instant::now());
            assert!(p.poll(&mut managed, &mut rows, None, &faults, stop, shutdown, |_, _| Some(true)));
            assert_eq!(
                rows.get("worker").unwrap().str_field("restart_state"),
                Ok(expected)
            );
            assert_eq!(p.slots["worker"].attempts, 0);
            assert!(!p.poll(&mut managed, &mut rows, None, &faults, &missing, false, |_, _| Some(true)));
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
