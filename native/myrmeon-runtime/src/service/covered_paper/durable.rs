//! Isolated Service client of the existing library-test Journal listener.
//! Only the disposable dated stream is eligible. No production configuration,
//! inherited database defaults, automatic retry or stream import is accepted.
use super::{
    invalid, object, regular, reserve, Digest, File, Json, PathBuf, ProgramStream, Result,
};
use crate::{
    journal::{
        prefix::replay::{self, Pin},
        JournalConfig,
    },
    jsonutil, protocol,
};
use myrmeon_core::{event::DomainEvent, EconError};
use myrmeon_platform::{
    clock::boot_namespace,
    ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole},
    pg::{PgConnection, QueryBudget},
};
use std::{
    env,
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    time::Duration,
};

const STREAM: &str = "domain:dated";
const TOKEN: &str = "dated-test-private-journal";

fn mismatch() -> EconError {
    invalid("COVERED_JOURNAL_MISMATCH")
}
fn isolate() -> EconError {
    invalid("COVERED_JOURNAL_ISOLATION")
}

fn projection_of(rows: &[Json]) -> Result<Json> {
    let last = match rows.last() {
        Some(row) => object(row, "event_id")?.clone(),
        None => Json::Null,
    };
    Ok(Json::object()
        .set("through", Json::int(rows.len() as i64))
        .set(
            "archive_sha256",
            Json::str(Digest::of_json(&Json::array(rows.to_vec())).hex()),
        )
        .set("event_id", last))
}

pub(super) fn projection(run: &ProgramStream) -> Result<Json> {
    projection_of(
        &run.recorded()?
            .iter()
            .map(DomainEvent::to_json)
            .collect::<Vec<_>>(),
    )
}

pub(super) fn cut(stage: &str, through: u64) {
    if env::var("MYRMEON_COVERED_CUT").ok() == Some(format!("{stage}:{through}")) {
        std::process::exit(86);
    }
}

fn cluster_identity(db: &mut PgConnection) -> Result<String> {
    let rows = db
        .simple_query_bounded(
            "SELECT system_identifier::text FROM pg_control_system()",
            QueryBudget::SMALL,
        )
        .map_err(|_| isolate())?;
    let id = rows
        .first()
        .and_then(|r| r.first())
        .and_then(Option::as_deref)
        .ok_or_else(isolate)?;
    if rows.len() != 1 || id.parse::<u64>().unwrap_or(0) == 0 {
        return Err(isolate());
    }
    Ok(id.to_owned())
}

pub(super) struct Connection {
    pub(super) cluster_id: String,
    config: JournalConfig,
    socket: TcpStream,
    session: String,
    staged: Option<DomainEvent>,
    _exclusive: File,
}

impl Connection {
    pub(super) fn open() -> Result<Self> {
        let root = PathBuf::from(env::var_os("MYRMEON_R1_TEST_ROOT").ok_or_else(isolate)?);
        if !root.is_absolute()
            || root.canonicalize().map_err(|_| isolate())?
                != env::temp_dir().canonicalize().map_err(|_| isolate())?
        {
            return Err(isolate());
        }
        let lane = root.join("dated-pg");
        for dir in [&root, &root.join("cluster"), &lane] {
            regular(dir, true)?;
        }
        for path in [
            "cluster/PG_VERSION",
            "test.json",
            "dated-pg/journal.json",
            "dated-pg/journal-ready.json",
            "dated-pg/boot.txt",
        ] {
            regular(&root.join(path), false)?;
        }
        let file = lane.join("journal.json");
        let fixture = jsonutil::load(&root.join("test.json"))?;
        let pg = object(&fixture, "pg")?;
        let port = pg.uint_field::<u16>("port")?;
        if pg.str_field("host")? != "127.0.0.1"
            || pg.str_field("database")? != "interval_test"
            || pg.str_field("user")? != "fixture"
            || pg.str_field("password")?.is_empty()
            || port == 0
            || env::var("MYRMEON_TEST_PG_PORT").ok() != Some(port.to_string())
            || jsonutil::load(&file)?.get("pg") != Some(pg)
        {
            return Err(isolate());
        }
        for key in ["host", "user", "database", "password"] {
            let supplied = env::var(format!("MYRMEON_TEST_PG_{}", key.to_ascii_uppercase()))
                .map_err(|_| isolate())?;
            if supplied != pg.str_field(key)? {
                return Err(isolate());
            }
        }
        let config = JournalConfig::load(&file)?;
        if config.bind != "127.0.0.1:0"
            || config.token != TOKEN
            || !config.rolling_prefix
            || config.boot_file != lane.join("boot.txt")
            || config.ready_file != lane.join("journal-ready.json")
            || config.state_dir != lane.join("journal-state")
            || config.pg.host != "127.0.0.1"
            || config.pg.port != port
            || config.pg.user != "fixture"
            || config.pg.database != "interval_test"
            || config.pg.password != pg.str_field("password")?
        {
            return Err(isolate());
        }
        let ready = jsonutil::load(&config.ready_file)?;
        let pid = ready.uint_field::<u32>("pid")?;
        let addr = ready
            .str_field("bind")?
            .parse::<SocketAddrV4>()
            .map_err(|_| isolate())?;
        if pid == 0
            || env::var("MYRMEON_COVERED_JOURNAL_PID").ok() != Some(pid.to_string())
            || ready.str_field("status")? != "READY"
            || ready.get("rolling_prefix") != Some(&Json::Bool(true))
            || *addr.ip() != Ipv4Addr::LOCALHOST
            || addr.port() == 0
        {
            return Err(isolate());
        }
        let exclusive = reserve(&lane.join("covered-service.lock"))?;
        let boot = boot_namespace(&config.boot_file).map_err(|_| isolate())?;
        let mut socket = TcpStream::connect_timeout(&addr.into(), Duration::from_secs(5))
            .map_err(|_| isolate())?;
        set_timeouts(&socket, 10000, 10000).map_err(|_| isolate())?;
        let welcome = handshake_client(
            &mut socket,
            PeerRole::Journal,
            TOKEN,
            &boot,
            "covered-paper",
        )
        .map_err(|_| isolate())?;
        if welcome.uint_field::<u32>("pid")? != pid {
            return Err(isolate());
        }
        let session = welcome.str_field("session")?.to_owned();
        let mut db = PgConnection::connect(&config.pg).map_err(|_| isolate())?;
        let cluster_id = cluster_identity(&mut db)?;
        Ok(Self {
            cluster_id,
            config,
            socket,
            session,
            staged: None,
            _exclusive: exclusive,
        })
    }

    pub(super) fn stage(&mut self, run: &ProgramStream) -> Result<Json> {
        let event = run.recorded()?.last().ok_or_else(mismatch)?;
        if self.staged.is_some() {
            return Err(mismatch());
        }
        self.staged = Some(event.clone());
        projection(run)
    }

    pub(super) fn verify(&self, head: &Json) -> Result<()> {
        self.read_back(head, false).map(|_| ())
    }

    pub(super) fn require_fresh(&self, head: &Json) -> Result<()> {
        self.read_back(head, true).map(|_| ())
    }

    // Genesis requires either a reviewed deployment or verified paused
    // replacement. Both require an unadmitted empty stream.
    pub(super) fn rebuild(&mut self, events: &[DomainEvent]) -> Result<()> {
        if !(1..=128).contains(&events.len()) || self.staged.is_some() {
            return Err(mismatch());
        }
        let mut rows = Vec::with_capacity(events.len());
        let cluster = self.cluster_id.clone();
        let frontier = |rows: &[Json]| -> Result<Json> {
            Ok(Json::object()
                .set("cluster_id", Json::str(&cluster))
                .set("through", Json::int(rows.len() as i64))
                .set("journal", projection_of(rows)?))
        };
        self.admit_empty(&frontier(&[])?)?;
        for event in events {
            rows.push(event.to_json());
            self.staged = Some(event.clone());
            self.append(&frontier(&rows)?)?;
        }
        Ok(())
    }

    pub(super) fn admit_empty(&mut self, head: &Json) -> Result<()> {
        self.require_fresh(head)?;
        let request = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
            .set("stream_id", Json::str(STREAM))
            .set("last_epoch", Json::int(0))
            .set("durable_prefix", Json::int(0))
            .set("durable_digest", Json::str(Digest::ZERO.hex()));
        write_frame(&mut self.socket, &request).map_err(|_| mismatch())?;
        let reply = read_frame(&mut self.socket).map_err(|_| mismatch())?;
        let pin = Pin::from_journal(STREAM, &reply)?;
        if reply.str_field("type")? != protocol::JOURNAL_ADOPT_CHAIN
            || pin.head.sequence != 0
            || pin.head.epoch != 0
            || pin.head.event_id != Digest::ZERO
            || pin.admitted_sequence() != 0
        {
            return Err(invalid("COVERED_JOURNAL_MISMATCH ADMISSION"));
        }
        self.verify(head)
    }

    // Compare the rolling Journal watermark, the full SQL envelopes and the
    // independently pinned Service projection in a read-only snapshot.
    fn read_back(&self, head: &Json, fresh: bool) -> Result<Json> {
        let n = head.uint_field::<u64>("through")?;
        let expected = object(head, "journal")?;
        if n > 128 || expected.uint_field::<u64>("through")? != n {
            return Err(invalid("COVERED_JOURNAL_MISMATCH PROJECTION_COUNT"));
        }
        let mut wire = self.socket.try_clone().map_err(|_| mismatch())?;
        let request =
            protocol::message(protocol::JOURNAL_STREAM_HEAD).set("stream_id", Json::str(STREAM));
        write_frame(&mut wire, &request).map_err(|_| mismatch())?;
        let reply =
            read_frame(&mut wire).map_err(|_| invalid("COVERED_JOURNAL_MISMATCH HEAD_READ"))?;
        if reply.str_field("type")? != protocol::JOURNAL_STREAM_HEAD
            || reply.str_field("stream_id")? != STREAM
            || reply.uint_field::<u64>("durable_prefix")? != n
            || reply.uint_field::<u64>("last_epoch")? > 1
            || reply.uint_field::<u64>("watermark_epoch")? > 1
        {
            return Err(invalid("COVERED_JOURNAL_MISMATCH WATERMARK"));
        }
        let mut db = PgConnection::connect(&self.config.pg).map_err(|_| mismatch())?;
        db.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .map_err(|_| mismatch())?;
        if head.str_field("cluster_id")? != self.cluster_id
            || cluster_identity(&mut db)? != self.cluster_id
        {
            return Err(invalid("COVERED_JOURNAL_MISMATCH CLUSTER"));
        }
        // Compare raw documents too. A typed decoder may discard unknown fields.
        let rows = db.simple_query_bounded("SELECT payload::text FROM myrmeon_journal.journal_events WHERE stream_id='domain:dated' ORDER BY epoch,sequence LIMIT 129", QueryBudget::new(129, 32 << 20)).map_err(|_|mismatch())?;
        if rows.len() as u64 != n {
            return Err(invalid("COVERED_JOURNAL_MISMATCH SQL_COUNT"));
        }
        let raw = rows
            .iter()
            .map(|row| {
                Json::parse(
                    row.first()
                        .and_then(Option::as_deref)
                        .ok_or_else(mismatch)?,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        if &projection_of(&raw)? != expected {
            return Err(invalid("COVERED_JOURNAL_MISMATCH SQL_PROJECTION"));
        }
        if fresh {
            if n != 0
                || reply.get("chain_version").is_some()
                || reply.uint_field::<u64>("last_epoch")? != 0
                || reply.uint_field::<u64>("watermark_epoch")? != 0
                || reply.str_field("durable_digest")? != Digest::ZERO.hex()
            {
                return Err(invalid("COVERED_JOURNAL_MISMATCH GENESIS"));
            }
        } else {
            let pin = Pin::from_journal(STREAM, &reply)
                .map_err(|_| invalid("COVERED_JOURNAL_MISMATCH PIN"))?;
            if pin.admitted_sequence() != 0
                || (n == 0 && (pin.head.epoch != 0 || pin.head.event_id != Digest::ZERO))
                || (n > 0
                    && (pin.head.epoch != 1
                        || pin.head.event_id.hex() != expected.str_field("event_id")?))
            {
                return Err(invalid("COVERED_JOURNAL_MISMATCH EVENT_ID"));
            }
            let mut verified = 0;
            let range = replay::visit(
                &mut db,
                STREAM,
                pin.admission,
                Some(pin),
                None,
                None,
                None,
                replay::Limits {
                    events: 128,
                    canonical_bytes: 32 << 20,
                    private_publisher: false,
                },
                |events| {
                    for event in events {
                        if event.stream_epoch != 1 || raw.get(verified) != Some(&event.to_json()) {
                            return Err(invalid("COVERED_JOURNAL_MISMATCH ENVELOPE"));
                        }
                        verified += 1;
                    }
                    Ok(())
                },
            )
            .map_err(|_| invalid("COVERED_JOURNAL_MISMATCH ROLLING_REPLAY"))?;
            if verified != raw.len() || range.anchor != pin.anchor {
                return Err(invalid("COVERED_JOURNAL_MISMATCH ANCHOR"));
            }
        }
        db.simple_query("COMMIT").map_err(|_| mismatch())?;
        Ok(reply)
    }

    pub(super) fn append(&mut self, head: &Json) -> Result<()> {
        let event = self.staged.take().ok_or_else(mismatch)?;
        let n = event.sequence;
        let expected = event.event_id;
        if head.uint_field::<u64>("through")? != n
            || object(head, "journal")?.str_field("event_id")? != expected.hex()
        {
            return Err(invalid("COVERED_JOURNAL_MISMATCH STAGED_EVENT"));
        }
        cut("BEFORE_APPEND", n);
        write_frame(
            &mut self.socket,
            &protocol::journal_append(STREAM, 1, &[event]),
        )
        .map_err(|_| mismatch())?;
        let reply = read_frame(&mut self.socket).map_err(|_| mismatch())?;
        let ack = protocol::journal_ack_from(&reply)?;
        if ack.session_id != self.session
            || ack.stream_id != STREAM
            || ack.epoch != 1
            || ack.received_prefix != n
            || ack.durable_prefix != n
            || ack.verified_digest != expected
        {
            return Err(invalid("COVERED_JOURNAL_MISMATCH ACK"));
        }
        cut("AFTER_ACK", n);
        let after = self.read_back(head, false)?;
        if object(&reply, "journal_prefix_anchor")? != object(&after, "journal_prefix_anchor")?
            || reply.str_field("history_generation")? != after.str_field("history_generation")?
        {
            return Err(invalid("COVERED_JOURNAL_MISMATCH ACK_ANCHOR"));
        }
        Ok(())
    }
}
