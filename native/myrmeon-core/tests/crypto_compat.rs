//! The clean-install identity contract covers canonical JSON digests, event IDs,
//! logical order IDs and durable state digests. SHA-256, HMAC and PBKDF2 known
//! answers independently check the cryptographic primitives.
//!
//! This test therefore:
//!
//! 1. Defines the representative inputs (FIPS-180 SHA-256 messages, RFC 4231 HMAC
//!    messages, PBKDF2 inputs, canonical JSON documents, identity records and a real
//!    economic-kernel journal) once, deterministically.
//! 2. Captures every output as `name -> lowercase hex` into the frozen fixture
//!    `evidence/crypto/canonical-digest-fixture.json`.
//! 3. Regenerates all values from the current implementation and requires the fixture
//!    bytes to be identical, so any one-bit change in any public crypto function or in
//!    a canonical identity encoding fails this test.
//! 4. Separately pins the published FIPS-180/RFC 4231 known answers so a wrong-but-
//!    consistent fixture could not hide a primitive regression.
//!
//! `capture_current_fixture` (ignored by default) regenerates the fixture file for
//! evidence runs: `cargo test -p myrmeon-core --test crypto_compat -- --ignored`.

mod common;

use myrmeon_core::component::{CalculationPlan, ComponentInstance, InputBinding, InputSource};
use myrmeon_core::core::{cut_ref, EconomicCore};
use myrmeon_core::event::{ExactCutRef, Level, MarketCut, VenueReportKind};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, ActionIndex, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId,
    LogicalOrderId, LogicalRunId, Mode, NativeFillKey, Product, ScopeId, SendAttemptId, Side,
    StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::{digest_json, Json};
use myrmeon_core::replay::ReplaySourceManifest;
use myrmeon_core::sha256::{
    constant_time_eq, hex, hmac_sha256, pbkdf2_sha256, sha256, Digest32, Sha256,
};
use myrmeon_core::strategy::{Program, StrategyManifest, WorkerState};
use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
use common::{
    asset, fill_report, make_proposal, run_report, spot_core, strategy, transport_start,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const INSTRUMENT: &str = "BTCUSDT";
const FIXED_NS: i64 = 1_700_000_000_000_000_000;

const FIXTURE_REL: &str = "../../evidence/crypto/canonical-digest-fixture.json";
const CAPTURE_REL: &str = "../../evidence/crypto/current-digest-fixture.json";

fn evidence_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// Deterministic non-trivial byte pattern (never all zeros / never all equal).
fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| ((index as u64).wrapping_mul(37).wrapping_add(11) & 0xff) as u8)
        .collect()
}

fn record(out: &mut BTreeMap<String, String>, name: &str, digest: &[u8]) {
    let previous = out.insert(name.to_string(), hex(digest));
    assert!(previous.is_none(), "duplicate fixture entry {name}");
}

// ---------------------------------------------------------------------------
// SHA-256: FIPS-180 messages, block-boundary lengths and streaming chunkings.
// ---------------------------------------------------------------------------

fn sha256_entries(out: &mut BTreeMap<String, String>) {
    let fips: [(&str, &[u8]); 3] = [
        ("fips-180/empty", b""),
        ("fips-180/abc", b"abc"),
        (
            "fips-180/448-bit",
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
        ),
    ];
    for (name, message) in fips {
        record(out, &format!("sha256/{name}"), &sha256(message));
    }
    record(out, "sha256/fips-180/million-a", &sha256(&vec![b'a'; 1_000_000]));

    // UTF-8 identity text (non-ASCII bytes must be hashed verbatim).
    record(
        out,
        "sha256/utf8/identity-text",
        &sha256("MYRMEON-C-PROD V2.1 \u{7edf}\u{4e00}\u{8d26}\u{672c} / id \u{2713}".as_bytes()),
    );
    // CR/LF handling must stay byte-exact (Windows tooling writes CRLF).
    record(out, "sha256/crlf/ascii", &sha256(b"line1\r\nline2\rline3\n"));

    // Every padding path: 55/56 and 63/64/65 are the critical boundaries.
    let lengths = [
        0usize, 1, 2, 3, 31, 32, 54, 55, 56, 57, 62, 63, 64, 65, 100, 119, 120, 127, 128, 129, 130,
        191, 192, 193, 255, 256, 257, 511, 512, 513, 1000, 4096, 65536,
    ];
    for len in lengths {
        let data = pattern(len);
        record(
            out,
            &format!("sha256/pattern/len-{len:05}"),
            &sha256(&data),
        );
    }

    // Streaming must agree with one-shot at block boundaries (backtest digest path).
    let data = pattern(10_000);
    for chunk in [1usize, 2, 3, 7, 31, 32, 63, 64, 65, 127, 128, 1000] {
        let mut hasher = Sha256::new();
        for part in data.chunks(chunk) {
            hasher.update(part);
        }
        record(
            out,
            &format!("sha256/stream/10000/chunk-{chunk:04}"),
            &hasher.finalize(),
        );
    }

    // The exact streaming shape used by `myrmeon-runtime backtest`: hash each canonical
    // market-cut digest in order, then finalize.
    let timeline = TimelineId::new("tl-r08").expect("timeline");
    let mut chain = Sha256::new();
    for sequence in 1..=64u64 {
        let cut = cut_ref("binance-spot-BTCUSDT", sequence, &timeline).expect("cut ref");
        chain.update(cut.digest().as_bytes());
    }
    record(out, "sha256/stream/cut-ref-chain-64", &chain.finalize());
}

// ---------------------------------------------------------------------------
// HMAC-SHA-256: RFC 4231 cases plus long-key / long-message edges.
// ---------------------------------------------------------------------------

fn hmac_entries(out: &mut BTreeMap<String, String>) {
    // RFC 4231 test cases 1-7. Cases 5/6/7 are the truncation / long-key cases.
    let rfc: Vec<(&str, Vec<u8>, Vec<u8>)> = vec![
        ("rfc4231/1", vec![0x0b; 20], b"Hi There".to_vec()),
        (
            "rfc4231/2",
            b"Jefe".to_vec(),
            b"what do ya want for nothing?".to_vec(),
        ),
        ("rfc4231/3", vec![0xaa; 20], vec![0xdd; 50]),
        ("rfc4231/4", (1u8..=25).collect(), vec![0xcd; 50]),
        (
            "rfc4231/5",
            vec![0x0c; 20],
            b"Test With Truncation".to_vec(),
        ),
        (
            "rfc4231/6",
            vec![0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First".to_vec(),
        ),
        (
            "rfc4231/7",
            vec![0xaa; 131],
            b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.".to_vec(),
        ),
    ];
    for (name, key, message) in rfc {
        record(out, &format!("hmac/{name}"), &hmac_sha256(&key, &message));
    }

    // Key length edges around the 64-byte block size (keys longer than the block get
    // hashed first; exactly-64 must not be hashed).
    let message = b"myrmeon-r08 hmac edge message";
    for key_len in [0usize, 1, 20, 63, 64, 65, 80, 131, 200] {
        let key = pattern(key_len);
        record(
            out,
            &format!("hmac/key-len-{key_len:03}"),
            &hmac_sha256(&key, message),
        );
    }
    // Message length edges.
    let key = b"myrmeon-r08-key";
    for message_len in [0usize, 1, 20, 55, 56, 63, 64, 65, 127, 128, 129, 1000, 4096] {
        let message = pattern(message_len);
        record(
            out,
            &format!("hmac/msg-len-{message_len:04}"),
            &hmac_sha256(key, &message),
        );
    }
    record(out, "hmac/empty-both", &hmac_sha256(b"", b""));
    record(
        out,
        "hmac/utf8",
        &hmac_sha256(
            "\u{5bc6}\u{94a5}/\u{8eab}\u{4efd}".as_bytes(),
            "\u{7edf}\u{4e00}\u{8d26}\u{672c} v2.1".as_bytes(),
        ),
    );
    let binary_key: Vec<u8> = (0u8..=255).collect();
    let binary_message: Vec<u8> = (0u8..=255).rev().collect();
    record(
        out,
        "hmac/binary-256",
        &hmac_sha256(&binary_key, &binary_message),
    );
}

// ---------------------------------------------------------------------------
// PBKDF2-HMAC-SHA-256: standard vectors and iteration/password/salt edges.
// ---------------------------------------------------------------------------

fn pbkdf2_entries(out: &mut BTreeMap<String, String>) {
    // (label, password, salt, iterations). The public function emits one 32-byte block
    // and clamps `iterations` to at least 1, which is part of the frozen contract.
    let cases: Vec<(&str, Vec<u8>, Vec<u8>, u32)> = vec![
        ("password-salt-1", b"password".to_vec(), b"salt".to_vec(), 1),
        ("password-salt-2", b"password".to_vec(), b"salt".to_vec(), 2),
        ("password-salt-3", b"password".to_vec(), b"salt".to_vec(), 3),
        ("password-salt-10", b"password".to_vec(), b"salt".to_vec(), 10),
        ("password-salt-100", b"password".to_vec(), b"salt".to_vec(), 100),
        (
            "password-salt-1000",
            b"password".to_vec(),
            b"salt".to_vec(),
            1000,
        ),
        (
            "password-salt-4096",
            b"password".to_vec(),
            b"salt".to_vec(),
            4096,
        ),
        ("passwd-salt-1", b"passwd".to_vec(), b"salt".to_vec(), 1),
        ("passwd-salt-4096", b"passwd".to_vec(), b"salt".to_vec(), 4096),
        (
            "long-password-salt-4096",
            b"passwordPASSWORDpassword".to_vec(),
            b"saltSALTsaltSALTsaltSALTsaltSALTsalt".to_vec(),
            4096,
        ),
        // iterations = 0 must behave exactly like 1 (legacy clamp).
        ("password-salt-0-clamped", b"password".to_vec(), b"salt".to_vec(), 0),
        ("empty-password", Vec::new(), b"salt".to_vec(), 2),
        ("empty-salt", b"password".to_vec(), Vec::new(), 2),
        ("empty-both", Vec::new(), Vec::new(), 1),
        (
            "long-key-material",
            pattern(100),
            pattern(100),
            2,
        ),
        (
            "utf8",
            "p\u{e4}ssw\u{f6}rd".as_bytes().to_vec(),
            "s\u{e4}lt/\u{8eab}\u{4efd}".as_bytes().to_vec(),
            3,
        ),
        (
            "binary-salt",
            b"binary password".to_vec(),
            (0u8..=255).collect(),
            1,
        ),
    ];
    for (label, password, salt, iterations) in cases {
        record(
            out,
            &format!("pbkdf2/{label}"),
            &pbkdf2_sha256(&password, &salt, iterations),
        );
    }
    // The clamp equivalence is a behavioural contract, not only a fixture value.
    assert_eq!(
        pbkdf2_sha256(b"clamp-check", b"salt", 0),
        pbkdf2_sha256(b"clamp-check", b"salt", 1)
    );
}

// ---------------------------------------------------------------------------
// Canonical JSON documents used by identity digests (`digest_json`).
// ---------------------------------------------------------------------------

const JSON_DOCS: &[(&str, &str)] = &[
    (
        "unsorted-keys",
        r#"{"z":1,"a":2,"m":[true,false,null],"nested":{"b":"x","a":"y"},"negative":-7}"#,
    ),
    (
        "string-escapes",
        r#"{"s":"line\nbreak\ttab\"quote\\slash\u0001\u001f","empty":"","nul":"\u0000"}"#,
    ),
    (
        "unicode",
        r#"{"cn":"\u4e2d\u6587","latin":"caf\u00e9","emoji":"\ud83d\ude00","mixed":"a\u4e2db"}"#,
    ),
    (
        "integers",
        r#"{"min":-9223372036854775808,"max":9223372036854775807,"zero":0,"neg":-1}"#,
    ),
    (
        "empty-containers",
        r#"{"object":{},"array":[],"nested":[[[[]]]]}"#,
    ),
    (
        "deep-nesting",
        r#"{"a":{"b":{"c":{"d":{"e":{"f":{"g":{"h":{"i":{"j":{"k":1}}}}}}}}}}}"#,
    ),
    (
        "proposal-payload-shape",
        r#"{"schema":"myrmeon-decision-proposal/1","strategy_instance":"s1","actions":[{"kind":"PLACE_IOC","venue":"sim","instrument":"BTCUSDT","product":"SPOT","side":"BUY","price":"100.00000000","qty":"2.00000000"}]}"#,
    ),
    (
        "journal-record-shape",
        r#"{"schema":"myrmeon-journal/1","sequence":42,"event_id":"0000000000000000000000000000000000000000000000000000000000000000","payload_digest":"1111111111111111111111111111111111111111111111111111111111111111"}"#,
    ),
];

fn canonical_json_entries(out: &mut BTreeMap<String, String>) {
    for (name, document) in JSON_DOCS {
        let value = Json::parse(document).expect("fixture JSON must parse");
        // Identity digests hash the canonical encoding, never the source text.
        record(out, &format!("json/{name}"), &digest_json(&value));
        // Canonical encoding must not depend on the escape spelling in the source.
        let reparsed = Json::parse(&value.canonical_string()).expect("canonical JSON reparses");
        assert_eq!(reparsed.canonical_bytes(), value.canonical_bytes());
    }
    // Literal UTF-8 and \u escapes must canonicalize to the same bytes and digest.
    let literal = Json::parse("{\"text\":\"\u{4e2d}\u{6587}/\u{e9}\"}").expect("literal utf8");
    let escaped = Json::parse(r#"{"text":"\u4e2d\u6587/\u00e9"}"#).expect("escaped utf8");
    assert_eq!(literal.canonical_bytes(), escaped.canonical_bytes());
    assert_eq!(digest_json(&literal), digest_json(&escaped));
}

// ---------------------------------------------------------------------------
// Identity records: canonical JSON documents and the digests persisted in journals.
// ---------------------------------------------------------------------------

fn identity_entries(out: &mut BTreeMap<String, String>) {
    let venue = VenueId::new("sim-venue").expect("venue");
    let instrument = InstrumentId::new(INSTRUMENT).expect("instrument");
    let timeline = TimelineId::new("tl-r08").expect("timeline");
    let logical = LogicalTime::new(timeline.clone(), FIXED_NS);

    // Stable trigger / decision / order / attempt / fill identities.
    let trigger = TriggerKey {
        mode: Mode::Paper,
        logical_run: LogicalRunId::new("run-r08").expect("run"),
        scope: ScopeId::new(format!("sim-{INSTRUMENT}")).expect("scope"),
        schedule_digest: Digest::of(b"myrmeon-r08-schedule"),
        channel: ChannelId::new("trade").expect("channel"),
        canonical_occurrence_key: "trade:9007199254740993".into(),
    };
    record(out, "identity/trigger-key", &trigger.digest().as_bytes()[..]);

    let decision = DecisionKey {
        strategy_id: StrategyId::new("ema-cross").expect("strategy"),
        strategy_version: "1.4.2".into(),
        trigger_digest: trigger.digest(),
        predecessor_revision: 17,
        decision_slot: DecisionSlot(3),
    };
    record(out, "identity/decision-key", &decision.digest().as_bytes()[..]);
    record(
        out,
        "identity/decision-key-json",
        &digest_json(&decision.canonical()),
    );

    let order = LogicalOrderId::derive(&decision, ActionIndex(2), &venue, &instrument, Side::Buy);
    record(out, "identity/logical-order-id", &order.0.as_bytes()[..]);
    let attempt = SendAttemptId::derive(order, 7, 3);
    record(out, "identity/send-attempt-id", &attempt.0.as_bytes()[..]);

    let fill_key = NativeFillKey {
        venue: venue.clone(),
        account: AccountId::new("acct-r08").expect("account"),
        instrument: instrument.clone(),
        native_trade_id: "native-trade-42".into(),
    };
    record(out, "identity/native-fill-key", &fill_key.digest().as_bytes()[..]);

    // Exact market cut reference (persisted per decision as the exact input).
    let exact_cut = ExactCutRef {
        scope: ScopeId::new(format!("sim-{INSTRUMENT}")).expect("scope"),
        source_generation: 3,
        apply_sequence: 9001,
        source_identity: "sim:combined-stream:btcusdt".into(),
        schedule_digest: Digest::of(b"myrmeon-r08-rules"),
        rules_version: "rules/2026-12-01".into(),
        occurred_at_ns: Some(FIXED_NS + 123_456_789),
        received_at_ns: FIXED_NS + 123_457_000,
        available_at_ns: FIXED_NS + 123_457_500,
        logical_time: logical.clone(),
        original_deadline_ns: FIXED_NS + 5_000_000_000,
    };
    record(out, "identity/exact-cut-ref", &exact_cut.digest().as_bytes()[..]);
    record(
        out,
        "identity/exact-cut-ref-json",
        &digest_json(&exact_cut.to_json()),
    );

    // A full validated market cut built around that reference.
    let price = |text: &str| Price::parse(text).expect("price");
    let qty = |text: &str| Qty::parse(text).expect("qty");
    let market_cut = MarketCut {
        venue: venue.clone(),
        instrument: instrument.clone(),
        cut_ref: exact_cut,
        bids: vec![
            Level {
                price: price("99.50000000"),
                qty: qty("1.25000000"),
            },
            Level {
                price: price("99.00000000"),
                qty: qty("3.50000000"),
            },
        ],
        asks: vec![
            Level {
                price: price("100.50000000"),
                qty: qty("0.75000000"),
            },
            Level {
                price: price("101.00000000"),
                qty: qty("2.00000000"),
            },
        ],
        last_price: Some(price("100.00000000")),
    };
    market_cut.validate().expect("market cut must validate");
    record(
        out,
        "identity/market-cut-json",
        &digest_json(&market_cut.to_json()),
    );

    // Raw identity seeding helpers.
    record(out, "identity/digest-of-bytes", &Digest::of(b"myrmeon-c-prod/2").as_bytes()[..]);
    record(out, "identity/digest-of-json", &{
        let document = Json::object()
            .set("schema", Json::str("myrmeon-identity/1"))
            .set("mode", Json::str("PAPER"))
            .set("logical_run", Json::str("run-r08"));
        digest_json(&document)
    });
}

// ---------------------------------------------------------------------------
// Strategy / component manifests whose digests are installed as identity anchors.
// ---------------------------------------------------------------------------

const MANIFEST_JSON: &str = r#"{
  "schema_version": "myrmeon-strategy-manifest/1",
  "strategy_id": "ema-cross",
  "strategy_version": "1.4.2",
  "artifact_digest": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "engine_compat_version": "myrmeon-engine/1",
  "ir_version": "myrmeon-strategy-ir/1",
  "operator_set_version": "myrmeon-ops/1",
  "input_schema_version": "myrmeon-strategy-input/1",
  "output_schema_version": "myrmeon-strategy-output/1",
  "state_schema_version": "myrmeon-worker-state/1",
  "feature_requirements": ["last_price", "best_bid", "best_ask"],
  "required_market_depth": 5,
  "mode_compat": ["BACKTEST", "PAPER"],
  "product_compat": ["SPOT"],
  "parameters_digest": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
  "numeric_context": "exact-fixed-1e-8",
  "warmup_requirements": 8,
  "state_restore_policy": "restore-state/1",
  "declared_dependencies": ["myrmeon-c-core/2.1"],
  "resource_limits": {
    "max_state_bytes": 4096,
    "max_event_work": 10000,
    "max_actions": 4,
    "max_memory_bytes": 1048576
  },
  "authorized_capabilities": ["market-data", "decision"],
  "source_build_identity": "myrmeon-r08-crypto-compat"
}"#;

const PROGRAM_JSON: &str = r#"{
  "schema": "myrmeon-strategy-ir/1",
  "rules": [
    {
      "id": "buy-momentum",
      "when": {
        "kind": "COMPARE",
        "left": {"kind": "EMA_FAST"},
        "op": "GT",
        "right": {"kind": "EMA_SLOW"}
      },
      "action": {"kind": "BUY_IOC", "cash_bps": 2500, "price_offset_bps": 1}
    },
    {
      "id": "no-order",
      "when": {"kind": "ALWAYS"},
      "action": {"kind": "NO_ORDER"}
    }
  ]
}"#;

fn strategy_entries(out: &mut BTreeMap<String, String>) {
    let manifest_json = Json::parse(MANIFEST_JSON).expect("manifest JSON");
    let manifest = StrategyManifest::from_json(&manifest_json).expect("manifest decodes");
    record(out, "strategy/manifest", &manifest.digest().as_bytes()[..]);
    record(
        out,
        "strategy/manifest-json",
        &digest_json(&manifest.to_json()),
    );

    let program_json = Json::parse(PROGRAM_JSON).expect("program JSON");
    let program = Program::from_json(&program_json).expect("program decodes");
    program.verify(&manifest).expect("program verifies against manifest");
    record(out, "strategy/program", &program.digest().as_bytes()[..]);
    record(out, "strategy/program-json", &digest_json(&program.to_json()));

    let worker_state = WorkerState {
        schema: "myrmeon-worker-state/1".into(),
        ema_fast: 100_250_000_000,
        ema_slow: 100_100_000_000,
        samples: 33,
        last_apply_sequence: 9001,
        last_source_generation: 3,
        accepted_cursor: 9001,
    };
    record(
        out,
        "strategy/worker-state",
        &worker_state.digest().as_bytes()[..],
    );
    record(
        out,
        "strategy/worker-state-bytes",
        &sha256(&worker_state.to_bytes()),
    );

    let sources = ReplaySourceManifest::new(vec![
        ("venue-primary".to_string(), 0),
        ("venue-backup".to_string(), 1),
    ]);
    record(out, "replay/source-manifest", &sources.digest().as_bytes()[..]);

    let plan = CalculationPlan {
        plan_id: "plan-r08".into(),
        artifact_digest: Digest::of(b"myrmeon-r08-plan-artifact"),
        instances: vec![
            ComponentInstance {
                instance_id: "ema-fast".into(),
                component_id: "ema".into(),
                semantic_version: "1.0.0".into(),
                parameters: Json::object().set("window", Json::int(8)),
                inputs: vec![InputBinding {
                    port: "price".into(),
                    source: InputSource::SourceField {
                        alias: "market".into(),
                        field: "last".into(),
                    },
                }],
            },
            ComponentInstance {
                instance_id: "ema-slow".into(),
                component_id: "ema".into(),
                semantic_version: "1.0.0".into(),
                parameters: Json::object().set("window", Json::int(21)),
                inputs: vec![InputBinding {
                    port: "price".into(),
                    source: InputSource::Upstream {
                        instance_id: "ema-fast".into(),
                        port: "out".into(),
                    },
                }],
            },
        ],
        edges: vec![("ema-fast".into(), "ema-slow".into())],
        max_nodes: 8,
        max_depth: 4,
    };
    record(out, "component/calculation-plan", &plan.digest().as_bytes()[..]);
}

// ---------------------------------------------------------------------------
// A real economic-kernel journal: durable state digests and domain event ids.
// ---------------------------------------------------------------------------

fn cash(text: &str) -> Cash {
    Cash::parse(text).expect("cash")
}

fn core_entries(out: &mut BTreeMap<String, String>) {
    let mut fixture = spot_core();
    // Replace the clock-derived fixture times with pinned ones so every event identity
    // is reproducible; the canonical encodings include these times. The timeline must
    // stay the one the core was created with.
    let timeline = fixture.timeline.clone();
    fixture.logical = LogicalTime::new(timeline, FIXED_NS);
    fixture.mono = MonoTime::new("boot-r08-crypto", FIXED_NS);
    let strategy_id = strategy("s1");
    fixture
        .core
        .allocate(&strategy_id, &asset("USDT"), cash("6000"))
        .expect("allocate quote");
    fixture
        .core
        .allocate_inventory(&strategy_id, &asset("BTC"), cash("1"), cash("100"))
        .expect("allocate inventory");

    let opening = fixture.core.to_state_json();
    record(
        out,
        "core/opening/semantic-digest",
        &fixture.core.semantic_digest().as_bytes()[..],
    );
    record(
        out,
        "core/opening/state-json-sha256",
        &sha256(&opening.canonical_bytes()),
    );

    // The historical witness pins its authority clock to FIXED_NS but uses synthetic
    // cut sequence numbers as market times. Supply the original pinned deadline for
    // these exact bytes, as the real Service supplies the trigger deadline today.
    let frozen_deadline = FIXED_NS + fixture.core.config().order_deadline_ns;
    // Admit a buy, install a transport fact, acknowledge and fully fill it.
    let buy = make_proposal(
        &fixture,
        &strategy_id,
        0,
        Side::Buy,
        "100",
        "2",
        Product::Spot,
        INSTRUMENT,
    );
    let receipt = fixture
        .core
        .admit_at_trigger_deadline(
            &buy,
            &fixture.logical.clone(),
            &fixture.mono.clone(),
            None,
            frozen_deadline,
        )
        .expect("admit buy");
    record(
        out,
        "core/buy/receipt-json-digest",
        &digest_json(&receipt.to_json()),
    );
    let buy_ref = receipt.order_refs[0].clone();
    record(
        out,
        "core/buy/logical-order-id",
        &buy_ref.logical_order_id.0.as_bytes()[..],
    );
    record(
        out,
        "core/buy/client-order-id-sha256",
        &sha256(buy_ref.client_order_id.as_str().as_bytes()),
    );
    let start = transport_start(&fixture, &buy_ref, "gw-r08", 1);
    fixture
        .core
        .install_transport_fact(&start, &fixture.logical.clone(), &fixture.mono.clone())
        .expect("install transport fact");
    let ack = fill_report(
        &fixture,
        &buy_ref,
        VenueReportKind::Accepted,
        "0",
        "0",
        "0",
        "ack-r08",
        INSTRUMENT,
    );
    fixture
        .core
        .apply_report(&ack, &fixture.logical.clone(), &fixture.mono.clone())
        .expect("apply accepted");
    let fill = fill_report(
        &fixture,
        &buy_ref,
        VenueReportKind::Filled,
        "2",
        "100",
        "0.2",
        "trade-buy-r08",
        INSTRUMENT,
    );
    fixture
        .core
        .apply_report(&fill, &fixture.logical.clone(), &fixture.mono.clone())
        .expect("apply buy fill");

    // Admit and fully fill a sell into the shared inventory.
    let sell = make_proposal(
        &fixture,
        &strategy_id,
        1,
        Side::Sell,
        "120",
        "1",
        Product::Spot,
        INSTRUMENT,
    );
    let receipt = fixture
        .core
        .admit_at_trigger_deadline(
            &sell,
            &fixture.logical.clone(),
            &fixture.mono.clone(),
            None,
            frozen_deadline,
        )
        .expect("admit sell");
    let sell_ref = receipt.order_refs[0].clone();
    record(
        out,
        "core/sell/logical-order-id",
        &sell_ref.logical_order_id.0.as_bytes()[..],
    );
    run_report(
        &mut fixture,
        &sell_ref,
        VenueReportKind::Filled,
        "1",
        "120",
        "0.12",
        "trade-sell-r08",
        INSTRUMENT,
        "gw-r08",
        2,
    );

    // Keep a negative wire fixture to ensure a pre-upgrade journal cannot be traded.
    let archive = Json::parse(include_str!("fixtures/r08-legacy-spot-journal.json"))
        .expect("frozen legacy journal JSON");
    assert!(!archive.as_array().unwrap().is_empty());
    for row in archive.as_array().unwrap() {
        let err = myrmeon_core::event::DomainEvent::from_json(row).unwrap_err();
        assert!(err.to_string().contains("REINITIALIZE_REQUIRED"), "{err}");
    }
    // Pin the complete current wire, including proposals and scoped fill evidence.
    let events: Vec<_> = fixture.core.drain_events().iter().map(|event| {
        let bytes = event.to_json().canonical_string();
        let decoded = myrmeon_core::event::DomainEvent::from_json(&Json::parse(&bytes).unwrap()).unwrap();
        assert_eq!(decoded.to_json().canonical_string(), bytes);
        decoded
    }).collect();
    record(
        out,
        "core/live/semantic-digest",
        &fixture.core.semantic_digest().as_bytes()[..],
    );
    record(
        out,
        "core/live/durable-state-digest",
        &fixture.core.durable_state_digest().as_bytes()[..],
    );
    record(
        out,
        "core/live/state-json-sha256",
        &sha256(&fixture.core.to_state_json().canonical_bytes()),
    );
    out.insert(
        "core/live/seq-decimal".into(),
        format!("{}", fixture.core.seq()),
    );
    out.insert(
        "core/live/event-count-decimal".into(),
        format!("{}", events.len()),
    );
    let mut chain = Sha256::new();
    for (index, event) in events.iter().enumerate() {
        record(
            out,
            &format!("core/event/{index:03}/event-id"),
            event.event_id.as_bytes(),
        );
        record(
            out,
            &format!("core/event/{index:03}/payload-digest"),
            event.payload_digest.as_bytes(),
        );
        record(
            out,
            &format!("core/event/{index:03}/json-sha256"),
            &sha256(&event.to_json().canonical_bytes()),
        );
        chain.update(event.event_id.as_bytes());
    }
    record(out, "core/live/event-id-chain", &chain.finalize());
    record(
        out,
        "core/live/last-event-id",
        &fixture
            .core
            .last_event_id()
            .map(|digest| digest.as_bytes().to_owned())
            .unwrap_or([0u8; 32]),
    );

    // Durable replay must reproduce the exact semantic identity from the opening state.
    let mut replayed = EconomicCore::from_state_json(&opening).expect("restore opening state");
    replayed.replay_events(&events).expect("replay prefix");
    assert_eq!(replayed.to_state_json(), fixture.core.to_state_json());
    record(
        out,
        "core/replay/semantic-digest",
        &replayed.semantic_digest().as_bytes()[..],
    );
    record(
        out,
        "core/replay/last-event-id",
        &replayed
            .last_event_id()
            .map(|digest| digest.as_bytes().to_owned())
            .unwrap_or([0u8; 32]),
    );
    record(
        out,
        "core/replay/state-json-sha256",
        &sha256(&replayed.to_state_json().canonical_bytes()),
    );
}

// ---------------------------------------------------------------------------
// Fixture rendering and tests.
// ---------------------------------------------------------------------------

fn fixture_entries() -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    sha256_entries(&mut out);
    hmac_entries(&mut out);
    pbkdf2_entries(&mut out);
    canonical_json_entries(&mut out);
    identity_entries(&mut out);
    strategy_entries(&mut out);
    core_entries(&mut out);
    out
}

/// Render the fixture with stable bytes (sorted entry names, one entry per line).
fn render_fixture() -> String {
    let entries = fixture_entries();
    let mut out = String::with_capacity(16 * 1024);
    out.push_str("{\n");
    out.push_str("  \"schema\": \"myrmeon-crypto-compat/1\",\n");
    out.push_str("  \"description\": \"Canonical Myrmeon clean-install digests, event IDs, durable state digests and cryptographic known answers.\",\n");
    out.push_str("  \"entries\": {\n");
    let last = entries.len().saturating_sub(1);
    for (index, (name, value)) in entries.iter().enumerate() {
        out.push_str("    \"");
        out.push_str(name);
        out.push_str("\": \"");
        out.push_str(value);
        out.push('"');
        if index != last {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  }\n}\n");
    out
}

fn assert_fixture_bytes(actual: &str, expected: &str) {
    if actual == expected {
        return;
    }
    let actual_lines: Vec<&str> = actual.lines().collect();
    let expected_lines: Vec<&str> = expected.lines().collect();
    for index in 0..actual_lines.len().max(expected_lines.len()) {
        if actual_lines.get(index) != expected_lines.get(index) {
            panic!(
                "R08 crypto identity mismatch at fixture line {}.\n  pre-change: {:?}\n  current:    {:?}",
                index + 1,
                expected_lines.get(index),
                actual_lines.get(index)
            );
        }
    }
    panic!("R08 crypto fixture differs in trailing bytes only");
}

#[test]
fn fips_180_and_rfc_4231_known_answers() {
    // FIPS-180-4 examples.
    assert_eq!(
        hex(&sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&sha256(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(
        hex(&sha256(&vec![b'a'; 1_000_000])),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );

    // RFC 4231 HMAC-SHA-256 test cases 1-7.
    let cases: [(&[u8], &[u8], &str); 7] = [
        (
            &[0x0bu8; 20],
            b"Hi There",
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
        ),
        (
            b"Jefe",
            b"what do ya want for nothing?",
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
        ),
        (
            &[0xaau8; 20],
            &[0xddu8; 50],
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
        ),
        (
            &[
                0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
                0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19,
            ],
            &[0xcdu8; 50],
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
        ),
        (
            &[0x0cu8; 20],
            b"Test With Truncation",
            "a3b6167473100ee06e0c796c2955552bfa6f7c0a6a8aef8b93f860aab0cd20c5",
        ),
        (
            &[0xaau8; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First",
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
        ),
        (
            &[0xaau8; 131],
            b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.",
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
        ),
    ];
    for (index, (key, message, expected)) in cases.iter().enumerate() {
        assert_eq!(
            hex(&hmac_sha256(key, message)),
            *expected,
            "RFC 4231 case {}",
            index + 1
        );
    }
}

#[test]
fn pbkdf2_known_answers() {
    // PBKDF2-HMAC-SHA-256 known answers (cross-checked against Python hashlib's
    // independent implementation; see `evidence/crypto/README.md`).
    assert_eq!(
        hex(&pbkdf2_sha256(b"password", b"salt", 1)),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    assert_eq!(
        hex(&pbkdf2_sha256(b"password", b"salt", 2)),
        "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
    );
    assert_eq!(
        hex(&pbkdf2_sha256(b"password", b"salt", 4096)),
        "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
    );
    assert_eq!(
        hex(&pbkdf2_sha256(b"passwd", b"salt", 1)),
        "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc"
    );
    // iterations = 0 has always been clamped to one iteration by this API.
    assert_eq!(
        pbkdf2_sha256(b"password", b"salt", 0),
        pbkdf2_sha256(b"password", b"salt", 1)
    );
}

#[test]
fn streaming_api_matches_one_shot_and_preserves_contract() {
    let data = pattern(100_000);
    for chunk in [1usize, 2, 3, 7, 31, 32, 63, 64, 65, 127, 1024] {
        let mut hasher = Sha256::new();
        for part in data.chunks(chunk) {
            hasher.update(part);
        }
        assert_eq!(
            hasher.finalize(),
            sha256(&data),
            "streaming chunk size {chunk}"
        );
    }

    // `Sha256` is `Clone` + `Default`; a cloned state must be independent.
    let mut hasher = Sha256::default();
    hasher.update(b"myrmeon-c-prod/2 identity prefix");
    let cloned = hasher.clone();
    assert_eq!(cloned.finalize(), sha256(b"myrmeon-c-prod/2 identity prefix"));
    assert_eq!(Sha256::new().finalize(), sha256(b""));

    // The result type is the fixed 32-byte digest used across the public API.
    let digest: Digest32 = sha256(b"abc");
    assert_eq!(digest.len(), 32);
    assert_eq!(digest, sha256(b"abc"));
    assert_ne!(digest, sha256(b"abd"));
}

#[test]
fn public_api_contract_of_hex_and_constant_time_eq() {
    assert_eq!(hex(&[]), "");
    assert_eq!(hex(&[0x00]), "00");
    assert_eq!(hex(&[0x0f, 0xa0, 0xff]), "0fa0ff");
    assert_eq!(
        hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    assert!(constant_time_eq(b"", b""));
    assert!(constant_time_eq(b"myrmeon-c-prod/2", b"myrmeon-c-prod/2"));
    assert!(!constant_time_eq(b"myrmeon-c-prod/2", b"myrmeon-c-prod/3"));
    assert!(!constant_time_eq(b"abc", b"ab"));
    assert!(!constant_time_eq(b"", b"a"));
}

/// Reproduce the canonical clean-install outputs byte for byte.
#[test]
fn frozen_canonical_digests_are_unchanged() {
    let fixture = evidence_path(FIXTURE_REL);
    let expected = std::fs::read_to_string(&fixture).unwrap_or_else(|error| {
        panic!(
            "Canonical digest fixture is missing at {} ({}); restore it from evidence/crypto/",
            fixture.display(),
            error
        )
    });
    let actual = render_fixture();
    assert!(
        !actual.is_empty(),
        "fixture generation produced no entries (refusing to pass vacuously)"
    );
    assert_fixture_bytes(&actual, &expected);
}

/// Evidence capture helper (ignored by default). Run when regenerating evidence:
/// `cargo test -p myrmeon-core --test crypto_compat -- --ignored capture_current_fixture`
#[test]
#[ignore = "writes evidence/crypto/current-digest-fixture.json for evidence runs"]
fn capture_current_fixture() {
    let path = evidence_path(CAPTURE_REL);
    std::fs::create_dir_all(path.parent().expect("evidence dir")).expect("create evidence dir");
    std::fs::write(&path, render_fixture()).expect("write captured fixture");
    eprintln!("captured current crypto fixture at {}", path.display());
}
