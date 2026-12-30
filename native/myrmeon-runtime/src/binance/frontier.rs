//! The account's range marker outlives replacement of both the Journal
//! and the Service epoch file. It stores no order or authorization data.
use super::*;
use myrmeon_core::core::EconomicCore;
use myrmeon_core::event::DomainEvent;
use myrmeon_core::ids::Digest;

fn reject() -> EconError {
    conflict("NATIVE_CLIENT_FRONTIER_UNVERIFIED")
}

fn marker(c: &ServiceConfig, event: &DomainEvent) -> Result<Json> {
    let row = &event.payload;
    let end = row.int_field("end_exclusive")?;
    if row.str_field("opening_digest")? != c.account_origin.hex()
        || row.str_field("namespace")? != c.client_namespace
        || row.int_field("start")? <= 0 || end <= row.int_field("start")?
        || event.event_id == Digest::ZERO
    {
        return Err(reject());
    }
    let seed = c.recovery.as_ref().and_then(|r| r.get("native_client_inventory_sha256"));
    Ok(Json::object()
        .set("schema", Json::str("myrmeon-native-client-frontier/1"))
        .set("opening", Json::str(c.account_origin.hex()))
        .set("seed", seed.cloned().unwrap_or(Json::Null))
        .set("epoch", Json::int(i64::try_from(event.stream_epoch).map_err(|_| reject())?))
        .set("sequence", Json::int(i64::try_from(event.sequence).map_err(|_| reject())?))
        .set("event_id", Json::str(event.event_id.hex()))
        .set("end_exclusive", Json::int(end)))
}

impl NativeConfig {
    /// When policy is removed, no older backup may revive an unreserved
    /// writer. The independent read-only recovery still runs before this.
    pub(super) fn check_legacy_writer(&self, c: &ServiceConfig, client: &Client) -> Result<()> {
        if c.recovery.as_ref().is_some_and(|r| r.bool_field("native_client_range") == Ok(true)) {
            return Ok(());
        }
        if let Some(lease) = client.credential.as_ref() {
            if lease.has_native_frontier { return Err(reject()); }
        } else if self.local_synthetic() && self.synthetic_path()?.try_exists().map_err(|_| reject())? {
            return Err(reject());
        }
        Ok(())
    }

    /// On adoption, read the exact previous event. On a durable ACK or a
    /// verified one-step readback, advance from that precise predecessor.
    pub(crate) fn client_frontier(
        &self, c: &ServiceConfig, core: &EconomicCore, advance: bool,
    ) -> Result<()> {
        let head = core.client_range_head().map(|e| marker(c, e)).transpose()?;
        let prior = if advance {
            let current = core.client_range_head().ok_or_else(reject)?;
            let previous = core.client_range_predecessor();
            if let Some(p) = previous {
                if current.payload.str_field("predecessor")? != p.event_id.hex()
                    || p.payload.int_field("end_exclusive")? > current.payload.int_field("start")?
                { return Err(reject()); }
            }
            previous.map(|e| marker(c, e)).transpose()?
        } else {
            head.clone()
        };
        if self.local_synthetic() {
            return self.synthetic_frontier(prior.as_ref(), head.as_ref());
        }
        let (weak, opening) = self.history_origin.lock().map_err(|_| reject())?
            .clone().ok_or_else(reject)?;
        let client = weak.upgrade().ok_or_else(reject)?;
        if client.stopping.load(Ordering::Acquire) || c.account_origin != opening.opening
            || c.recovery.as_ref().ok_or_else(reject)?.str_field("native_client_inventory_sha256")? != opening.pin.hex()
        { return Err(reject()); }
        let lease = client.credential.as_ref().filter(|l| l.can_write).ok_or_else(reject)?;
        lease.require_scope(&opening.uid)?;
        lease.check_client_frontier(prior.as_ref(), head.as_ref())
    }

    fn synthetic_path(&self) -> Result<PathBuf> {
        if !self.local_synthetic() { return Err(reject()); }
        Ok(self.fixture_credentials.as_ref().ok_or_else(reject)?.with_extension("native-range.json"))
    }

    // The legacy synthetic peer has no managed account catalogue. Keep its
    // test marker with the isolated synthetic identity, never in production.
    fn synthetic_frontier(&self, expected: Option<&Json>, next: Option<&Json>) -> Result<()> {
        let path = self.synthetic_path()?;
        let guard = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false)
            .open(path.with_extension("lock")).map_err(|_| reject())?;
        guard.try_lock().map_err(|_| reject())?;
        let old = if path.try_exists().map_err(|_| reject())? { Some(jsonutil::load(&path)?) } else { None };
        if old.as_ref() == next { return Ok(()); }
        if old.as_ref() != expected { return Err(reject()); }
        jsonutil::save_durable(&path, next.ok_or_else(reject)?)
    }
}
