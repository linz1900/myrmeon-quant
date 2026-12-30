use super::*;

#[derive(Default)]
pub(super) struct LocalRisk {
    enabled: bool,
    requested: u64,
    saved: u64,
    job: Option<thread::JoinHandle<()>>,
    retry: Option<Instant>,
}

impl LocalRisk {
    pub(super) fn drain_pending(&self) -> bool { self.job.is_some() }

    pub(super) fn new(enabled: bool) -> Self {
        let mut local = Self::default();
        local.enabled = enabled;
        local
    }
}

impl Drop for LocalRisk {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            let _ = job.join();
        }
    }
}

fn invalid() -> EconError {
    EconError::Conflict { what: "risk dispatch journal mismatch" }
}

pub(super) fn available(rt: &Runtime) -> bool {
    !rt.journal_invalid_batch && rt.journal_deferred.is_empty()
        && (if rt.local_risk.enabled { rt.journal.remaining_capacity() > 0 }
            else { !journal_admission_blocked(rt) })
}

pub(super) fn covers(rt: &Runtime, sequence: u64) -> bool {
    sequence <= rt.journal.durable_prefix().max(rt.local_risk.saved)
}

pub(super) fn request(rt: &mut Runtime, sequence: u64) {
    if rt.local_risk.enabled {
        rt.local_risk.requested = rt.local_risk.requested.max(sequence);
    }
}

fn save(path: &std::path::Path, origin: Json, stream: &str, epoch: u64, base: u64,
        digest: Digest, events: &[DomainEvent]) -> Result<()> {
    let record = protocol::journal_append(stream, epoch, events)
        .set("opening", origin)
        .set("base", Json::int(base as i64))
        .set("digest", Json::str(digest.hex()));
    let seal = Digest::of_json(&record);
    jsonutil::save_durable(path, &Json::object()
        .set("record", record).set("checksum", Json::str(seal.hex())))
}

pub(super) fn schedule(rt: &mut Runtime, urgent: &UrgentIngress) {
    let target = rt.local_risk.requested;
    if covers(rt, target) || rt.local_risk.job.is_some() || rt.journal_invalid_batch
        || target > rt.journal.produced_prefix()
        || rt.local_risk.retry.is_some_and(|t| t > Instant::now()) {
        return;
    }
    let path = rt.config.status_file.with_extension("risk-journal.json");
    let epoch = rt.journal.epoch();
    let origin = rt.config.epoch_record(epoch);
    let stream = rt.journal.stream_id().to_owned();
    let base = rt.journal.durable_prefix();
    let digest = rt.journal.durable_digest();
    let events = rt.journal.retained_events();
    let through = rt.journal.produced_prefix();
    let notify = urgent.clone();
    match thread::Builder::new().name("risk-journal".into()).spawn(move || {
        let result = save(&path, origin, &stream, epoch, base, digest, &events).map(|_| through);
        notify.send(Event::RiskRecorded(result));
    }) {
        Ok(job) => rt.local_risk.job = Some(job),
        Err(e) => complete(rt, Err(EconError::InvalidInput(e.to_string()))),
    }
}

pub(super) fn complete(rt: &mut Runtime, result: Result<u64>) {
    rt.local_risk.job.take();
    match result {
        Ok(through) => {
            rt.local_risk.saved = through;
            rt.local_risk.retry = None;
            operator::release_confirmed(rt);
            exit_guard::release(rt);
        }
        Err(_) => {
            rt.local_risk.retry = Some(Instant::now() + Duration::from_secs(1));
            operator::release_confirmed(rt);
            exit_guard::release(rt);
            rt.diagnostics.append(rt.config.status_file.with_extension("install-errors.log"),
                &protocol::error_message("RISK_JOURNAL_UNAVAILABLE", "Local write failed"));
        }
    }
}

fn verify_overlap(socket: &mut TcpStream, stream: &str, epoch: u64, events: &[DomainEvent]) -> Result<()> {
    let mut start = 0;
    while start < events.len() {
        let mut end = start;
        let mut bytes = 0;
        for event in &events[start..] {
            bytes += event.to_json().canonical_string().len() + 1;
            if end > start && bytes > 1024 * 1024 { break; }
            end += 1;
        }
        let frame = protocol::journal_append(stream, epoch, &events[start..end])
            .set("type", Json::str(protocol::JOURNAL_VERIFY));
        write_frame(socket, &frame).map_err(|_| invalid())?;
        let reply = read_frame(socket).map_err(|_| invalid())?;
        if reply.str_field("type")? != protocol::JOURNAL_VERIFY || !reply.bool_field("verified")? {
            return Err(invalid());
        }
        start = end;
    }
    Ok(())
}

fn pending(config: &ServiceConfig, previous: u64, stream: &str, head: &Json, file: &Json,
           socket: &mut TcpStream) -> Result<Option<JournalOutbox>> {
    let record = file.get("record").ok_or_else(invalid)?;
    if file.str_field("checksum")? != Digest::of_json(record).hex()
        || head.str_field("type")? != protocol::JOURNAL_STREAM_HEAD || head.str_field("stream_id")? != stream {
        return Err(invalid());
    }
    let (id, epoch, events) = protocol::journal_append_from(record)?;
    let base = record.uint_field::<u64>("base")?;
    let first = Digest::parse_hex(record.str_field("digest")?)?;
    let last = events.last().ok_or_else(invalid)?.sequence;
    let committed = head.uint_field::<u64>("durable_prefix")?;
    let digest = Digest::parse_hex(head.str_field("durable_digest")?)?;
    if id != stream || epoch == 0 || epoch > previous || committed < base
        || record.get("opening") != Some(&config.epoch_record(epoch)) {
        return Err(invalid());
    }
    let mut out = JournalOutbox::new(id, epoch);
    out.resume_from_durable(base, first)?;
    out.produce(&events)?;
    if head.uint_field::<u64>("last_epoch")? > previous {
        return Err(invalid());
    }
    if committed > last {
        verify_overlap(socket, stream, epoch, &events)?;
        return Ok(None);
    }
    let anchor = if committed == base { first } else {
        events.get((committed - base - 1) as usize).ok_or_else(invalid)?.event_id
    };
    if anchor != digest {
        return Err(invalid());
    }
    verify_overlap(socket, stream, epoch, &events[..(committed - base) as usize])?;
    if committed == last {
        return Ok(None);
    }
    if epoch != previous || head.uint_field::<u64>("last_epoch")? > epoch {
        return Err(invalid());
    }
    let mut missing = JournalOutbox::new(stream.to_owned(), epoch);
    missing.resume_from_durable(committed, digest)?;
    missing.produce(&events[(committed - base) as usize..])?;
    Ok(Some(missing))
}

pub(super) fn recover(config: &ServiceConfig, previous: u64, stream: &str, head: &mut Json,
        welcome: &Json, socket: &mut TcpStream) -> Result<()> {
    let path = config.status_file.with_extension("risk-journal.json");
    if !path.try_exists().map_err(|_| invalid())? {
        return Ok(());
    }
    let file = jsonutil::load(&path)?;
    if let Some(mut missing) = pending(config, previous, stream, head, &file, socket)? {
        missing.session_started(welcome)?;
        while let Some((frame, through)) = missing.append_with_end() {
            let before = missing.durable_prefix();
            write_frame(socket, &frame).map_err(|_| invalid())?;
            let ack = read_frame(socket).map_err(|_| invalid())?;
            missing.apply_ack_frame_with_header(&ack, through).map_err(|_| invalid())?;
            if missing.durable_prefix() <= before {
                return Err(invalid());
            }
            missing.take_released();
        }
        write_frame(socket, &protocol::message(protocol::JOURNAL_STREAM_HEAD)
            .set("stream_id", Json::str(stream))).map_err(|_| invalid())?;
        *head = read_frame(socket).map_err(|_| invalid())?;
        if head.str_field("type")? != protocol::JOURNAL_STREAM_HEAD
            || head.str_field("stream_id")? != stream
            || head.uint_field::<u64>("last_epoch")? != missing.epoch()
            || head.uint_field::<u64>("durable_prefix")? != missing.durable_prefix()
            || head.str_field("durable_digest")? != missing.durable_digest().hex() {
            return Err(invalid());
        }
    }
    std::fs::remove_file(path).map_err(|_| invalid())
}
