//! Bounded Journal cut for an observer already attached at a verified pause.
//! The economic owner continues to deliver the entire domain stream during
//! the read. Filter by contract only after comparing the two sources.
//! This type cannot post a trade, advance a Worker or release a lease.
use super::{RecoveryAnchor, RecoveryConfig};
use myrmeon_core::{
    error::{EconError, Result},
    event::DomainEvent,
    ids::{Digest, LogicalRunId, RiskDomainId},
};

const ROWS: usize = 512;
const BYTES: usize = 2 << 20;

fn conflict() -> EconError {
    EconError::Conflict {
        what: "PAUSED_JOURNAL_OVERLAP_UNVERIFIED",
    }
}

fn position(row: &DomainEvent) -> RecoveryAnchor {
    RecoveryAnchor {
        epoch: row.stream_epoch,
        sequence: row.sequence,
        event_id: row.event_id,
    }
}

/// The caller must establish the starting checkpoint and obtain both heads
/// from the same Journal owner. Repeating a position requires full equality,
/// including fields such as provenance not covered by the legacy event ID.
pub struct Window {
    domain: RiskDomainId,
    run: LogicalRunId,
    after: RecoveryAnchor,
    selected: Option<RecoveryAnchor>,
    live: Vec<DomainEvent>,
    bytes: usize,
    failed: bool,
}

#[derive(Debug)]
pub struct Closed {
    pub after: RecoveryAnchor,
    pub selected: RecoveryAnchor,
    pub through: RecoveryAnchor,
    pub events: Vec<DomainEvent>,
    pub overlap: usize,
}

impl Window {
    pub fn new(
        stream: &str,
        domain: RiskDomainId,
        run: LogicalRunId,
        after: RecoveryAnchor,
    ) -> Result<Self> {
        if stream != RecoveryConfig::stream_id_for_risk_domain(domain.as_str())
            || after.epoch == 0
            || after.sequence == 0
            || after.event_id == Digest::ZERO
        {
            return Err(conflict());
        }
        Ok(Self {
            domain,
            run,
            after,
            selected: None,
            live: Vec::new(),
            bytes: 0,
            failed: false,
        })
    }

    /// A bad row poisons this observation. The economic owner remains free
    /// to continue and a later reader must start from a verified boundary.
    pub fn observe(&mut self, row: &DomainEvent) -> Result<()> {
        if self.failed {
            return Err(conflict());
        }
        self.failed = true;
        let index = row
            .sequence
            .checked_sub(self.after.sequence)
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(conflict)?;
        if let Some(old) = self.live.get(index) {
            if old != row {
                return Err(conflict());
            }
        } else {
            let last = self.live.last().map(position).unwrap_or(self.after);
            if index != self.live.len()
                || index >= ROWS
                || row.domain_id != self.domain
                || row.logical_run != self.run
                || row.stream_epoch < last.epoch
                || row.event_id == Digest::ZERO
                || row.payload_digest != Digest::of_json(&row.payload)
                || row.event_id != row.compute_event_id()
            {
                return Err(conflict());
            }
            let encoded = row.to_json();
            let bytes = self
                .bytes
                .checked_add(encoded.canonical_bytes().len())
                .ok_or_else(conflict)?;
            if bytes > BYTES || DomainEvent::from_json(&encoded)? != *row {
                return Err(conflict());
            }
            self.bytes = bytes;
            self.live.push(row.clone());
        }
        self.failed = false;
        Ok(())
    }

    fn boundary(&self, head: RecoveryAnchor) -> Result<usize> {
        let count = head
            .sequence
            .checked_sub(self.after.sequence)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(conflict)?;
        let end = self
            .live
            .get(..count)
            .ok_or_else(conflict)?
            .last()
            .map(position)
            .unwrap_or(self.after);
        if self.failed || end != head {
            return Err(conflict());
        }
        Ok(count)
    }

    /// Freeze D before starting the read, even if the in-memory owner is
    /// already ahead. Establishing a different D needs a new window.
    pub fn select(&mut self, head: RecoveryAnchor) -> Result<()> {
        if self.selected.is_some() || self.boundary(head).is_err() {
            self.failed = true;
            return Err(conflict());
        }
        self.selected = Some(head);
        Ok(())
    }

    pub(crate) fn released_slice(&self, start: usize, events: &[DomainEvent]) -> Result<()> {
        let end = start.checked_add(events.len()).ok_or_else(conflict)?;
        if self.failed || self.live.get(start..end) != Some(events) { return Err(conflict()); }
        Ok(())
    }

    /// The Journal outbox returns each event once, only after a validated
    /// advancing ACK. Check both the original cut and all subsequent rows.
    pub(crate) fn close_released(self, released: &[DomainEvent]) -> Result<Closed> {
        if self.live != released { return Err(conflict()); }
        let selected = self.boundary(self.selected.ok_or_else(conflict)?)?;
        let through = position(released.last().ok_or_else(conflict)?);
        self.close(&released[..selected], through)
    }

    /// Consume the window in the owner's event loop. No uncommitted tail,
    /// truncated read or damage to an unrelated record may be hidden.
    pub fn close(self, history: &[DomainEvent], through: RecoveryAnchor) -> Result<Closed> {
        let selected = self.selected.ok_or_else(conflict)?;
        let overlap = self.boundary(selected)?;
        if self.boundary(through)? != self.live.len() || history != &self.live[..overlap] {
            return Err(conflict());
        }
        Ok(Closed {
            after: self.after,
            selected,
            through,
            events: self.live,
            overlap,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::{
        event::DomainEventType,
        ids::StrategyId,
        time::{LogicalTime, MonoTime, TimelineId},
        Json,
    };

    fn row(n: u64, epoch: u64, id: &str) -> DomainEvent {
        DomainEvent::issue(
            RiskDomainId::new("books").unwrap(),
            epoch,
            n,
            DomainEventType::RecoveryObserved,
            Json::object().set("n", Json::int(n as i64)),
            None,
            None,
            None,
            Some(StrategyId::new(id).unwrap()),
            LogicalRunId::new("recorded").unwrap(),
            1,
            n,
            Vec::new(),
            LogicalTime::new(TimelineId::new("t").unwrap(), n as i64),
            MonoTime::new("boot", n as i64),
            "observed",
        )
    }
    fn start() -> Window {
        let old = row(8, 1, "a");
        Window::new(
            "domain:books",
            old.domain_id.clone(),
            old.logical_run.clone(),
            position(&old),
        )
        .unwrap()
    }
    #[test]
    fn shared_paper_overlap_closes_in_domain_order_including_sibling_and_duplicate() {
        let rows = [row(9, 1, "a"), row(10, 1, "b"), row(11, 2, "a")];
        for n in 0..=rows.len() {
            let mut w = start();
            for r in &rows[..n] {
                w.observe(r).unwrap()
            }
            let end = rows[..n].last().map(position).unwrap_or(w.after);
            w.select(end).unwrap();
            for r in &rows {
                w.observe(r).unwrap()
            }
            let closed = w.close(&rows[..n], position(&rows[2])).unwrap();
            assert_eq!(closed.overlap, n);
            assert_eq!(closed.events, rows);
        }
    }
    #[test]
    fn shared_paper_overlap_checks_complete_row_not_only_legacy_id() {
        let event = row(9, 1, "b");
        let mut other = event.clone();
        other.provenance = "changed".into();
        assert_eq!(event.event_id, other.compute_event_id());
        for dup in [true, false] {
            let mut w = start();
            w.observe(&event).unwrap();
            w.select(position(&event)).unwrap();
            if dup {
                assert!(w.observe(&other).is_err())
            }
            let from_disk = if dup { &event } else { &other };
            assert!(w
                .close(std::slice::from_ref(from_disk), position(&event))
                .is_err());
        }
    }
    #[test]
    fn shared_paper_overlap_refuses_corrupt_foreign_and_noncontiguous_rows() {
        let a = row(9, 2, "a");
        let mut payload = row(10, 2, "a");
        payload.payload = Json::Null;
        let mut domain = row(10, 2, "a");
        domain.domain_id = RiskDomainId::new("foreign").unwrap();
        domain.event_id = domain.compute_event_id();
        let mut run = row(10, 2, "a");
        run.logical_run = LogicalRunId::new("replaced").unwrap();
        let mut id = row(10, 2, "a");
        id.event_id = Digest::of(b"wrong");
        for bad in [
            payload,
            domain,
            run,
            id,
            row(11, 2, "a"),
            row(10, 1, "a"),
            row(8, 1, "a"),
        ] {
            let mut w = start();
            w.observe(&a).unwrap();
            w.select(position(&a)).unwrap();
            assert!(w.observe(&bad).is_err());
            assert!(w.observe(&a).is_err());
            assert!(w.close(std::slice::from_ref(&a), position(&a)).is_err());
        }
    }
    #[test]
    fn shared_paper_overlap_requires_both_heads_and_complete_frozen_read() {
        let rows = [row(9, 1, "a"), row(10, 2, "b"), row(11, 2, "a")];
        let selected = position(&rows[1]);
        let through = position(&rows[2]);
        let open = || {
            let mut w = start();
            for r in &rows {
                w.observe(r).unwrap()
            }
            w
        };
        let frozen = || {
            let mut w = open();
            w.select(selected).unwrap();
            w
        };
        for bad in [&rows[..1], &rows[..], &rows[1..]] {
            assert!(frozen().close(bad, through).is_err())
        }
        assert!(open().close(&rows[..2], through).is_err());
        assert!(frozen().close(&rows[..2], selected).is_err());
        assert!(open()
            .select(RecoveryAnchor {
                epoch: 1,
                ..selected
            })
            .is_err());
        let mut w = frozen();
        assert!(w.select(through).is_err());
        assert!(w.close(&rows[..2], through).is_err());
    }
    #[test]
    fn shared_paper_overlap_capacity_refuses_truncation() {
        let mut w = start();
        for n in 0..ROWS {
            w.observe(&row(n as u64 + 9, 1, "a")).unwrap()
        }
        assert!(w.observe(&row(ROWS as u64 + 9, 1, "a")).is_err());
        let mut large = row(9, 1, "a");
        large.payload = Json::str("x".repeat(BYTES));
        large.payload_digest = Digest::of_json(&large.payload);
        large.event_id = large.compute_event_id();
        assert!(start().observe(&large).is_err());
    }
}
