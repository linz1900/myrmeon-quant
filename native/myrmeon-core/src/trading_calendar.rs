//! Pinned Replay/Paper calendar. UTC nanoseconds drive lookups. All market
//! boundaries are supplied in exchange-local minutes, independent of host time.
use crate::{Digest, EconError, Json, Result};

const MINUTE: i64 = 60_000_000_000;
const DAY: i64 = 1440 * MINUTE;

fn invalid(message: &'static str) -> EconError {
    EconError::InvalidInput(format!("trading calendar: {message}"))
}

fn rows<'a>(doc: &'a Json, key: &str) -> Result<&'a [Json]> {
    doc.get(key)
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("expected array"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayKind {
    Closed,
    Holiday,
    EarlyClose,
    Regular,
    Continuous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Closed,
    Pre,
    Regular,
    Post,
    Continuous,
    Halted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookState {
    Ineligible,
    Missing,
    BeforeOpen,
    Future,
    CurrentSession,
}

#[derive(Debug, Clone, Copy)]
pub struct Session<'a> {
    pub local_date: &'a str,
    pub offset_minutes: i64,
    pub kind: DayKind,
    pub phase: Phase,
    /// Earliest known scheduled boundary, offset change, notified halt or
    /// notified resume. The coverage end is a hard stop. Requery on notices.
    pub next_event_ns: i64,
    /// Expiry of a DAY order under this schedule, independent of any halt.
    pub day_expiry_ns: Option<i64>,
    as_of_ns: i64,
    eligible_since: Option<i64>,
}

impl Session<'_> {
    pub fn allows_trade(&self) -> bool {
        self.eligible_since.is_some()
    }

    /// Use the book's source timestamp. The caller still owns sequence,
    /// availability, age, generation and quality checks.
    pub fn book_state(&self, depth_ns: Option<i64>) -> BookState {
        match (self.eligible_since, depth_ns) {
            (None, _) => BookState::Ineligible,
            (_, None) => BookState::Missing,
            (_, Some(t)) if t > self.as_of_ns => BookState::Future,
            (Some(start), Some(t)) if t < start => BookState::BeforeOpen,
            _ => BookState::CurrentSession,
        }
    }

    pub fn require_depth(&self, depth_ns: i64) -> Result<()> {
        if self.book_state(Some(depth_ns)) != BookState::CurrentSession {
            return Err(invalid("expected depth from the current eligible session"));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Offset {
    from: i64,
    until: i64,
    minutes: i64,
}

#[derive(Debug)]
struct Day {
    date: String,
    kind: DayKind,
    start: i64,
    book_from: i64,
    delivery: Option<i64>,
    pre: i64,
    open: i64,
    close: i64,
    post: i64,
    end: i64,
}

#[derive(Debug)]
struct Halt {
    known: i64,
    start: i64,
    resume_known: i64,
    end: i64,
}

#[derive(Debug)]
pub struct TradingCalendar {
    digest: Digest,
    known_ns: i64,
    allow_pre: bool,
    allow_post: bool,
    offsets: Vec<Offset>,
    days: Vec<Day>,
    deliveries: Vec<i64>,
    halts: Vec<Halt>,
}

impl TradingCalendar {
    pub fn read(doc: &Json, pin: Digest) -> Result<Self> {
        doc.config_fields(
            "calendar",
            &[
                "schema",
                "id",
                "revision",
                "known_ns",
                "zone",
                "offset_source",
                "offsets",
                "days",
                "allow_pre",
                "allow_post",
                "halts",
            ],
        )?;
        if doc.str_field("schema")? != "myrmeon-trading-calendar/1" || Digest::of_json(doc) != pin {
            return Err(invalid("schema or pin mismatch"));
        }
        for key in ["id", "revision", "zone", "offset_source"] {
            if doc.str_field(key)?.trim().is_empty() {
                return Err(invalid("missing identity or version"));
            }
        }
        let mut calendar = Self {
            digest: pin,
            known_ns: doc.int_field("known_ns")?,
            allow_pre: doc.bool_field("allow_pre")?,
            allow_post: doc.bool_field("allow_post")?,
            offsets: read_offsets(rows(doc, "offsets")?)?,
            days: Vec::new(),
            deliveries: Vec::new(),
            halts: Vec::new(),
        };
        for row in rows(doc, "days")? {
            calendar.add_day(row)?;
        }
        let first = calendar.days.first().ok_or_else(|| invalid("no dates"))?;
        let end = calendar.days.last().unwrap().end;
        if first.start != calendar.offsets[0].from
            || end != calendar.offsets.last().unwrap().until
            || !(0..end).contains(&calendar.known_ns)
        {
            return Err(invalid("dates and offsets must cover the same range"));
        }
        for row in rows(doc, "halts")? {
            row.config_fields(
                "halt",
                &["known_ns", "halt_ns", "resume_known_ns", "resume_ns"],
            )?;
            let halt = Halt {
                known: row.int_field("known_ns")?,
                start: row.int_field("halt_ns")?,
                resume_known: row.int_field("resume_known_ns")?,
                end: row.int_field("resume_ns")?,
            };
            let earliest = calendar.halts.last().map_or(calendar.known_ns, |h| h.end);
            if !(earliest..=halt.start).contains(&halt.known)
                || !(halt.start..=halt.end).contains(&halt.resume_known)
                || halt.start >= halt.end
                || halt.start < first.start
                || halt.end > end
            {
                return Err(invalid("out-of-order, late or uncovered halt notice"));
            }
            calendar.halts.push(halt);
        }
        Ok(calendar)
    }

    fn add_day(&mut self, row: &Json) -> Result<()> {
        let date = row.str_field("date")?;
        let local = midnight(date)?;
        let start = resolve(&self.offsets, local)?;
        let end = resolve(
            &self.offsets,
            local
                .checked_add(DAY)
                .ok_or_else(|| invalid("date overflow"))?,
        )?;
        if self.days.last().is_some_and(|day| day.end != start) || start >= end {
            return Err(invalid("dates must be contiguous and ordered"));
        }
        let kind = match row.str_field("kind")? {
            "regular" => DayKind::Regular,
            "early_close" => DayKind::EarlyClose,
            "continuous" => DayKind::Continuous,
            "holiday" => DayKind::Holiday,
            "closed" => DayKind::Closed,
            _ => return Err(invalid("unknown schedule")),
        };
        let minute = |m: i64| -> Result<i64> {
            if !(0..=1440).contains(&m) {
                return Err(invalid("local minute out of range"));
            }
            resolve(&self.offsets, local + m * MINUTE)
        };
        let (pre, open, close, post) = if matches!(kind, DayKind::Regular | DayKind::EarlyClose) {
            row.config_fields(
                "session",
                &["date", "kind", "pre", "open", "close", "post", "delivery"],
            )?;
            let (p, o, c, a) = (
                row.int_field("pre")?,
                row.int_field("open")?,
                row.int_field("close")?,
                row.int_field("post")?,
            );
            if p > o || o >= c || c > a {
                return Err(invalid("invalid local session order"));
            }
            (minute(p)?, minute(o)?, minute(c)?, minute(a)?)
        } else {
            row.config_fields("date", &["date", "kind", "delivery"])?;
            if kind == DayKind::Continuous {
                (start, start, end, end)
            } else {
                (end, end, end, end)
            }
        };
        if !(start <= pre && pre <= open && open <= close && close <= post && post <= end) {
            return Err(invalid("invalid UTC session order"));
        }
        let delivery = match row.get("delivery") {
            Some(Json::Null) => None,
            Some(Json::Int(m)) if *m < 1440 => Some(minute(*m)?),
            _ => return Err(invalid("explicit delivery minute or null required")),
        };
        if let Some(t) = delivery {
            self.deliveries.push(t);
        }
        // A date change does not itself close a continuous market.
        let book_from = match self.days.last() {
            Some(prev) if kind == DayKind::Continuous && prev.kind == kind => prev.book_from,
            _ if self.allow_pre => pre,
            _ => open,
        };
        self.days.push(Day {
            date: date.into(),
            kind,
            start,
            book_from,
            delivery,
            pre,
            open,
            close,
            post,
            end,
        });
        Ok(())
    }

    pub fn digest(&self) -> Digest {
        self.digest
    }

    pub fn at(&self, ns: i64) -> Result<Session<'_>> {
        let day = self
            .days
            .get(self.days.partition_point(|d| d.end <= ns))
            .filter(|d| ns >= d.start && ns >= self.known_ns)
            .ok_or_else(|| invalid("date outside known coverage"))?;
        let offset = &self.offsets[self.offsets.partition_point(|o| o.until <= ns)];
        let (phase, allowed, boundary) = if ns < day.pre {
            (Phase::Closed, false, day.pre)
        } else if ns < day.open {
            (Phase::Pre, self.allow_pre, day.open)
        } else if ns < day.close {
            let phase = if day.kind == DayKind::Continuous {
                Phase::Continuous
            } else {
                Phase::Regular
            };
            (phase, true, day.close)
        } else if ns < day.post {
            (Phase::Post, self.allow_post, day.post)
        } else {
            (Phase::Closed, false, day.end)
        };
        let mut session = Session {
            local_date: &day.date,
            offset_minutes: offset.minutes,
            kind: day.kind,
            phase,
            next_event_ns: boundary
                .min(offset.until)
                .min(day.delivery.filter(|t| *t > ns).unwrap_or(day.end)),
            day_expiry_ns: (day.open < day.close).then_some(if self.allow_post {
                day.post
            } else {
                day.close
            }),
            as_of_ns: ns,
            eligible_since: allowed.then_some(self.known_ns.max(day.book_from)),
        };
        let completed = self.halts.partition_point(|halt| halt.end <= ns);
        if completed > 0 {
            session.eligible_since = session
                .eligible_since
                .map(|t| t.max(self.halts[completed - 1].end));
        }
        if let Some(h) = self.halts.get(completed).filter(|h| h.known <= ns) {
            if ns < h.start {
                session.next_event_ns = session.next_event_ns.min(h.start);
            } else {
                session.phase = Phase::Halted;
                session.eligible_since = None;
                if h.resume_known <= ns {
                    session.next_event_ns = session.next_event_ns.min(h.end);
                }
            }
        }
        Ok(session)
    }

    /// Count configured delivery dates strictly after the exchange-local
    /// trade date. Zero means immediate, even on a non-delivery date.
    pub fn delivery_ns(&self, trade_ns: i64, business_days: u32) -> Result<i64> {
        if !self.at(trade_ns)?.allows_trade() {
            return Err(invalid("trading prohibited"));
        }
        if business_days == 0 {
            return Ok(trade_ns);
        }
        let day = &self.days[self.days.partition_point(|d| d.end <= trade_ns)];
        let next = self.deliveries.partition_point(|t| *t < day.end);
        self.deliveries[next..]
            .get((business_days - 1) as usize)
            .copied()
            .ok_or_else(|| invalid("delivery date beyond coverage"))
    }
}

fn read_offsets(rows: &[Json]) -> Result<Vec<Offset>> {
    let mut offsets: Vec<Offset> = Vec::new();
    for row in rows {
        row.config_fields("offset", &["from_ns", "until_ns", "minutes"])?;
        let offset = Offset {
            from: row.int_field("from_ns")?,
            until: row.int_field("until_ns")?,
            minutes: row.int_field("minutes")?,
        };
        if offset.from < 0
            || offset.until <= offset.from
            || !(-1439..=1439).contains(&offset.minutes)
        {
            return Err(invalid("invalid offset interval"));
        }
        if let Some(prev) = offsets.last() {
            let local_day = |minutes: i64| {
                (offset.from as i128 + (minutes * MINUTE) as i128).div_euclid(DAY as i128)
            };
            if prev.until != offset.from || local_day(prev.minutes) != local_day(offset.minutes) {
                return Err(invalid("offset gap, overlap or date jump"));
            }
        }
        offsets.push(offset);
    }
    if offsets.is_empty() {
        return Err(invalid("missing UTC offsets"));
    }
    Ok(offsets)
}

// Convert only at load time. Neither fold of a repeated boundary is implicit.
// The final midnight is the exclusive upper bound, never an eligible instant.
fn resolve(offsets: &[Offset], local: i64) -> Result<i64> {
    let mut resolved = None;
    let first = offsets.partition_point(|o| o.until < local - DAY);
    for offset in &offsets[first..] {
        if offset.from > local.saturating_add(DAY) {
            break;
        }
        let Some(utc) = local.checked_sub(offset.minutes * MINUTE) else {
            continue;
        };
        if utc >= offset.from
            && (utc < offset.until || (utc == offset.until && utc == offsets.last().unwrap().until))
        {
            if resolved.replace(utc).is_some() {
                return Err(invalid("ambiguous local boundary"));
            }
        }
    }
    resolved.ok_or_else(|| invalid("uncovered or nonexistent local boundary"))
}

// Gregorian exchange dates in the nonnegative Unix nanosecond range.
fn midnight(date: &str) -> Result<i64> {
    let bad = || invalid("invalid exchange date");
    if date.len() != 10
        || !date.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return Err(bad());
    }
    let year = date[..4].parse::<i64>().map_err(|_| bad())?;
    let month = date[5..7].parse::<usize>().map_err(|_| bad())?;
    let day = date[8..].parse::<i64>().map_err(|_| bad())?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let lengths = [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if year < 1970 || !(1..=12).contains(&month) || !(1..=lengths[month - 1]).contains(&day) {
        return Err(bad());
    }
    let leaps = |y: i64| y / 4 - y / 100 + y / 400;
    let days = (year - 1970) * 365 + leaps(year - 1) - leaps(1969)
        + lengths[..month - 1].iter().sum::<i64>()
        + day
        - 1;
    days.checked_mul(DAY).ok_or_else(bad)
}
