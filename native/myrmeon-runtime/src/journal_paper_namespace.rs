//! Bind PAPER client identifiers to the existing Journal owner. A stream
//! lease serializes replacements. The unique namespace key arbitrates two
//! different streams in the same database, even before their first orders.
use super::{pg, protocol, read_frame, write_frame, Digest, DomainEvent, EconError, Json, PgConnection, Result};
use myrmeon_core::event::DomainEventType;
use myrmeon_core::ids::{AccountId, ClientOrderId, LogicalRunId, VenueId};
use std::net::TcpStream;

pub(crate) const FIELD: &str = "paper_namespace_owner";
pub(crate) const VERSION: &str = "myrmeon-paper-namespace/1";

fn invalid() -> EconError {
    EconError::Conflict { what: "PAPER_CLIENT_NAMESPACE_UNVERIFIED" }
}

// A sender that skips the stream handshake must not create a second PAPER
// allocation history through a bare append. Other Journal producers keep
// their existing envelope checks.
pub(super) fn paper_admission(event: &DomainEvent) -> bool {
    let payload = &event.payload;
    let paper = |row: &Json| row.str_field("mode") == Ok("PAPER");
    match event.event_type {
        DomainEventType::ClientRangeReserved => paper(payload)
            || payload.get("slots").and_then(Json::as_array)
                .is_some_and(|slots| slots.iter().any(|s| s.get("activation").is_some())),
        DomainEventType::DecisionAccepted => payload.get("receipt").and_then(|r| r.get("order_refs"))
            .and_then(Json::as_array).is_some_and(|rows| rows.iter().any(paper)),
        DomainEventType::PersonalRequestChanged => payload.get("approved").is_some_and(paper),
        _ => false,
    }
}

pub(crate) fn claim_stream(stream: &mut TcpStream, welcome: &Json, id: &str) -> Result<()> {
    if welcome.bool_field("paper_stream_writer") != Ok(true)
        || welcome.str_field(FIELD) != Ok(VERSION) {
        return Err(EconError::Unsupported("PAPER writer session unavailable"));
    }
    let session = welcome.str_field("session")?;
    let request = protocol::message(protocol::JOURNAL_PAPER_WRITER)
        .set(FIELD, Json::str(VERSION))
        .set("stream_id", Json::str(id)).set("session", Json::str(session));
    let invalid = |_| EconError::Unsupported("PAPER writer session unavailable");
    write_frame(stream, &request).map_err(invalid)?;
    let reply = read_frame(stream).map_err(invalid)?;
    if reply.str_field("type") != Ok(protocol::JOURNAL_PAPER_WRITER)
        || reply.str_field(FIELD) != Ok(VERSION)
        || reply.str_field("stream_id") != Ok(id) || reply.str_field("session") != Ok(session) {
        return Err(EconError::Conflict { what: "PAPER writer reply mismatch" });
    }
    if !reply.bool_field("acquired")? {
        return Err(EconError::Conflict { what: "PAPER_STREAM_WRITER_PRESENT" });
    }
    Ok(())
}
pub(crate) struct Owner {
    stream: String,
    record: Json,
    key: Digest,
    owner: Digest,
    ranged: bool,
}

impl Owner {
    pub(crate) fn new(
        stream: &str, account: &str, venue: &str, namespace: &str, logical_run: &str,
        opening: Digest, ranged: bool,
    ) -> Result<Self> {
        AccountId::new(account)?;
        VenueId::new(venue)?;
        LogicalRunId::new(logical_run)?;
        // Empty legacy prefixes encoded IDs such as "-1". Do not rename them.
        ClientOrderId::new(namespace, 1)?;
        if opening == Digest::ZERO || (namespace.is_empty() && ranged) {
            return Err(invalid());
        }
        let scope = Json::object()
            .set("schema", Json::str(VERSION))
            .set("account", Json::str(account))
            .set("venue", Json::str(venue))
            .set("namespace", Json::str(namespace));
        let key = Digest::of_json(&scope);
        let record = scope
            .set("stream_id", Json::str(stream))
            .set("logical_run", Json::str(logical_run))
            .set("opening", Json::str(opening.hex()));
        let owner = Digest::of_json(&record);
        Ok(Self {
            stream: stream.to_owned(), key, owner, ranged,
            record: record.set("requires_range", Json::Bool(ranged)),
        })
    }

    pub(crate) fn native(mut self) -> Self {
        self.record = self.record.set("mode", Json::str("LIVE_CONTROLLED"));
        self.owner = Digest::of_json(&self.record);
        self
    }

    fn decode(stream: &str, value: &Json) -> Result<Self> {
        let parsed = Self::new(
            stream, value.str_field("account")?, value.str_field("venue")?,
            value.str_field("namespace")?, value.str_field("logical_run")?,
            Digest::parse_hex(value.str_field("opening")?)?, value.bool_field("requires_range")?,
        )?;
        let parsed = if value.str_field("mode") == Ok("LIVE_CONTROLLED") && parsed.ranged {
            parsed.native()
        } else { parsed };
        let parsed = parsed.register(Digest::parse_hex(value.str_field("registration")?)?)?;
        if parsed.record != *value { return Err(invalid()); }
        Ok(parsed)
    }

    pub(crate) fn pin(&self) -> Json {
        Json::str(self.owner.hex())
    }

    pub(crate) fn register(mut self, adoption: Digest) -> Result<Self> {
        if adoption == Digest::ZERO { return Err(invalid()); }
        self.record = self.record.set("registration", Json::str(adoption.hex()));
        Ok(self)
    }

    pub(crate) fn registered_with(&self, adoption: Digest) -> bool {
        self.record.str_field("registration") == Ok(adoption.hex().as_str())
    }

    fn request(&self, session: &str, existing: bool) -> Json {
        protocol::message(protocol::JOURNAL_PAPER_NAMESPACE)
            .set("session", Json::str(session))
            .set("existing", Json::Bool(existing))
            .set("owner", self.record.clone())
    }

    fn reply(request: &Json, acquired: bool) -> Json {
        protocol::message(protocol::JOURNAL_PAPER_NAMESPACE)
            .set("request_digest", Json::str(Digest::of_json(request).hex()))
            .set("acquired", Json::Bool(acquired))
    }

    pub(crate) fn claim(&self, socket: &mut TcpStream, welcome: &Json, existing: bool) -> Result<()> {
        let request = self.request(welcome.str_field("session")?, existing);
        write_frame(socket, &request).map_err(|_| invalid())?;
        let reply = read_frame(socket).map_err(|_| invalid())?;
        if reply == Self::reply(&request, false) {
            return Err(EconError::Conflict { what: "PAPER_CLIENT_NAMESPACE_CONFLICT" });
        }
        if reply != Self::reply(&request, true) { return Err(invalid()); }
        Ok(())
    }

    pub(super) fn accept(
        pg: &mut PgConnection, socket: &mut TcpStream, stream: &str, session: &str, request: &Json,
    ) -> Result<Self> {
        let owner = Self::decode(stream, request.get("owner").ok_or_else(invalid)?)?;
        let existing = request.bool_field("existing")?;
        if request != &owner.request(session, existing) { return Err(invalid()); }
        let acquired = owner.acquire(pg, existing)?;
        write_frame(socket, &Self::reply(request, acquired)).map_err(|_| invalid())?;
        if !acquired { return Err(invalid()); }
        Ok(owner)
    }

    fn acquire(&self, pg: &mut PgConnection, existing: bool) -> Result<bool> {
        let stream = pg::quote_literal(&self.stream);
        let key = pg::quote_literal(&self.key.hex());
        // Bind ownership to this exact local adoption. Recomputing the
        // account identity from a copied opening does not reproduce it.
        let registration = Digest::parse_hex(self.record.str_field("registration")?)?;
        let owner = pg::quote_literal(&Digest::of_json(&Json::array(vec![
            self.pin(), Json::str(registration.hex()),
        ])).hex());
        let target = format!("namespace_digest={key} AND stream_id={stream} AND owner_digest={owner}");
        let table = "myrmeon_journal.paper_namespace_owners";
        if !existing {
            // Never infer that an unknown earlier stream is a different account.
            // The last separator belongs to the suffix, including legacy "-1".
            // Do this once for adoption, never on append or ordinary reconnect.
            if self.legacy_collision(pg)? { return Ok(false); }
            let ranged = self.ranged;
            let sql = format!(
                "INSERT INTO {table}(namespace_digest,stream_id,owner_digest,requires_range) \
                 VALUES ({key},{stream},{owner},{ranged}) ON CONFLICT DO NOTHING RETURNING 1"
            );
            if one(pg, &sql)? { return Ok(true); }
            // The INSERT may have committed while its reply was lost. Only
            // the original adoption of exactly this scope can read it back.
            return one(pg, &format!(
                "SELECT 1 FROM {table} WHERE {target} AND requires_range={ranged}"
            ));
        }
        // No UPSERT on reconnect. An erased binding or a rollback to another
        // opening cannot be recreated by a Service presenting an old pin.
        let sql = format!("SELECT requires_range::int FROM {table} WHERE {target}");
        let rows = pg.simple_query(&sql).map_err(|_| invalid())?;
        let previous = match rows.as_slice() {
            [] => return Ok(false),
            [row] if row.len() == 1 => row[0].as_deref(),
            _ => return Err(invalid()),
        };
        match (previous, self.ranged) {
            (Some("1"), enabled) => Ok(enabled),
            (Some("0"), false) => Ok(true),
            (Some("0"), true) => one(pg, &format!(
                "UPDATE {table} SET requires_range=true WHERE {target} AND NOT requires_range RETURNING 1"
            )),
            _ => Err(invalid()),
        }
    }

    fn legacy_collision(&self, pg: &mut PgConnection) -> Result<bool> {
        let stream = pg::quote_literal(&self.stream);
        let ns = pg::quote_literal(self.record.str_field("namespace")?);
        let venue = pg::quote_literal(self.record.str_field("venue")?);
        let account = pg::quote_literal(self.record.str_field("account")?);
        // Old local install records have a venue but no account. Include the
        // earlier approval as its own source in case the installation was lost.
        // A completely recorded range needs no subsequent order to own its IDs.
        let mode = if self.record.get("mode").is_some() { "LIVE_CONTROLLED" } else { "PAPER" };
        let sql = format!(
            "SELECT 1 FROM myrmeon_journal.journal_events e
             WHERE e.stream_id <> {stream}
               AND e.event_type IN ('CLIENT_RANGE_RESERVED','DECISION_ACCEPTED','PERSONAL_REQUEST_CHANGED','ORDER_INSTALLED')
               AND NOT EXISTS (SELECT 1 FROM myrmeon_journal.paper_namespace_owners o
                               WHERE o.stream_id=e.stream_id)
               AND CASE WHEN e.event_type='CLIENT_RANGE_RESERVED' THEN
                    e.payload#>>'{{payload,mode}}'='{mode}'
                    AND e.payload#>>'{{payload,account}}'={account}
                    AND e.payload#>>'{{payload,venue}}'={venue}
                    AND e.payload#>>'{{payload,namespace}}'={ns}
               ELSE EXISTS (
                   SELECT 1 FROM jsonb_array_elements(CASE e.event_type
                       WHEN 'DECISION_ACCEPTED' THEN CASE
                         WHEN jsonb_typeof(e.payload#>'{{payload,receipt,order_refs}}')='array'
                         THEN e.payload#>'{{payload,receipt,order_refs}}' ELSE '[]'::jsonb END
                       WHEN 'PERSONAL_REQUEST_CHANGED' THEN jsonb_build_array(e.payload#>'{{payload,approved}}')
                       ELSE jsonb_build_array(e.payload->'payload') END) AS r(ref)
                   WHERE COALESCE(ref->>'mode','{mode}')='{mode}'
                     AND ref->>'venue'={venue}
                     AND substring(ref->>'client_order_id' FROM '^(.*)-[A-Za-z0-9]+$')={ns}
               ) END LIMIT 1"
        );
        one(pg, &sql)
    }

    // The stream claim and its origin must also describe the envelopes.
    // There is no database read or history traversal on this path.
    pub(super) fn covers(&self, event: &DomainEvent) -> bool {
        if self.record.str_field("logical_run") != Ok(event.logical_run.as_str()) { return false; }
        let p = &event.payload;
        let mode = self.record.str_field("mode").unwrap_or("PAPER");
        let order = |row: &Json| {
            row.get("venue") == self.record.get("venue")
                && row.get("mode").is_none_or(|v| v.as_str() == Some(mode))
                && row.str_field("client_order_id").is_ok_and(|client| {
                    client.rsplit_once('-').is_some_and(|(ns, suffix)| {
                        self.record.str_field("namespace") == Ok(ns) && !suffix.is_empty()
                    })
                })
        };
        match event.event_type {
            DomainEventType::ClientRangeReserved => self.ranged
                && p.str_field("mode") == Ok(mode)
                && p.get("opening_digest") == self.record.get("opening")
                && ["account", "venue", "namespace", "stream_id"].iter()
                    .all(|field| p.get(field) == self.record.get(field)),
            DomainEventType::OrderInstalled => order(p),
            DomainEventType::DecisionAccepted => p.get("receipt").and_then(|r| r.get("order_refs"))
                .and_then(Json::as_array).is_some_and(|rows| rows.iter().all(order)),
            DomainEventType::PersonalRequestChanged => p.get("approved").is_none_or(order),
            _ => true,
        }
    }
}

fn one(pg: &mut PgConnection, sql: &str) -> Result<bool> {
    let rows = pg.simple_query(sql).map_err(|_| invalid())?;
    match rows.as_slice() {
        [] => Ok(false),
        [row] if row.len() == 1 && row[0].as_deref() == Some("1") => Ok(true),
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b1_namespace_key_is_shared_only_within_the_exact_account_venue_prefix() {
        let identity = |stream: &str, account: &str, venue: &str, ns: &str| {
            Owner::new(stream, account, venue, ns, "run", Digest::of(b"opening"), false).unwrap()
        };
        let a = identity("domain:a", "one", "sim", "ab");
        let b = identity("domain:b", "one", "sim", "ab");
        assert_eq!(a.key, b.key);
        assert_ne!(a.pin(), b.pin());
        assert_ne!(a.key, identity("domain:b", "two", "sim", "ab").key);
        assert_ne!(a.key, identity("domain:b", "one", "sim2", "ab").key);
        for ns in ["ab1", "ab-1", "", "aB"] {
            assert_ne!(a.key, identity("domain:b", "one", "sim", ns).key);
        }
        assert!(Owner::decode("domain:a", &a.record).is_err());
        let bound = a.register(Digest::of(b"operation")).unwrap();
        assert!(Owner::decode("domain:b", &bound.record).is_err());
        let exact = Owner::decode("domain:a", &bound.record).unwrap();
        assert_eq!(bound.pin(), exact.pin());
        let request = exact.request("first-session", false);
        assert_ne!(Owner::reply(&request, true), Owner::reply(&exact.request("other-session", false), true));
        assert_ne!(Owner::reply(&request, true), Owner::reply(&exact.request("first-session", true), true));
    }
}
