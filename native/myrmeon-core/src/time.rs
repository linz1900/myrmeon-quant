//! Two clocks with separate authority (UNIFIED-REPLAY 搂2):
//! `LogicalClock` drives strategy/simulation time; `AuthorityClock` drives real
//! permissions, deadlines and IPC. A virtual clock can never extend real authority.

use crate::error::{EconError, Result};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimelineId(String);

impl TimelineId {
    pub fn new(value: impl Into<String>) -> Result<TimelineId> {
        let value = value.into();
        if value.is_empty() || value.len() > 128 {
            return Err(EconError::InvalidInput("invalid timeline id".into()));
        }
        Ok(TimelineId(value))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TimelineId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalTime {
    pub timeline_id: TimelineId,
    pub ticks_ns: i64,
}

impl LogicalTime {
    pub fn new(timeline_id: TimelineId, ticks_ns: i64) -> LogicalTime {
        LogicalTime {
            timeline_id,
            ticks_ns,
        }
    }

    pub fn checked_diff(&self, earlier: &LogicalTime) -> Result<i64> {
        if self.timeline_id != earlier.timeline_id {
            return Err(EconError::ClockNamespace {
                expected: earlier.timeline_id.as_str().to_string(),
                observed: self.timeline_id.as_str().to_string(),
            });
        }
        self.ticks_ns
            .checked_sub(earlier.ticks_ns)
            .ok_or(EconError::Overflow("logical time difference"))
    }

    pub fn checked_add_ns(&self, delta_ns: i64) -> Result<LogicalTime> {
        Ok(LogicalTime {
            timeline_id: self.timeline_id.clone(),
            ticks_ns: self
                .ticks_ns
                .checked_add(delta_ns)
                .ok_or(EconError::Overflow("logical time add"))?,
        })
    }

    pub fn is_after(&self, other: &LogicalTime) -> Result<bool> {
        Ok(self.checked_diff(other)? > 0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonoTime {
    pub boot_namespace: String,
    pub ticks_ns: i64,
}

impl MonoTime {
    pub fn new(boot_namespace: impl Into<String>, ticks_ns: i64) -> MonoTime {
        MonoTime {
            boot_namespace: boot_namespace.into(),
            ticks_ns,
        }
    }

    pub fn checked_diff(&self, earlier: &MonoTime) -> Result<i64> {
        if self.boot_namespace != earlier.boot_namespace {
            return Err(EconError::ClockNamespace {
                expected: earlier.boot_namespace.clone(),
                observed: self.boot_namespace.clone(),
            });
        }
        self.ticks_ns
            .checked_sub(earlier.ticks_ns)
            .ok_or(EconError::Overflow("mono time difference"))
    }

    pub fn checked_add_ns(&self, delta_ns: i64) -> Result<MonoTime> {
        Ok(MonoTime {
            boot_namespace: self.boot_namespace.clone(),
            ticks_ns: self
                .ticks_ns
                .checked_add(delta_ns)
                .ok_or(EconError::Overflow("mono time add"))?,
        })
    }

    pub fn is_after(&self, other: &MonoTime) -> Result<bool> {
        Ok(self.checked_diff(other)? > 0)
    }
}

pub trait LogicalClock: Send + Sync {
    fn now(&self) -> LogicalTime;
}

pub trait AuthorityClock: Send + Sync {
    fn now(&self) -> MonoTime;
}

/// Deterministic simulated clock. Only the owning driver may advance it.
pub struct VirtualClock {
    timeline: TimelineId,
    current_ns: AtomicI64,
}

impl VirtualClock {
    pub fn new(timeline: TimelineId, start_ns: i64) -> VirtualClock {
        VirtualClock {
            timeline,
            current_ns: AtomicI64::new(start_ns),
        }
    }

    /// Advance monotonically; going backwards or overflowing is a hard error.
    pub fn advance_to(&self, ticks_ns: i64) -> Result<LogicalTime> {
        let mut current = self.current_ns.load(Ordering::Acquire);
        loop {
            if ticks_ns < current {
                return Err(EconError::InvalidInput(format!(
                    "virtual clock cannot move backwards: {ticks_ns} < {current}"
                )));
            }
            match self.current_ns.compare_exchange(
                current,
                ticks_ns,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
        Ok(LogicalTime::new(self.timeline.clone(), ticks_ns))
    }

    pub fn timeline(&self) -> &TimelineId {
        &self.timeline
    }
}

impl LogicalClock for VirtualClock {
    fn now(&self) -> LogicalTime {
        LogicalTime::new(self.timeline.clone(), self.current_ns.load(Ordering::Acquire))
    }
}

/// Cloneable handle to a shared authority clock (one boot namespace per host boot).
#[derive(Clone)]
pub struct AuthorityClockHandle {
    inner: Arc<AuthorityClockCore>,
}

struct AuthorityClockCore {
    boot_namespace: String,
    origin: Instant,
    last_ns: AtomicI64,
    contract_offset_ns: AtomicI64,
}

impl AuthorityClockHandle {
    pub fn new(boot_namespace: impl Into<String>) -> AuthorityClockHandle {
        AuthorityClockHandle {
            inner: Arc::new(AuthorityClockCore {
                boot_namespace: boot_namespace.into(),
                contract_offset_ns: AtomicI64::new(Self::system_utc_ns()),
                origin: Instant::now(),
                last_ns: AtomicI64::new(0),
            }),
        }
    }

    pub fn boot_namespace(&self) -> &str {
        &self.inner.boot_namespace
    }

    /// Wall-clock style UTC nanoseconds since the Unix epoch, for provenance only.
    pub fn utc_now_ns(&self) -> i64 {
        Self::system_utc_ns()
    }

    fn system_utc_ns() -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_nanos().min(i64::MAX as u128) as i64,
            Err(_) => 0,
        }
    }

    fn elapsed_ns(&self) -> i64 {
        let elapsed = self.inner.origin.elapsed().as_nanos().min(i64::MAX as u128) as i64;
        self.inner.last_ns.fetch_max(elapsed, Ordering::AcqRel).max(elapsed)
    }

    /// For enforcing contract deadlines only. Service and writer share the
    /// highest observed UTC offset, so a backward correction cannot extend a
    /// lease, even while the Worker is disconnected. Never use as evidence UTC.
    pub fn contract_now_ns(&self) -> i64 {
        let wall = self.utc_now_ns();
        self.contract_sample(wall, self.elapsed_ns())
    }

    fn contract_sample(&self, wall: i64, elapsed: i64) -> i64 {
        let offset = wall.saturating_sub(elapsed);
        let previous = self.inner.contract_offset_ns.fetch_max(offset, Ordering::AcqRel);
        elapsed.saturating_add(previous.max(offset))
    }
}

impl AuthorityClock for AuthorityClockHandle {
    fn now(&self) -> MonoTime {
        MonoTime::new(self.inner.boot_namespace.clone(), self.elapsed_ns())
    }
}

/// Fixed clock for deterministic tests and replay (never authorizes real sending).
#[derive(Clone)]
pub struct FixedAuthorityClock {
    time: MonoTime,
}

impl FixedAuthorityClock {
    pub fn new(time: MonoTime) -> FixedAuthorityClock {
        FixedAuthorityClock { time }
    }
}

impl AuthorityClock for FixedAuthorityClock {
    fn now(&self) -> MonoTime {
        self.time.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_clock_is_monotonic() {
        let clock = VirtualClock::new(TimelineId::new("tl-1").unwrap(), 100);
        assert_eq!(clock.now().ticks_ns, 100);
        clock.advance_to(200).unwrap();
        assert!(clock.advance_to(199).is_err());
        assert_eq!(clock.now().ticks_ns, 200);
    }

    #[test]
    fn namespaces_cannot_be_compared() {
        let a = LogicalTime::new(TimelineId::new("a").unwrap(), 10);
        let b = LogicalTime::new(TimelineId::new("b").unwrap(), 20);
        assert!(matches!(
            b.checked_diff(&a),
            Err(EconError::ClockNamespace { .. })
        ));
        let m1 = MonoTime::new("boot-1", 10);
        let m2 = MonoTime::new("boot-2", 20);
        assert!(matches!(
            m2.checked_diff(&m1),
            Err(EconError::ClockNamespace { .. })
        ));
    }

    #[test]
    fn contract_deadline_survives_wall_clock_rollback_across_handles() {
        let service = AuthorityClockHandle::new("contract");
        let writer = service.clone();
        let start = service.inner.contract_offset_ns.load(Ordering::Acquire);
        // A correction before the first lease cannot move the startup floor.
        assert_eq!(writer.contract_sample(start - 20, 10), start + 10);
        let expiry = start + 100;
        assert_eq!(service.contract_sample(expiry, 20), expiry);
        // Keep counting elapsed time from the forward jump, even after a
        // second correction and a new Worker binding on another handle.
        assert_eq!(writer.contract_sample(start, 21), expiry + 1);
        assert_eq!(service.contract_sample(start + 50, 50), expiry + 30);
        assert_eq!(writer.contract_sample(i64::MAX, 60), i64::MAX);
        assert_eq!(service.contract_sample(0, 70), i64::MAX);
        assert!(service.utc_now_ns() < i64::MAX);
    }

    #[test]
    fn authority_clock_is_monotonic() {
        let clock = AuthorityClockHandle::new("boot-test");
        let first = clock.now();
        let second = clock.now();
        assert!(second.ticks_ns >= first.ticks_ns);
        assert_eq!(first.boot_namespace, second.boot_namespace);
    }
}
