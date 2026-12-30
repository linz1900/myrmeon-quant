//! Bounded by a permit per tracked order, including restored orders.
//! Each job owns one state machine. A due poll never occupies a sleeping
//! thread. Two independent pools keep slow history reads out of reply intake.
use std::{
    collections::BTreeMap, io,
    sync::{atomic::{AtomicBool, Ordering}, Arc, Condvar, Mutex}, thread,
    time::{Duration, Instant},
};

pub(crate) fn capacity() -> usize {
    std::env::var("MYRMEON_RECONCILIATION_CAPACITY").ok()
        .and_then(|s| s.parse().ok()).filter(|n| (1..=4096).contains(n)).unwrap_or(256)
}

#[derive(Debug)]
pub(crate) struct Exhausted;
impl std::fmt::Display for Exhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("native reconciliation capacity occupied")
    }
}
impl std::error::Error for Exhausted {}
pub(crate) fn exhausted() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, Exhausted)
}

/// A due job owns a runnable state machine. A private order hint may need to
/// run that same job before its normal poll delay expires; the job keeps its
/// single slot and identity, only its next due time changes.
struct Job {
    monitor: Option<String>,
    immediate_follow_up: bool,
    run: Box<dyn FnMut() -> Option<Duration> + Send>,
    wake: Option<Arc<WakeShare>>,
    wake_id: Option<u64>,
}
#[derive(Default)]
struct WakeShare {
    /// A wake arrived while the job was running (so it could not be retimed in
    /// the queue). The next re-insertion consumes it as a zero delay.
    pending: AtomicBool,
}
/// One wake handle per scheduled order job. Clones are cheap; the handle never
/// creates a second job or a second queue entry.
#[derive(Clone)]
pub(crate) struct JobWake {
    replies: Arc<Queue>,
    reads: Arc<Queue>,
    share: Arc<WakeShare>,
    id: u64,
}
impl JobWake {
    /// Pull the next due time to now. No-op once the job has finished or the
    /// scheduler is closed. Concurrent calls collapse into one pending wake.
    pub(crate) fn wake(&self) {
        self.share.pending.store(true, Ordering::SeqCst);
        // A reply-triggered order starts in `replies`; after its first run it
        // is re-inserted by the worker into `reads`. A single wake handle must
        // find the job in whichever queue currently owns it (and if it is
        // running, the pending bit makes its next insertion immediate).
        self.replies.wake(self.id, &self.share);
        self.reads.wake(self.id, &self.share);
    }
}
/// Keep the monitor available for an explicit wake and shutdown transfer,
/// without putting any deadline on the worker or overflowing an Instant.
pub(crate) const WAIT_FOR_SIGNAL: Duration = Duration::MAX;

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Due {
    At(Instant),
    Signal,
}

#[derive(Default)]
struct State {
    jobs: BTreeMap<(Due, u64), Job>,
    seq: u64,
    closed: bool,
    retiring: bool,
    drain_queued: bool,
    next_wake: u64,
    /// wake id -> current queue key for the one job holding that id.
    wake_index: BTreeMap<u64, (Due, u64)>,
}
#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    ready: Condvar,
}
impl Queue {
    fn insert(&self, delay: Duration, job: Job) {
        let state = self.state.lock().unwrap();
        if state.closed { return; }
        // A hint that arrived while the job was running requests exactly one
        // immediate continuation. It must not shorten the later normal poll.
        if job.wake.as_ref().is_some_and(|share| share.pending.swap(false, Ordering::SeqCst)) {
            return self.insert_locked(state, Duration::ZERO, job);
        }
        self.insert_locked(state, delay, job);
    }
    fn insert_locked(&self, mut state: std::sync::MutexGuard<'_, State>, delay: Duration, job: Job) {
        state.seq += 1;
        let seq = state.seq;
        let at = if delay == WAIT_FOR_SIGNAL { Due::Signal } else { Due::At(Instant::now() + delay) };
        if let Some(id) = job.wake_id {
            state.wake_index.insert(id, (at, seq));
        }
        state.jobs.insert((at, seq), job);
        self.ready.notify_one();
    }
    fn take(&self) -> Option<Job> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.closed || state.retiring && (!state.drain_queued || state.jobs.is_empty()) {
                return None;
            }
            state = match state.jobs.first_key_value() {
                None | Some((&(Due::Signal, _), _)) => self.ready.wait(state).unwrap(),
                Some((&(Due::At(at), _), _)) => {
                    let delay = at.saturating_duration_since(Instant::now());
                    if delay.is_zero() {
                        let (key, job) = state.jobs.pop_first()?;
                        if let Some(id) = job.wake_id {
                            if state.wake_index.get(&id) == Some(&key) {
                                state.wake_index.remove(&id);
                            }
                        }
                        return Some(job);
                    }
                    self.ready.wait_timeout(state, delay).unwrap().0
                }
            };
        }
    }
    fn wake(&self, id: u64, expected: &Arc<WakeShare>) {
        let mut state = self.state.lock().unwrap();
        if state.closed { return; }
        let Some((at, seq)) = state.wake_index.get(&id).copied() else { return; };
        if !state.jobs.get(&(at, seq)).and_then(|job| job.wake.as_ref())
            .is_some_and(|actual| Arc::ptr_eq(actual, expected)) { return; }
        let Some(job) = state.jobs.remove(&(at, seq)) else { return; };
        // The job is about to run now; consume the pending bit here so its
        // subsequent re-insertion uses the ordinary poll delay.
        if let Some(share) = &job.wake { share.pending.store(false, Ordering::SeqCst); }
        let now = Due::At(Instant::now());
        state.wake_index.insert(id, (now, seq));
        state.jobs.insert((now, seq), job);
        self.ready.notify_one();
    }
    fn retire(&self, drain_queued: bool) {
        let mut state = self.state.lock().unwrap();
        state.retiring = true;
        state.drain_queued = drain_queued;
        self.ready.notify_all();
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        let pending = std::mem::take(&mut state.jobs);
        state.wake_index.clear();
        self.ready.notify_all();
        drop(state);
        drop(pending);
    }
}

#[derive(Default)]
pub(crate) struct Scheduler {
    workers: Mutex<Vec<thread::JoinHandle<()>>>,
    response_slots: Arc<std::sync::atomic::AtomicUsize>,
    replies: Arc<Queue>,
    reads: Arc<Queue>,
}
const REPLY_WORKERS: usize = 8;
pub(crate) struct ResponseSlot(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for ResponseSlot {
    fn drop(&mut self) { self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel); }
}
impl Scheduler {
    // Never send an order whose reply would have to queue behind another
    // socket timeout. Release this slot before any follow-up query.
    pub(crate) fn response_slot(&self) -> io::Result<ResponseSlot> {
        reserve(&self.response_slots, REPLY_WORKERS, false)?;
        Ok(ResponseSlot(self.response_slots.clone()))
    }

    pub(crate) fn new() -> io::Result<Self> {
        let s = Self::default();
        for (name, input, count) in [("venue-reply", &s.replies, REPLY_WORKERS), ("venue-reconcile", &s.reads, 4)] {
            for _ in 0..count {
                let input = input.clone();
                let reads = s.reads.clone();
                let worker = thread::Builder::new().name(name.into()).spawn(move || {
                    while let Some(mut job) = input.take() {
                        if let Some(delay) = (job.run)() {
                            job.immediate_follow_up = delay.is_zero();
                            reads.insert(delay, job);
                        }
                    }
                })?;
                s.workers.lock().unwrap().push(worker);
            }
        }
        Ok(s)
    }
    /// Schedule a job at once and return the only handle that can pull its
    /// next due time forward. Repeated hints reuse this handle; the order
    /// still owns at most one in-flight job and one queue entry.
    pub(crate) fn submit(&self, restored: bool, job: impl FnMut() -> Option<Duration> + Send + 'static) -> JobWake {
        self.submit_monitor(restored, None, job)
    }

    pub(crate) fn submit_monitor(&self, restored: bool, monitor: Option<String>,
        job: impl FnMut() -> Option<Duration> + Send + 'static) -> JobWake {
        let queue = if restored { &self.reads } else { &self.replies };
        let share = Arc::new(WakeShare::default());
        let id = {
            // Both initial queues eventually insert into reads. Use one ID
            // space and additionally check handle identity when retiming.
            let mut state = self.reads.state.lock().unwrap();
            state.next_wake = state.next_wake.checked_add(1).expect("scheduler id exhausted");
            state.next_wake
        };
        queue.insert(Duration::ZERO, Job {
            monitor,
            immediate_follow_up: false,
            run: Box::new(job),
            wake: Some(share.clone()),
            wake_id: Some(id),
        });
        JobWake { replies: self.replies.clone(), reads: self.reads.clone(), share, id }
    }

    /// Called only after every Gateway submission has returned. A queued
    /// response still owns a socket and must run once. Polls already reading
    /// finish normally. Their continuations remain parked for transfer.
    /// Joining belongs to the shutdown worker, never the economic turn.
    pub(crate) fn drain_reports(&self) -> io::Result<Vec<String>> {
        let failed = || io::Error::other("venue report producer did not drain");
        self.reads.retire(false);
        self.replies.retire(true);
        let workers = std::mem::take(&mut *self.workers.lock().map_err(|_| failed())?);
        if workers.is_empty() { return Err(failed()); }
        let mut ok = true;
        for worker in workers { ok &= worker.join().is_ok(); }
        if !ok || self.response_slots.load(Ordering::Acquire) != 0
            || !self.replies.state.lock().map_err(|_| failed())?.jobs.is_empty()
        { return Err(failed()); }
        let mut pending = {
            let mut reads = self.reads.state.lock().map_err(|_| failed())?;
            if reads.closed { return Err(failed()); }
            reads.wake_index.clear();
            std::mem::take(&mut reads.jobs)
        };
        // A just-delivered FULL reply can require an immediate trade page
        // for the native timestamp or fee. Finish this bounded continuation
        // without waking a sleeping poll or holding either queue lock.
        let mut clients = vec![];
        for job in pending.values_mut().filter(|job| job.monitor.is_some()) {
            let mut pages = 0;
            while job.immediate_follow_up {
                pages += 1;
                if pages > 64 { return Err(failed()); }
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut job.run)) {
                    Ok(None) => { job.monitor = None; break; }
                    Ok(Some(delay)) => job.immediate_follow_up = delay.is_zero(),
                    Err(_) => return Err(failed()),
                }
            }
            if let Some(client) = job.monitor.take() { clients.push(client); }
        }
        clients.sort();
        if clients.windows(2).any(|pair| pair[0] == pair[1]) { return Err(failed()); }
        Ok(clients)
    }
}
impl Drop for Scheduler {
    fn drop(&mut self) {
        self.replies.close();
        self.reads.close();
    }
}

/// Recovery may outnumber a reduced new-order budget. Existing obligations
/// still consume slots, so fresh placements cannot grow that excess.
pub(crate) fn reserve(active: &std::sync::atomic::AtomicUsize, limit: usize, restored: bool) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    active.try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
        if restored || n < limit { n.checked_add(1) } else { None }
    }).map(|_| ()).map_err(|_| exhausted())
}

#[test]
fn reduced_capacity_allows_recovery_and_defers_new_risk() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let active = AtomicUsize::new(0);
    for _ in 0..257 { reserve(&active, 1, true).unwrap(); }
    assert_eq!(active.load(Ordering::Acquire), 257);
    assert_eq!(reserve(&active, 1, false).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    active.fetch_sub(256, Ordering::AcqRel);
    assert!(reserve(&active, 1, false).is_err());
    active.fetch_sub(1, Ordering::AcqRel);
    reserve(&active, 1, false).unwrap();
}

#[test]
fn a_ninth_pending_reply_cannot_start_its_socket_deadline() {
    let pool = Scheduler::new().unwrap();
    let mut held: Vec<_> = (0..REPLY_WORKERS).map(|_| pool.response_slot().unwrap()).collect();
    assert!(pool.response_slot().is_err());
    held.pop();
    assert!(pool.response_slot().is_ok());
}

#[test]
fn hint_wake_pulls_one_sleeping_job_forward_and_finished_handle_is_inert() {
    let pool = Scheduler::new().unwrap();
    let (runs, seen) = std::sync::mpsc::channel();
    let mut count = 0;
    let wake = pool.submit(false, move || {
        count += 1;
        runs.send((count, Instant::now())).unwrap();
        if count < 2 { Some(Duration::from_secs(30)) } else { None }
    });
    let first = seen.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(first.0, 1);
    // The job is now sleeping on its 30s poll. A single wake pulls that same
    // job forward; no second job or extra queue entry is created.
    std::thread::sleep(Duration::from_millis(40));
    let begin = Instant::now();
    wake.wake();
    let second = seen.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(second.0, 2);
    assert!(second.1.duration_since(begin) < Duration::from_millis(600), "wake was not prompt");
    // The job finished (returned None). A stale/racing wake must not revive it.
    std::thread::sleep(Duration::from_millis(40));
    wake.wake();
    assert!(seen.recv_timeout(Duration::from_millis(180)).is_err(), "finished job resurrected");
}

#[test]
fn wake_while_running_joins_the_existing_job_as_one_immediate_continuation() {
    let pool = Scheduler::new().unwrap();
    let (runs, seen) = std::sync::mpsc::channel();
    let mut count = 0;
    let wake = pool.submit(true, move || {
        count += 1;
        runs.send((count, Instant::now())).unwrap();
        if count == 1 {
            // Simulate a hint arriving after dispatch but while this job owns
            // the order. It must merge into one follow-up, not a parallel job.
            std::thread::sleep(Duration::from_millis(120));
            Some(Duration::from_secs(30))
        } else {
            None
        }
    });
    let first = seen.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(first.0, 1);
    std::thread::sleep(Duration::from_millis(20));
    let begin = Instant::now();
    wake.wake();
    let second = seen.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(second.0, 2);
    assert!(second.1.duration_since(begin) < Duration::from_secs(2), "running wake was lost");
    // Exactly one continuation: no third run after another wake.
    std::thread::sleep(Duration::from_millis(40));
    wake.wake();
    assert!(seen.recv_timeout(Duration::from_millis(180)).is_err(), "duplicate wake created a run");
}

#[test]
fn restored_and_new_jobs_do_not_share_a_wake_target() {
    let pool = Scheduler::new().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let start = |restored| {
        let out = tx.clone();
        let mut n = 0;
        pool.submit(restored, move || {
            n += 1;
            let _ = out.send((restored, n));
            (n == 1).then_some(Duration::from_secs(30))
        })
    };
    let timeout = Duration::from_secs(2);
    let a = start(true);
    assert_eq!(rx.recv_timeout(timeout).unwrap(), (true, 1));
    let b = start(false);
    assert_eq!(rx.recv_timeout(timeout).unwrap(), (false, 1));
    assert_ne!(a.id, b.id);
    a.wake();
    assert_eq!(rx.recv_timeout(timeout).unwrap(), (true, 2));
    a.wake();
    b.wake();
    assert_eq!(rx.recv_timeout(timeout).unwrap(), (false, 2));
}

/// T08 (scheduler): while job A is in flight, 100 unrelated wakes for job B
/// collapse into one active B continuation. Neither key creates a second job,
/// both progress, and later wakes for finished B are inert.
#[test]
fn t08_hundred_unrelated_wakes_do_not_starve_or_duplicate_a_job() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::channel;
    let pool = Scheduler::new().unwrap();
    let timeout = Duration::from_secs(3);
    let (a_started_tx, a_started) = channel();
    let (release_tx, release) = channel::<()>();
    let (a_done_tx, a_done) = channel();
    let mut a_runs = 0u32;
    let a_wake = pool.submit(false, move || {
        a_runs += 1;
        a_started_tx.send(a_runs).unwrap();
        let _ = release.recv_timeout(Duration::from_secs(3));
        a_done_tx.send(a_runs).unwrap();
        None
    });
    assert_eq!(a_started.recv_timeout(timeout).unwrap(), 1);

    let (b_started_tx, b_started) = channel();
    let (b_second_tx, b_second) = channel();
    let b_runs = Arc::new(AtomicUsize::new(0));
    let counter = b_runs.clone();
    let b_wake = pool.submit(true, move || {
        let run = counter.fetch_add(1, Ordering::SeqCst) + 1;
        if run == 1 {
            b_started_tx.send(()).unwrap();
            thread::sleep(Duration::from_millis(150));
            Some(Duration::from_secs(30))
        } else {
            b_second_tx.send(()).unwrap();
            None
        }
    });
    b_started.recv_timeout(timeout).unwrap();
    // A is blocked inside its own run while 100 wakes for the unrelated key B
    // arrive. B owns exactly one running job; the wakes merge into its pending
    // bit and must produce at most one immediate continuation.
    for _ in 0..100 {
        b_wake.wake();
    }
    b_second.recv_timeout(timeout).unwrap();
    assert_eq!(b_runs.load(Ordering::SeqCst), 2, "100 wakes must merge into one continuation");
    assert!(a_done.try_recv().is_err(), "A must still be the one in-flight job");
    // A is not starved by B's updates: releasing A finishes its own job once.
    release_tx.send(()).unwrap();
    assert_eq!(a_done.recv_timeout(timeout).unwrap(), 1);
    assert_eq!(b_runs.load(Ordering::SeqCst), 2);
    // Further wakes for finished/inactive handles cannot revive either job.
    b_wake.wake();
    a_wake.wake();
    thread::sleep(Duration::from_millis(40));
    assert_eq!(b_runs.load(Ordering::SeqCst), 2, "finished B job was revived");
}


#[test]
fn shutdown_waits_for_active_poll_and_reply_then_parks_monitors() {
    let pool = Scheduler::new().unwrap();
    let (started, seen) = std::sync::mpsc::channel();
    let (poll, poll_wait) = std::sync::mpsc::channel();
    let (reply, reply_wait) = std::sync::mpsc::channel();
    for (restored, client, wait) in [(true, "poll", poll_wait), (false, "reply", reply_wait)] {
        let tx = started.clone();
        pool.submit_monitor(restored, Some(client.into()), move || {
            tx.send(client).unwrap();
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
            Some(Duration::from_secs(60))
        });
    }
    for _ in 0..2 { seen.recv_timeout(Duration::from_secs(2)).unwrap(); }
    let (done, drained) = std::sync::mpsc::channel();
    thread::spawn(move || done.send(pool.drain_reports()).unwrap());
    assert!(drained.recv_timeout(Duration::from_millis(50)).is_err());
    poll.send(()).unwrap();
    assert!(drained.recv_timeout(Duration::from_millis(50)).is_err());
    reply.send(()).unwrap();
    assert_eq!(drained.recv_timeout(Duration::from_secs(2)).unwrap().unwrap(), ["poll", "reply"]);
}

#[test]
fn shutdown_rejects_panicked_producer_and_unreturned_response_slot() {
    let pool = Scheduler::new().unwrap();
    pool.submit(false, || panic!("synthetic failed producer"));
    assert!(pool.drain_reports().is_err());
    let pool = Scheduler::new().unwrap();
    let _held = pool.response_slot().unwrap();
    assert!(pool.drain_reports().is_err());
}

#[test]
fn shutdown_finishes_immediate_trade_detail_without_restarting_poll_timer() {
    let pool = Scheduler::new().unwrap();
    let (done, completed) = std::sync::mpsc::channel();
    let mut count = 0;
    pool.submit_monitor(false, Some("trade".into()), move || {
        count += 1;
        if count == 1 { return Some(Duration::ZERO); }
        done.send(count).unwrap();
        None
    });
    assert!(pool.drain_reports().unwrap().is_empty());
    assert_eq!(completed.try_recv().unwrap(), 2);
}

#[test]
fn signal_only_monitor_wakes_and_transfers_without_timer() {
    let pool = Scheduler::new().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let wake = pool.submit_monitor(true, Some("prior".into()), move || {
        tx.send(()).unwrap();
        Some(WAIT_FOR_SIGNAL)
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    wake.wake();
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(pool.drain_reports().unwrap(), ["prior"]);
}
