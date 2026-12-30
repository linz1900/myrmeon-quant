use myrmeon_core::trading_calendar::{BookState, DayKind, Phase, TradingCalendar};
use myrmeon_core::{Digest, Json};

const SPRING: &str = include_str!("fixtures/trading-calendar.json");
const HOUR: i64 = 3_600_000_000_000;
const BUY: i64 = 1_772_809_200_000_000_000;
const CLOSE: i64 = 1_772_820_000_000_000_000;
const SPRING_SHIFT: i64 = 1_772_953_200_000_000_000;
const DELIVERY: i64 = 1_773_147_600_000_000_000;
const OPEN: i64 = 1_773_149_400_000_000_000;
const HALT: i64 = 1_773_153_000_000_000_000;
const RESUME: i64 = 1_773_154_800_000_000_000;
const AUTUMN_SHIFT: i64 = 1_793_512_800_000_000_000;

fn read(text: &str) -> myrmeon_core::Result<TradingCalendar> {
    let doc = Json::parse(text)?;
    TradingCalendar::read(&doc, Digest::of_json(&doc))
}

#[test]
fn early_close_holiday_and_offset_change_count_local_delivery_dates() {
    let cal = read(SPRING).unwrap();
    let s = cal.at(BUY).unwrap();
    assert_eq!(s.local_date, "2026-03-06");
    assert_eq!(s.kind, DayKind::EarlyClose);
    assert_eq!(s.phase, Phase::Regular);
    assert_eq!(s.next_event_ns, CLOSE);
    assert_eq!(s.day_expiry_ns, Some(CLOSE));
    assert_eq!(cal.delivery_ns(CLOSE - 1, 0).unwrap(), CLOSE - 1);
    assert!(cal.delivery_ns(CLOSE, 0).is_err());
    assert_eq!(
        cal.at(SPRING_SHIFT - 1).unwrap().next_event_ns,
        SPRING_SHIFT
    );
    assert_eq!(cal.at(SPRING_SHIFT - 1).unwrap().offset_minutes, -300);
    assert_eq!(cal.at(SPRING_SHIFT).unwrap().offset_minutes, -240);
    let holiday = cal.at(DELIVERY - 10 * HOUR).unwrap();
    // UTC Tuesday, still Monday in the exchange's local clock.
    assert_eq!(holiday.local_date, "2026-03-09");
    assert_eq!(holiday.kind, DayKind::Holiday);
    assert_eq!(holiday.phase, Phase::Closed);
    assert_eq!(holiday.book_state(None), BookState::Ineligible);
    assert_eq!(holiday.day_expiry_ns, None);
    assert_eq!(cal.delivery_ns(BUY, 1).unwrap(), DELIVERY);
    assert_eq!(cal.delivery_ns(BUY, 2).unwrap(), DELIVERY + 24 * HOUR);
    assert_eq!(cal.delivery_ns(OPEN, 1).unwrap(), DELIVERY + 24 * HOUR);
    assert!(cal.delivery_ns(BUY, 3).is_err());
    assert!(cal.delivery_ns(BUY, u32::MAX).is_err());
    assert_eq!(cal.at(DELIVERY - 1).unwrap().next_event_ns, DELIVERY);
    assert_eq!(cal.at(DELIVERY).unwrap().next_event_ns, OPEN);
}

#[test]
fn extended_hours_are_explicit_and_new_open_needs_a_new_book() {
    let cal = read(SPRING).unwrap();
    let end = OPEN + 13 * HOUR / 2;
    assert_eq!(cal.at(OPEN - 1).unwrap().phase, Phase::Pre);
    assert_eq!(cal.at(end).unwrap().phase, Phase::Post);
    assert!(cal.delivery_ns(OPEN - 1, 1).is_err());
    assert!(cal.delivery_ns(end, 1).is_err());
    let session = cal.at(OPEN).unwrap();
    assert_eq!(session.book_state(None), BookState::Missing);
    assert_eq!(session.book_state(Some(BUY)), BookState::BeforeOpen);
    assert_eq!(session.book_state(Some(OPEN + 1)), BookState::Future);
    assert!(session.require_depth(OPEN - 1).is_err());
    session.require_depth(OPEN).unwrap();
    let extended = read(&SPRING.replace("false", "true")).unwrap();
    assert_eq!(
        extended.delivery_ns(OPEN - 1, 1).unwrap(),
        DELIVERY + 24 * HOUR
    );
    assert_eq!(extended.delivery_ns(end, 0).unwrap(), end);
    assert_eq!(extended.at(end).unwrap().day_expiry_ns, Some(end + HOUR));
    assert_eq!(extended.at(end + HOUR).unwrap().phase, Phase::Closed);
}

#[test]
fn halted_book_cannot_cross_resume_and_notices_are_not_visible_early() {
    let cal = read(SPRING).unwrap();
    let announced = HALT - HOUR / 6;
    let notified = RESUME - HOUR / 12;
    let close = OPEN + 13 * HOUR / 2;
    assert_eq!(cal.at(announced - 1).unwrap().next_event_ns, close);
    assert_eq!(cal.at(announced).unwrap().next_event_ns, HALT);
    assert!(cal.at(HALT - 1).unwrap().allows_trade());
    assert_eq!(cal.at(HALT).unwrap().phase, Phase::Halted);
    assert_eq!(cal.at(notified - 1).unwrap().next_event_ns, close);
    assert_eq!(cal.at(notified).unwrap().next_event_ns, RESUME);
    assert!(cal.delivery_ns(RESUME - 1, 0).is_err());
    assert!(cal.delivery_ns(HALT, 1).is_err());
    let session = cal.at(RESUME).unwrap();
    assert!(session.require_depth(HALT - 1).is_err());
    assert!(session.require_depth(RESUME - 1).is_err());
    session.require_depth(RESUME).unwrap();
}

const AUTUMN: &str = r#"{
    "schema":"myrmeon-trading-calendar/1","id":"synthetic-round-clock",
    "revision":"fall-1","known_ns":0,"zone":"Synthetic/Eastern","offset_source":"local/1",
    "allow_pre":false,"allow_post":false,"halts":[],
    "offsets":[
        {"from_ns":1793419200000000000,"until_ns":1793512800000000000,"minutes":-240},
        {"from_ns":1793512800000000000,"until_ns":1793682000000000000,"minutes":-300}
    ],
    "days":[
        {"date":"2026-10-31","kind":"continuous","delivery":null},
        {"date":"2026-11-01","kind":"continuous","delivery":180},
        {"date":"2026-11-02","kind":"continuous","delivery":0}
    ]
}"#;

#[test]
fn continuous_trading_spans_local_midnight_and_both_instances_of_a_repeated_hour() {
    let cal = read(AUTUMN).unwrap();
    let previous = AUTUMN_SHIFT - 3 * HOUR;
    let first = cal.at(AUTUMN_SHIFT - HOUR / 2).unwrap();
    let second = cal.at(AUTUMN_SHIFT + HOUR / 2).unwrap();
    assert_eq!(first.phase, Phase::Continuous);
    assert_eq!(first.local_date, second.local_date);
    assert_eq!((first.offset_minutes, second.offset_minutes), (-240, -300));
    assert_eq!(first.next_event_ns, AUTUMN_SHIFT);
    assert_eq!(second.next_event_ns, AUTUMN_SHIFT + 2 * HOUR);
    second.require_depth(previous).unwrap();
    assert_eq!(
        cal.delivery_ns(previous, 1).unwrap(),
        AUTUMN_SHIFT + 2 * HOUR
    );
    assert_eq!(
        cal.delivery_ns(AUTUMN_SHIFT, 1).unwrap(),
        AUTUMN_SHIFT + 23 * HOUR
    );
    assert!(read(&AUTUMN.replace("180}", "90}")).is_err());
    let gap = SPRING.replace(
        "03-08\", \"kind\": \"closed\", \"delivery\": null",
        "03-08\", \"kind\": \"closed\", \"delivery\": 150",
    );
    assert!(read(&gap).is_err());
}

#[test]
fn pin_known_time_and_coverage_are_mandatory() {
    let doc = Json::parse(SPRING).unwrap();
    let pin = Digest::of_json(&doc);
    let cal = TradingCalendar::read(&doc, pin).unwrap();
    assert_eq!(cal.digest(), pin);
    assert!(
        TradingCalendar::read(&doc.clone().set("revision", Json::str("revised")), pin).is_err()
    );
    assert!(TradingCalendar::read(&doc, Digest::ZERO).is_err());
    let delayed = doc.set("known_ns", Json::int(BUY));
    let revised = TradingCalendar::read(&delayed, Digest::of_json(&delayed)).unwrap();
    assert!(revised.at(BUY - 1).is_err());
    assert!(revised.at(BUY).unwrap().require_depth(BUY - 1).is_err());
    for ns in [
        i64::MIN,
        1_772_773_199_999_999_999,
        1_773_288_000_000_000_000,
        i64::MAX,
    ] {
        assert!(cal.at(ns).is_err());
    }
}

#[test]
fn reject_incomplete_conflicting_or_late_rules_even_when_repinned() {
    for (before, after) in [
        ("synthetic-offsets/1", " "),
        ("2026-03-07", "2026-03-08"),
        ("2026-03-08", "2026-02-29"),
        ("1772953200000000000", "1772953200000000001"),
        ("1773152400000000000", "1773153000000000001"),
        ("1773154500000000000", "1773154800000000001"),
        ("1773288000000000000", "1773287999999999999"),
        ("\"pre\": 480", "\"pre\": 600"),
        ("\"delivery\": null", "\"unknown\": null"),
        ("\"delivery\": 540", "\"delivery\": 1440"),
        ("early_close", "unknown"),
        ("2026-03-06", "9999-12-31"),
    ] {
        let bad = SPRING.replacen(before, after, 1);
        assert!(read(&bad).is_err(), "{before}");
    }
}
