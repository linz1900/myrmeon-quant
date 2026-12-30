use myrmeon_core::json::Json;
use myrmeon_core::market::NormalizedMarketEvent;
use myrmeon_runtime::backtest;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn binding(alias: &str, product: &str, channel: &str, venue: &str) -> Value {
    json!({"schema":"myrmeon-source-binding/1","alias":alias,"channel":channel,"product":product,
        "instrument":"BTCUSDT","venue":venue,"authorized_scope":"data:test",
        "schema_version":"fixture/1","freshness_ns":1000,"required_depth":if channel=="PERP_MARK"{0}else{1},
        "required_fields":if channel=="PERP_MARK"{vec![]}else{vec!["bids","asks"]}})
}

fn feed(alias: &str, path: &str, format: &str) -> Value {
    json!({"source":alias,"path":path,"format":format,"provenance":"synthetic","rules_version":"test/1"})
}

fn target(target: &str, op: &str, id: &str) -> Value {
    json!({"id":id,"when":{"kind":"COMPARE","left":{"kind":"POSITION"},"op":op,
        "right":{"kind":"CONST","value":"0"}},"action":{"kind":"TARGET_POSITION_IOC",
        "quantity":{"kind":"CONST","value":target},"price_offset_bps":0}})
}

struct Fixture {
    dir: PathBuf,
    config: Value,
}

impl Fixture {
    fn new(product: &str, books: &[(i64, i64, i64)]) -> Self {
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("replay-venue-{}-{unique}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut result = Self {
            dir,
            config: json!({
                "logical_run":"order-clock","timeline":"research","mode":"BACKTEST",
                "product":product,"base":"BTC","quote":"USDT","fee_bps":0,
                "domain":{"domain_id":"research","risk_domain":"risk","venue":"sim","account":"fixture","instrument":"BTCUSDT"},
                "balances":{"USDT":"500","BTC":"0"},"allocations":[{"strategy":"s","asset":"USDT","amount":"500"}],
                "strategy":{"id":"s","version":"v1","decision_triggers":["BOOK_SNAPSHOT"],
                    "authorized_capabilities":["READ_MARKET",if product=="PERP"{"PERP_IOC"}else{"SPOT_IOC"}],
                    "component_plan":{"schema":"myrmeon-calculation-plan/1","plan_id":"p","artifact_digest":"0".repeat(64),
                        "instances":[],"edges":[],"max_depth":6,"max_nodes":15},
                    "program":{"schema":"myrmeon-strategy-ir/1","rules":[target("1","EQ","open"),target("0","GT","close")]}},
                "source_bindings":[],"historical_feeds":[],"runs":2,"max_events":1000
            }),
        };
        result.book("book", "sim", books);
        result
    }

    fn book(&mut self, alias: &str, venue: &str, books: &[(i64, i64, i64)]) {
        let product = self.config["product"].as_str().unwrap();
        let b = binding(alias, product, "BOOK_SNAPSHOT", venue);
        let name = format!("{alias}.jsonl");
        let rows = books.iter().map(|(t,bid,ask)|json!({"ts_ns":t,
            "bids":[{"price":bid.to_string(),"qty":"10"}],"asks":[{"price":ask.to_string(),"qty":"10"}]}).to_string())
            .collect::<Vec<_>>().join("\n");
        fs::write(self.dir.join(&name), rows).unwrap();
        self.config["source_bindings"]
            .as_array_mut()
            .unwrap()
            .push(b);
        self.config["historical_feeds"]
            .as_array_mut()
            .unwrap()
            .push(feed(alias, &name, "SYNTHETIC_SPOT_BOOK_JSONL"));
    }

    fn marks(&mut self, prices: &[(i64, i64)]) {
        let b = binding("mark", "PERP", "PERP_MARK", "sim");
        let rows = prices.iter().enumerate().map(|(i,(t,price))| {
            let raw = json!({"binding":b,"channel":"PERP_MARK","schema_version":"fixture/1",
                "occurrence":format!("mark-{i}"),"source_sequence":i+1,"source_generation":1,
                "logical_time":{"timeline":"recorded","ticks_ns":t},"occurred_at_ns":t,"received_at_ns":t,
                "available_at_ns":t,"provenance":"synthetic","rules_version":"test/1","continuity":"COMPLETE",
                "payload":{"kind":"PERP_MARK","price":price.to_string()}});
            NormalizedMarketEvent::from_json(&Json::parse(&raw.to_string()).unwrap()).unwrap().to_json().canonical_string()
        }).collect::<Vec<_>>().join("\n");
        fs::write(self.dir.join("marks.jsonl"), rows).unwrap();
        self.config["source_bindings"]
            .as_array_mut()
            .unwrap()
            .push(b);
        self.config["historical_feeds"]
            .as_array_mut()
            .unwrap()
            .push(feed("mark", "marks.jsonl", "NORMALIZED_MARKET_EVENT_JSONL"));
    }

    fn legacy(&mut self) {
        let config = self.config.as_object_mut().unwrap();
        config.remove("source_bindings");
        config.remove("historical_feeds");
        self.config["dataset"] = json!("book.jsonl");
        self.config["strategy"] = json!({"id":"s","fast_period":1,"slow_period":2,"program":{
            "schema":"myrmeon-strategy-ir/1","rules":[
                {"id":"open","when":{"kind":"COMPARE","left":{"kind":"CASH_FREE"},"op":"EQ",
                    "right":{"kind":"CONST","value":"500"}},"action":{"kind":"BUY_IOC","cash_bps":2000,"price_offset_bps":0}},
                {"id":"close","when":{"kind":"COMPARE","left":{"kind":"BASE_FREE"},"op":"GT",
                    "right":{"kind":"CONST","value":"0"}},"action":{"kind":"SELL_ALL_IOC","price_offset_bps":0}}]}});
    }

    fn collateral(&mut self, amount: &str) {
        self.config["balances"]["USDT"] = json!(amount);
        self.config["allocations"][0]["amount"] = json!(amount);
    }

    fn run(&self) -> Value {
        let path = self.dir.join("config.json");
        fs::write(&path, self.config.to_string()).unwrap();
        let report = backtest::run(&path, None).unwrap();
        let value: Value = serde_json::from_str(&report.canonical_string()).unwrap();
        assert_eq!(value["deterministic"], true);
        value
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn adaptive_stop_finishes_partial_after_rebound_without_duplicate_exit() {
    let mut f = Fixture::new("SPOT", &[(100,99,100),(120,95,96),(125,95,96),(140,100,101),(160,100,101)]);
    let path = f.dir.join("book.jsonl");
    let mut rows = fs::read_to_string(&path).unwrap().lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap()).collect::<Vec<_>>();
    rows[1]["bids"][0]["qty"] = json!("0.6");
    fs::write(path,rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
    let mut entry = target("1","EQ","open");
    entry["when"] = json!({"kind":"COMPARE","left":{"kind":"BEST_BID"},"op":"EQ","right":{"kind":"CONST","value":"99"}});
    entry["action"]["quantity"] = json!({"kind":"CALC","op":"DIV","left":{"kind":"CASH_FREE"},"right":{"kind":"CONST","value":"500"}});
    let avg = json!({"kind":"ECONOMIC","field":"POSITION_AVG_ENTRY_PRICE"});
    let exit = json!({"id":"guard","when":{"kind":"ALWAYS"},"action":{"kind":"PROTECT_POSITION_IOC","price_offset_bps":0,
        "stop":{"kind":"CALC","op":"SUB","left":avg,"right":{"kind":"CONST","value":"2"}},
        "take":{"kind":"CALC","op":"ADD","left":avg,"right":{"kind":"CONST","value":"5"}}}});
    f.config["strategy"]["program"]["rules"] = json!([entry,exit]);
    f.config["fill_visibility_ns"] = json!(10);
    let report=f.run();
    let fills=report["fills_log"].as_array().unwrap();
    assert_eq!(fills.len(),3,"{fills:?}");
    assert_eq!(fills[1]["qty"],"0.6");
    assert_eq!(fills[2]["qty"],"0.4");
    assert_eq!(fills[2]["price"],"100");
    assert_eq!(report["orders_log"].as_array().unwrap().len(),3);
}

#[test]
fn f4_replay_spot_splits_preserve_order_principal_and_fee() {
    for legacy in [false, true] {
        let mut f = Fixture::new("SPOT", &[(100, 1, 2)]);
        if legacy {
            f.legacy();
        }
        f.config["fee_bps"] = json!(10);
        f.config["risk"] = json!({"capital":"500","limits":{
            "max_order_notional":"500","min_order_notional":"0","max_in_flight_notional":"500",
            "max_open_orders":8,"price_band_bps":10000}});
        f.config["strategy"]["program"]["rules"][0]["action"]["price_offset_bps"] = json!(1);
        let book = json!({"ts_ns":100,"bids":[{"price":"0.99","qty":"1"}],
            "asks":[{"price":"0.99999999","qty":"0.50000002"},{"price":"1","qty":"0.49999998"}]});
        // Supply the legacy EMA's two required samples. Keep only the
        // opening rule so the extra observation cannot initiate a sale.
        f.config["strategy"]["program"]["rules"].as_array_mut().unwrap().truncate(1);
        let mut second = book.clone();
        second["ts_ns"] = json!(110);
        fs::write(f.dir.join("book.jsonl"), format!("{book}\n{second}\n")).unwrap();
        let report = f.run();
        let fills = report["fills_log"].as_array().unwrap();
        assert_eq!(fills.len(), 2, "legacy={legacy} {fills:?}");
        assert_eq!(fills[0]["gross_quote"], "0.50000002");
        assert_eq!(fills[1]["gross_quote"], "0.49999998");
        assert_eq!(fills[0]["fee"], "0.00050001");
        assert_eq!(fills[1]["fee"], "0.00049999");
    }
}

fn prediction_budget() -> Fixture {
    let mut f = Fixture::new("PREDICTION_CLAIM", &[]);
    f.config["base"] = json!("BTCUSDT");
    f.config["quote"] = json!("pUSD");
    f.config["balances"] = json!({"BTCUSDT":"0","pUSD":"120"});
    f.config["allocations"] = json!([{"strategy":"s","asset":"pUSD","amount":"100"}]);
    f.config["fee_bps"] = json!(100);
    f.config["strategy"]["authorized_capabilities"] = json!(["READ_MARKET","PREDICTION_IOC","PREDICTION_BUDGET_BUY"]);
    f.config["strategy"]["program"]["rules"] = json!([{
        "id":"five-percent","when":{"kind":"ALWAYS"},
        "action":{"kind":"BUY_FAK_BUDGET","price_offset_bps":0,"total_pusd":{
            "kind":"CALC","op":"MUL","left":{"kind":"CASH_FREE"},"right":{"kind":"CONST","value":"0.05"}}}
    }]);
    let books = [100, 110, 130].map(|t| json!({"ts_ns":t,
        "bids":[{"price":"0.68","qty":"10"}],"asks":[{"price":"0.7","qty":"5"}]}).to_string());
    fs::write(f.dir.join("book.jsonl"), books.join("\n")).unwrap();
    f
}

#[test]
fn f2_prediction_budget_formatting_does_not_replenish_consumed_depth() {
    let f = prediction_budget();
    let path = f.dir.join("book.jsonl");
    let input = fs::read_to_string(&path).unwrap();
    let rows = input.lines().collect::<Vec<_>>();
    assert_eq!(rows.len(), 3);
    let baseline = f.run();
    assert_eq!(baseline["fills_log"].as_array().unwrap().len(), 1);
    assert_eq!(baseline["fills_log"][0]["qty"], "5");
    assert_eq!(baseline["fills_log"][0]["price"], "0.7");
    for separator in ["\n\n", "\n# unchanged depth\n", " \t\r\n \t\r\n\t ", "\n  # quote\r\n\r\n"] {
        fs::write(&path, rows.join(separator)).unwrap();
        let report = f.run();
        assert_eq!(report["fills_log"], baseline["fills_log"], "{separator:?}");
        assert_eq!(report["orders_log"], baseline["orders_log"], "{separator:?}");
        assert_eq!(report["ledger"]["totals"], baseline["ledger"]["totals"]);
    }
}

#[test]
fn f2_synthetic_projections_count_records_but_diagnose_physical_lines() {
    use backtest::historical_adapter::{HistoricalFeedConfig, LoadedHistoricalAdapter};
    use myrmeon_core::market::MarketPayload;
    use myrmeon_core::time::TimelineId;

    let f = Fixture::new("SPOT", &[(100, 99, 101), (110, 99, 101), (130, 99, 101)]);
    let path = f.dir.join("book.jsonl");
    let rows = fs::read_to_string(&path).unwrap().lines().map(|line| {
        let mut row: Value = serde_json::from_str(line).unwrap();
        row["last_price"] = json!("100");
        row.to_string()
    }).collect::<Vec<_>>();
    let clock = TimelineId::new("research").unwrap();
    for (alias, channel, format) in [
        ("book", "BOOK_SNAPSHOT", "SYNTHETIC_SPOT_BOOK_JSONL"),
        ("last", "OBSERVATION", "SYNTHETIC_SPOT_OBSERVATION_JSONL"),
    ] {
        let mut source = binding(alias, "SPOT", channel, "sim");
        if channel == "OBSERVATION" {
            source["required_depth"] = json!(0);
            source["required_fields"] = json!(["close"]);
        }
        let config = json!({"binding":source, "format":format, "path":path,
                            "provenance":"synthetic", "rules_version":"test/1"});
        let feed = HistoricalFeedConfig::from_json(&Json::parse(&config.to_string()).unwrap()).unwrap();
        let load = || LoadedHistoricalAdapter::load(feed.clone(), &clock, 0);
        fs::write(&path, rows.join("\n")).unwrap();
        let plain = load().unwrap();
        fs::write(&path, format!("# header\n{}", rows.join("\n \t\n  # comment\n"))).unwrap();
        let formatted = load().unwrap();
        assert_eq!(formatted.quality().input_rows_total, 3);
        assert_eq!(formatted.quality().skipped_blank_lines, 5);
        assert_ne!(formatted.quality().input_sha256, plain.quality().input_sha256);
        assert_eq!(formatted.source_digest(), plain.source_digest());
        assert_eq!(formatted.events().len(), 3);
        for (i, event) in formatted.events().iter().enumerate() {
            let sequence = i as u64 + 1;
            assert_eq!(event.source_sequence, sequence);
            assert_eq!(event.native_occurrence_id, format!("{alias}:1:{sequence}"));
            if let MarketPayload::Book { update_id, .. } = &event.payload {
                assert_eq!(*update_id, Some(sequence));
            }
        }
        fs::write(&path, format!("# header\n{}\n\n# comment\n{{", rows[0])).unwrap();
        let error = load().err().expect("malformed row must fail").to_string();
        assert!(error.contains("historical feed row 5 is invalid"), "{error}");
    }
}

#[test]
fn prediction_budget_uses_the_executable_amount_for_minimum_and_fills() {
    let mut f = prediction_budget();
    f.config["fee_bps"] = json!(0);
    f.config["price_tick"] = json!("0.01");
    let book = json!({"ts_ns":100,"bids":[{"price":"0.68","qty":"10"}],"asks":[{"price":"0.7","qty":"10"}]});
    fs::write(f.dir.join("book.jsonl"), book.to_string()).unwrap();
    let result = f.run();
    assert_eq!(result["orders_log"][0]["buy_budget"]["max_total"], "5");
    assert_eq!(result["fills_log"][0]["qty"], "7.1428");
    assert_eq!(result["fills_log"][0]["gross_quote"], "4.99996");
    f.config["min_notional"] = json!("5");
    assert_eq!(f.run()["orders_log"][0]["venue_disposition"], "MINIMUM_NOTIONAL");
}

#[test]
fn prediction_dynamic_budget() {
    let f = prediction_budget();
    let r = f.run();
    assert_eq!(r["orders_log"][0]["buy_budget"]["max_total"], "5");
    assert_eq!(r["orders_log"][1]["buy_budget"]["max_total"], "4.824475");
    assert_eq!(r["fills_log"].as_array().unwrap().len(), 1);
    assert_eq!(r["fills_log"][0]["fee"], "0.0105");
    let mut fixed = prediction_budget();
    fixed.config["strategy"]["program"]["rules"] = json!([target("5","EQ","fixed")]);
    let control = fixed.run();
    assert_eq!(control["ledger"]["strategies"][0]["balances"], r["ledger"]["strategies"][0]["balances"]);
    assert_eq!(control["ledger"]["totals"], r["ledger"]["totals"]);
}

#[test]
fn prediction_fee_half_quantum_does_not_overdraw() {
    let mut f = prediction_budget();
    f.config["strategy"]["program"]["rules"][0]["action"]["total_pusd"] =
        json!({"kind":"CONST","value":"0.000562"});
    let book = json!({"ts_ns":100,"bids":[{"price":"0.09","qty":"5"}],"asks":[{"price":"0.1","qty":"5"}]});
    fs::write(f.dir.join("book.jsonl"), book.to_string()).unwrap();
    assert_eq!(f.run()["fills"], 0); // below default Replay risk minimum
    f.config["risk"] = json!({"capital":"100","limits":{
        "max_order_notional":"100","min_order_notional":"0","max_in_flight_notional":"100",
        "max_open_orders":8,"price_band_bps":10000}});
    let r = f.run();
    // 0.005556 shares crosses the half-quantum and costs 0.000565 including fees.
    assert_eq!(r["fills_log"][0]["qty"], "0.005555");
    assert_eq!(r["fills_log"][0]["gross_quote"], "0.000555");
    assert_eq!(r["fills_log"][0]["fee"], "0");
}

#[test]
fn prediction_reservations_and_stale_arrivals() {
    let mut f = prediction_budget();
    f.config["fill_visibility_ns"] = json!(15);
    let r = f.run();
    assert_eq!(r["fills_log"][0]["visible_at_ns"], 115);
    assert_eq!(r["orders_log"][1]["buy_budget"]["max_total"], "4.75");
    f.config["source_bindings"][0]["freshness_ns"] = json!(0);
    f.config["send_delay_ns"] = json!(5);
    let stale = f.run();
    assert_eq!(stale["orders_log"][0]["venue_disposition"], "NO_FRESH_EXECUTION_BOOK");
    assert_eq!(stale["orders_log"][0]["state"], "UNKNOWN");
    assert_eq!(stale["fills"], 0);
}

#[test]
fn prediction_limits_minimum_and_improvement() {
    let mut f = prediction_budget();
    f.config["min_notional"] = json!("5");
    assert_eq!(f.run()["orders_log"][0]["venue_disposition"], "MINIMUM_NOTIONAL");
    f.config["min_notional"] = json!("1");
    f.config["min_qty"] = json!("8");
    assert_eq!(f.run()["orders_log"][0]["venue_disposition"], "MINIMUM_QUANTITY");
    f.config["min_qty"] = json!("5");
    f.config["source_bindings"][0]["required_depth"] = json!(3);
    f.config["send_delay_ns"] = json!(5);
    let books = [100, 103, 120].map(|t| json!({"ts_ns":t,
        "bids":[{"price":"0.39","qty":"10"},{"price":"0.2","qty":"10"},{"price":"0.1","qty":"10"}],
        "asks":if t==100 {json!([{"price":"0.7","qty":"5"},{"price":"0.8","qty":"10"},{"price":"0.9","qty":"10"}])} else {
            json!([{"price":"0.4","qty":"5"},{"price":"0.5","qty":"6"},{"price":"0.8","qty":"10"}])
        }}).to_string());
    fs::write(f.dir.join("book.jsonl"), books.join("\n")).unwrap();
    let r = f.run();
    assert_eq!(r["fills_log"][0]["qty"], "5");
    assert_eq!(r["fills_log"][0]["gross_quote"], "2");
    assert_eq!(r["fills_log"][1]["qty"], "5.90099");
    assert_eq!(r["fills_log"][1]["gross_quote"], "2.950495");
    assert_eq!(r["orders_log"][0]["state"], "FILLED");
    assert_eq!(r["fills"], 2);
}

#[test]
fn f5_modeled_visibility_moves_decision_arrival_and_fill_receipt_once() {
    let mut f = Fixture::new("SPOT", &[
        (100, 99, 100), (112, 89, 90), (122, 109, 110),
        (135, 120, 121), (155, 129, 130), (170, 129, 130),
    ]);
    f.config["include_semantic_trace"] = json!(true);
    f.config["send_delay_ns"] = json!(15);
    f.config["fill_visibility_ns"] = json!(20);
    for delay in [0, 50] {
        f.config["historical_feeds"][0]["archive_visibility_delay_ns"] = json!(delay);
        let report = f.run();
        let visibility = &report["data_quality"]["sources"][0]["visibility"];
        assert_eq!(visibility["requested_delay_ns"], delay);
        assert_eq!(visibility["applied_delay_ns"], delay);
        assert_eq!(visibility["first_visible_event"], json!({
            "occurred_at_ns":100, "received_at_ns":100+delay, "available_at_ns":100+delay,
        }));
        assert_eq!(report["logical_time"]["rebase"][0]["summary"], "MODELED_RECEIPT_AND_AVAILABILITY");
        assert_eq!(report["component_trace"][0]["logical_ns"], 100 + delay);
        assert_eq!(report["orders_log"][0]["created_at_ns"], 100 + delay);
        assert_eq!(report["fills_log"][0]["at_ns"], 115 + delay);
        assert_eq!(report["fills_log"][0]["visible_at_ns"], 135 + delay);
        assert_eq!(report["fills_log"][0]["price"], "90");
    }
}

#[test]
fn f5_mixed_sources_model_only_the_synthetic_feed() {
    let mut f = Fixture::new("PERP", &[(100, 99, 100), (120, 99, 100)]);
    f.marks(&[(90, 100)]);
    f.config["historical_feeds"][0]["archive_visibility_delay_ns"] = json!(50);
    f.config["historical_feeds"][1]["archive_visibility_delay_ns"] = json!(0);
    let report = f.run();
    let sources = report["data_quality"]["sources"].as_array().unwrap();
    let visible = |name: &str| sources.iter().find(|s| s["alias"] == name).unwrap()
        ["visibility"]["first_visible_event"]["available_at_ns"].as_i64().unwrap();
    assert_eq!(visible("book"), 150);
    assert_eq!(visible("mark"), 90);
    f.config["historical_feeds"][1]["archive_visibility_delay_ns"] = json!(50);
    let path = f.dir.join("invalid.json");
    fs::write(&path, f.config.to_string()).unwrap();
    let error = backtest::run(&path, None).unwrap_err().to_string();
    assert!(error.contains("NORMALIZED_MARKET_EVENT_JSONL") && error.contains("archive_visibility_delay_ns"), "{error}");
}

#[cfg(feature = "interval")]
#[test]
fn f5_interval_inclusive_grid_waits_for_visibility_and_rejects_a_second_delay() {
    let f = Fixture::new("SPOT", &[(100, 99, 100)]);
    let mut request = json!({
        "plan": {
            "schema":"myrmeon-interval/1", "session":"visibility",
            "clock":{"start_ns":100,"end_ns":200,"period_ns":50,"phase_ns":0,"visibility":"le","late_budget_ns":0},
            "sources":{"x":{"binding":"sim/SPOT/BTCUSDT/BOOK_SNAPSHOT","unit":"USD","axis":"available",
                "role":"read_only","max_age_ns":100,"retention_ns":1000,"late_ns":100,"capacity":8,"skew_ns":0}},
            "nodes":[{"id":"ask","op":"asof","input":"x","bound":"le"}], "outputs":["ask"], "actions":[]
        },
        "feeds":{"x":{"feed":{"binding":f.config["source_bindings"][0],"format":"SYNTHETIC_SPOT_BOOK_JSONL",
            "path":f.dir.join("book.jsonl"),"provenance":"synthetic","rules_version":"test/1"}}}
    });
    let run = |request: &Value| backtest::interval::run(&Json::parse(&request.to_string()).unwrap());
    for delay in [0, 50] {
        request["feeds"]["x"]["archive_visibility_delay_ns"] = json!(delay);
        let report: Value = serde_json::from_str(&run(&request).unwrap().canonical_string()).unwrap();
        assert_eq!(report["quality"], "COMPLETE");
        assert_eq!(report["visibility"]["book"]["source"], "x");
        assert_eq!(report["visibility"]["book"]["applied_delay_ns"], delay);
        assert_eq!(report["trace"][0]["outputs"]["ask"], if delay == 0 { json!("100") } else { json!({"error":"MISSING"}) });
        assert_eq!(report["trace"][1]["outputs"]["ask"], "100");
        let point = &report["trace"][1]["observations"]["ask"]["point"];
        assert_eq!(point["occurred_at_ns"], 100);
        assert_eq!(point["received_at_ns"], 100 + delay);
        assert_eq!(point["available_at_ns"], 100 + delay);
    }
    request["plan"]["sources"]["x"]["synthetic_delay_ns"] = json!(50);
    assert!(run(&request).unwrap_err().to_string().contains("synthetic_delay_ns"));
}

#[test]
fn both_engines_match_at_arrival_and_trade_only_on_visible_reports() {
    for legacy in [false, true] {
        let mut f = Fixture::new(
            "SPOT",
            &[
                (100, 99, 100),
                (112, 89, 90),
                (122, 109, 110),
                (135, 120, 121),
                (155, 129, 130),
                (170, 129, 130),
            ],
        );
        if legacy {
            f.legacy();
        } else {
            f.book("foreign", "other", &[(113, 1, 2)]);
        }
        f.config["send_delay_ns"] = json!(15);
        f.config["fill_visibility_ns"] = json!(20);
        let r = f.run();
        let fills = r["fills_log"].as_array().unwrap();
        assert_eq!(fills.len(), 2);
        assert_eq!(
            (
                &fills[0]["price"],
                &fills[0]["at_ns"],
                &fills[0]["visible_at_ns"]
            ),
            (&json!("90"), &json!(115), &json!(135))
        );
        assert_eq!(
            (
                &fills[1]["price"],
                &fills[1]["at_ns"],
                &fills[1]["visible_at_ns"]
            ),
            (&json!("120"), &json!(150), &json!(170))
        );
        assert_eq!(r["orders_log"][1]["created_at_ns"], 135);
        assert_eq!(r["orders_log"][0]["venue_observed_at_ns"], 135);
    }
}

#[test]
fn same_time_arrivals_follow_causal_microsteps_and_cutoff_preserves_obligations() {
    let mut f = Fixture::new("SPOT", &[(100, 99, 100), (115, 89, 90), (130, 89, 90)]);
    f.config["send_delay_ns"] = json!(15);
    let r = f.run();
    // A future-timestamp arrival precedes a newly recorded observation at that exact ns.
    assert_eq!(r["fills_log"][0]["price"], "100");
    assert_eq!(r["fills_log"][0]["at_ns"], 115);
    let mut tied = Fixture::new("SPOT", &[(100, 99, 100), (100, 89, 90)]);
    let r = tied.run();
    // All same-time roots precede the zero-delay arrival generated by the first root.
    assert_eq!(r["fills_log"][0]["price"], "90");
    assert_eq!(r["orders"], 1);
    tied.config["fill_visibility_ns"] = json!(3);
    let r = tied.run();
    assert_eq!(r["fills"], 0);
    assert_eq!(
        r["execution_summary"]["unreported_venue_fills"][0]["at_ns"],
        100
    );
    assert_eq!(r["execution_summary"]["open_order_obligations"], 1);
    assert_eq!(r["orders_log"][0]["report_visible_at_ns"], Value::Null);
    assert_eq!(
        r["data_quality"]["result_may_be_presented_as_complete"],
        false
    );
    tied.config["send_delay_ns"] = json!(3);
    let r = tied.run();
    assert_eq!(r["execution_summary"]["venue_fills"], 0);
    assert_eq!(r["execution_summary"]["orders_awaiting_arrival"], 1);
    assert_eq!(r["orders_log"][0]["arrived_at_ns"], Value::Null);
}

#[test]
fn deadline_is_inclusive_and_stale_depth_cannot_fill() {
    let mut f = Fixture::new("SPOT", &[(100, 99, 100), (200, 99, 100)]);
    f.config["risk"] = json!({"capital":"500","order_deadline_ns":10,"limits":{
        "max_order_notional":"500","min_order_notional":"0","max_in_flight_notional":"500",
        "max_open_orders":8,"price_band_bps":10000}});
    f.config["send_delay_ns"] = json!(10);
    assert_eq!(f.run()["fills_log"][0]["at_ns"], 110);
    f.config["send_delay_ns"] = json!(11);
    let expired = f.run();
    assert_eq!(expired["fills"], 0);
    assert_eq!(expired["orders_log"][0]["state"], "EXPIRED");
    assert_eq!(expired["orders_log"][0]["validity_expired_at_ns"], 111);
    f.config["send_delay_ns"] = json!(8);
    f.config["source_bindings"][0]["freshness_ns"] = json!(5);
    let stale = f.run();
    assert_eq!(
        stale["orders_log"][0]["venue_disposition"],
        "NO_FRESH_EXECUTION_BOOK"
    );
    assert_eq!(stale["orders_log"][0]["state"], "UNKNOWN");
    assert_eq!(stale["execution_summary"]["open_order_obligations"], 1);
    assert_eq!(
        stale["data_quality"]["result_may_be_presented_as_complete"],
        false
    );
    f.config["source_bindings"][0]["freshness_ns"] = json!(1000);
    f.config["market_policy"] = json!({"cut_deadline_ns":6});
    assert_eq!(
        f.run()["orders_log"][0]["venue_disposition"],
        "NO_FRESH_EXECUTION_BOOK"
    );
    f.config["market_policy"]["cut_deadline_ns"] = json!(9);
    assert_eq!(f.run()["fills_log"][0]["at_ns"], 108);
}

#[test]
fn window_end_dispatches_only_covered_arrivals_and_existing_receipts() {
    let mut f = Fixture::new("SPOT", &[(100, 99, 100), (200, 1, 2)]);
    f.config["research_window"] = json!({"start_ns":100, "end_ns":125});
    f.config["send_delay_ns"] = json!(15);
    f.config["fill_visibility_ns"] = json!(8);
    let r = f.run();
    assert_eq!(r["market_events"], 1);
    assert_eq!(r["fills_log"][0]["price"], "100");
    assert_eq!(r["fills_log"][0]["at_ns"], 115);
    assert_eq!(r["fills_log"][0]["visible_at_ns"], 123);
    f.config["research_window"]["end_ns"] = json!(122);
    assert_eq!(
        f.run()["execution_summary"]["unreported_venue_fills"][0]["at_ns"],
        115
    );
    f.config["research_window"]["end_ns"] = json!(114);
    assert_eq!(f.run()["execution_summary"]["venue_fills"], 0);
}

#[test]
fn fill_limit_bounds_the_venue_tape_before_reports_or_a_second_price_level() {
    for legacy in [false, true] {
        let mut f = Fixture::new("SPOT", &[(100, 99, 100), (105, 89, 90), (200, 99, 100)]);
        if legacy {
            f.legacy();
        }
        let path = f.dir.join("book.jsonl");
        let mut rows: Vec<Value> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        rows[1]["asks"] = json!([{"price":"90","qty":"0.4"},{"price":"91","qty":"0.6"}]);
        fs::write(
            path,
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        f.config["send_delay_ns"] = json!(10);
        f.config["fill_visibility_ns"] = json!(5);
        f.config["fill_limit"] = json!(1);
        let r = f.run();
        assert_eq!(r["outcome"]["reason"], "FILL_LIMIT");
        let e = &r["execution_summary"];
        assert_eq!(e["venue_fills"], 1);
        assert_eq!(e["reported_fills"], 0);
        assert_eq!(e["unreported_venue_fills"][0]["qty"], "0.4");
        assert_eq!(
            r["orders_log"][0]["venue_disposition"],
            "MATCH_INTERRUPTED_AT_FILL_LIMIT"
        );
    }
}

#[test]
fn perpetual_margin_uses_the_same_policy_in_both_config_locations() {
    let mut f = Fixture::new("PERP", &[(100, 99, 100), (140, 120, 121)]);
    f.collateral("10");
    f.marks(&[(90, 100), (110, 95), (120, 120)]);
    let policy = json!({"initial_margin_bps":2000,"maintenance_margin_bps":500});
    assert_eq!(f.run()["fills"], 2);
    f.config["domain"]["perp"] = policy.clone();
    let nested = f.run();
    assert_eq!(nested["fills"], 0);
    let assumed = &nested["simulation_assumptions"]["perp"];
    assert_eq!(assumed["initial_margin_bps"], 2000);
    assert_eq!(assumed["quantity_unit"], "BASE_ASSET");
    assert_eq!(assumed["contract_multiplier"], "1");
    f.config["perp"] = policy;
    assert_eq!(f.run()["fills"], 0);

    let path = f.dir.join("config.json");
    let rejects = |config: &Value, reason: &str| {
        fs::write(&path, config.to_string()).unwrap();
        let error = backtest::run(&path, None).unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    };
    f.config["perp"]["initial_margin_bps"] = json!(1000);
    rejects(&f.config, "conflicting domain");
    f.config.as_object_mut().unwrap().remove("perp");
    for key in ["contract_multiplier", "contract_size", "multiplier"] {
        let mut cfg = f.config.clone();
        cfg["domain"][key] = json!("10");
        rejects(&cfg, key);
        let mut cfg = f.config.clone();
        cfg["domain"]["perp"][key] = json!("10");
        rejects(&cfg, key);
    }
    f.config["domain"]["spot_instruments"] = json!([{"instrument":"ETHUSDT"}]);
    rejects(&f.config, "single instrument");
    f.config["domain"]["spot_instruments"][0]["perp"] = json!({});
    rejects(&f.config, "share one margin policy");
    let mut spot = Fixture::new("SPOT", &[(100, 99, 100)]);
    spot.config["domain"]["perp"] = f.config["domain"]["perp"].clone();
    rejects(&spot.config, "require a perpetual product");
}

#[test]
fn rates_apply_and_an_unreported_position_can_breach_before_the_rebound() {
    let mut f = Fixture::new("PERP", &[(100, 99, 100), (140, 120, 121)]);
    f.collateral("10");
    f.marks(&[(90, 100), (110, 95), (120, 120)]);
    f.config["perp"] = json!({"initial_margin_bps":10000,"maintenance_margin_bps":500});
    assert_eq!(f.run()["fills"], 0);
    f.config["perp"]["initial_margin_bps"] = json!(1000);
    assert_eq!(f.run()["fills"], 2);
    f.config["perp"]["maintenance_margin_bps"] = json!(1000);
    f.config["fill_visibility_ns"] = json!(30);
    let r = f.run();
    assert_eq!(r["outcome"]["reason"], "PERP_MAINTENANCE_MARGIN_BREACH");
    assert_eq!(r["fills"], 0);
    assert_eq!(
        r["execution_summary"]["unreported_venue_fills"][0]["price"],
        "100"
    );
    let breach = &r["execution_summary"]["perp_maintenance"]["first_breach"];
    assert_eq!(breach["at_ns"], 110);
    assert_eq!(breach["position_equity"], "5");
    assert_eq!(breach["maintenance_requirement"], "9.5");
    assert_eq!(
        r["data_quality"]["result_may_be_presented_as_complete"],
        false
    );
}

#[test]
fn improving_short_price_still_requires_funded_initial_margin_at_match() {
    let mut f = Fixture::new("PERP", &[(100, 100, 101), (105, 150, 151), (125, 150, 151)]);
    f.collateral("10");
    f.marks(&[(90, 100), (105, 150)]);
    f.config["send_delay_ns"] = json!(10);
    f.config["strategy"]["program"]["rules"] = json!([target("-1", "EQ", "short")]);
    let r = f.run();
    assert_eq!(r["fills"], 0);
    assert_eq!(
        r["orders_log"][0]["venue_disposition"],
        "PERP_INSUFFICIENT_INITIAL_MARGIN_AT_ARRIVAL"
    );
    assert_eq!(r["orders_log"][0]["state"], "REJECTED");
}

#[test]
fn execution_deadline_trade_does_not_renew_book() {
    let mut f = Fixture::new("SPOT", &[(100,99,100),(120,109,110),(140,119,120)]);
    f.config["market_policy"] = json!({"cut_deadline_ns":6});
    f.config["include_semantic_trace"] = json!(true);
    f.config["strategy"]["decision_triggers"] = json!(["TRADE"]);
    f.config["strategy"]["program"]["rules"] = json!([{"id":"trade-buy","when":{"kind":"ALWAYS"},
        "action":{"kind":"BUY_IOC","cash_bps":1000,"price_offset_bps":0}}]);
    let mut b = binding("trade","SPOT","TRADE","sim");
    b["required_depth"] = json!(0);
    b["required_fields"] = json!(["last_trade_price"]);
    let rows = [105,106,107,121].into_iter().enumerate().map(|(i,t)| {
        let raw = json!({"binding":b,"channel":"TRADE","schema_version":"fixture/1",
            "occurrence":format!("trade-{i}"),"source_sequence":i+1,"source_generation":1,
            "logical_time":{"timeline":"recorded","ticks_ns":t},"occurred_at_ns":t,
            "received_at_ns":t,"available_at_ns":t,"provenance":"synthetic","rules_version":"test/1",
            "continuity":"COMPLETE","payload":{"kind":"TRADE","price":"105","qty":"1","side":null}});
        NormalizedMarketEvent::from_json(&Json::parse(&raw.to_string()).unwrap()).unwrap().to_json().canonical_string()
    }).collect::<Vec<_>>().join("\n");
    fs::write(f.dir.join("trades.jsonl"),rows).unwrap();
    f.config["source_bindings"].as_array_mut().unwrap().push(b);
    f.config["historical_feeds"].as_array_mut().unwrap().push(feed("trade","trades.jsonl","NORMALIZED_MARKET_EVENT_JSONL"));
    let report = f.run();
    let trace = report["component_trace"].as_array().unwrap();
    let row = |t:i64| trace.iter().find(|r| r["logical_ns"].as_i64()==Some(t)).unwrap();
    assert_eq!(trace.len(),7);
    let original = &row(100)["execution_cut"];
    assert!(!original.is_null());
    assert_eq!(&row(105)["execution_cut"],original);
    assert_eq!(&row(106)["execution_cut"],original,"original deadline is inclusive");
    assert!(row(107)["execution_cut"].is_null(),"trade must not renew the old book deadline");
    let fresh = &row(120)["execution_cut"];
    assert!(!fresh.is_null());
    assert_ne!(fresh, original);
    assert_eq!(&row(121)["execution_cut"],fresh);
    let stale_intent = report["intent_trace"].as_array().unwrap().iter()
        .find(|r| r["ordinal"]==row(107)["ordinal"]).unwrap();
    assert_eq!(stale_intent["decision"],false);
    assert_eq!(stale_intent["actions"],json!([]));
    assert_eq!(report["orders"],3);
    assert_eq!(report["fills"],3);
    let prices:Vec<_> = report["fills_log"].as_array().unwrap().iter().map(|r| r["price"].as_str().unwrap()).collect();
    assert_eq!(prices,vec!["100","100","110"]);
}

fn immediate_rule(id: &str, tif: &str, side: &str, unit: &str, amount: &str) -> Value {
    let mut action = json!({"kind":"PLACE_NATIVE","side":side,"native_order":{"order_type":tif},
        "price":{"kind":"CONST","value":if side=="BUY" {"0.50"} else {"0.48"}}});
    action[unit] = json!({"kind":"CONST","value":amount});
    json!({"id":id,"when":{"kind":"ALWAYS"},"action":action})
}

fn immediate_fixture(rules: Vec<Value>) -> Result<Fixture, String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut f = prediction_budget();
    let config = &mut f.config;
    config["fee_bps"] = json!(0);
    config["price_tick"] = json!("0.01");
    config["domain"]["venue"] = json!("polymarket");
    config["source_bindings"][0]["venue"] = json!("polymarket");
    config["source_bindings"][0]["required_depth"] = json!(2);
    let claim = format!("pm.{}", "a".repeat(64));
    config["base"] = json!(claim);
    config["domain"]["instrument"] = json!(claim);
    config["source_bindings"][0]["instrument"] = json!(claim);
    config["balances"] = json!({(claim.clone()):"4","pUSD":"120"});
    config["inventory"] = json!([{"strategy":"s","asset":claim,"qty":"4","cost":"1.80"}]);
    let book = json!({"ts_ns":100,
        "bids":[{"price":"0.48","qty":"5"},{"price":"0.47","qty":"5"}],
        "asks":[{"price":"0.49","qty":"2"},{"price":"0.50","qty":"3"}]});
    fs::write(f.dir.join("book.jsonl"), book.to_string()).unwrap();
    let doc = json!({
        "action":"compose","prediction_immediate_replay":true,"order_deadline_ns":500000000,
        "strategy_id":"s","strategy_version":"v1",
        "execution_scope":{"venue":"polymarket","instrument":claim,"product":"PREDICTION_CLAIM"},
        "source_bindings":config["source_bindings"],"decision_triggers":["BOOK_SNAPSHOT"],
        "component_plan":config["strategy"]["component_plan"],
        "program":{"schema":"myrmeon-strategy-ir/1","rules":rules}
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_myrmeon-replay"))
        .arg("--research")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(doc.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    if !out.status.success() {
        return Err(String::from_utf8(out.stderr).unwrap());
    }
    let response: Value = serde_json::from_slice(&out.stdout).unwrap();
    if response["ok"] != true {
        return Err(response.to_string());
    }
    let manifest = &response["request"]["manifest"];
    assert_eq!(manifest["mode_compat"], json!(["BACKTEST"]));
    assert_eq!(manifest["order_deadline_ns"], doc["order_deadline_ns"]);
    assert!(manifest["authorized_capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("PREDICTION_IMMEDIATE_REPLAY")));
    let digest = response["validation"]["digests"]["values"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "manifest")
        .unwrap();
    config["strategy"] = json!({
        "id":manifest["strategy_id"],"version":manifest["strategy_version"],"manifest":manifest,
        "component_plan":manifest["calculation_plan"],"program":response["request"]["program"],
        "decision_triggers":manifest["decision_triggers"],"authorized_capabilities":manifest["authorized_capabilities"]
    });
    config["execution_authorization"] = json!({
        "schema":"myrmeon-strategy-execution-authorization/1","authorization_ref":"isolated-backtest-only",
        "strategy_id":manifest["strategy_id"],"strategy_version":manifest["strategy_version"],
        "manifest_digest":digest["sha256"],"auth_generation":1,"max_order_deadline_ns":manifest["order_deadline_ns"]
    });
    Ok(f)
}

#[test]
fn prediction_immediate_budget_walks_the_whole_book_or_cancels_atomically() {
    // Exactly 2 * 0.49 + 3 * 0.50 can execute. The larger order lacks one cent.
    for (tif, amount, state, fills) in [
        ("FAK", "2.49", "CANCELED", 2),
        ("FOK", "2.49", "CANCELED", 0),
        ("FOK", "2.48", "FILLED", 2),
    ] {
        let rule = immediate_rule("buy", tif, "BUY", "total_pusd", amount);
        let report = immediate_fixture(vec![rule]).unwrap().run();
        let order = &report["orders_log"][0];
        assert_eq!(order["simulated_native_tif"], tif, "{order}");
        assert_eq!(order["state"], state, "{order}");
        assert_eq!(order["buy_budget"]["max_total"], amount);
        let trades = report["fills_log"].as_array().unwrap();
        assert_eq!(trades.len(), fills);
        if fills != 0 {
            assert_eq!(trades[0]["qty"], "2");
            assert_eq!(trades[0]["gross_quote"], "0.98");
            assert_eq!(trades[1]["qty"], "3");
            assert_eq!(trades[1]["gross_quote"], "1.5");
        }
    }
}

#[test]
fn prediction_immediate_same_tick_keeps_each_tif_and_failed_fok_depth() {
    let report = immediate_fixture(vec![
        immediate_rule("first", "FOK", "BUY", "total_pusd", "2.49"),
        immediate_rule("second", "FAK", "BUY", "total_pusd", "2.49"),
    ])
    .unwrap()
    .run();
    let orders = report["orders_log"].as_array().unwrap();
    assert_eq!(orders.len(), 2, "{orders:?}");
    assert_eq!(orders[0]["created_at_ns"], orders[1]["created_at_ns"]);
    assert_eq!(orders[0]["simulated_native_tif"], "FOK");
    assert_eq!(orders[1]["simulated_native_tif"], "FAK");
    assert_eq!(orders[0]["filled_qty"], "0");
    assert_eq!(orders[1]["filled_qty"], "5");
    assert_eq!(report["fills"], 2);
    for fill in report["fills_log"].as_array().unwrap() {
        assert_eq!(fill["logical_order_id"], orders[1]["logical_order_id"]);
    }
    assert_eq!(report["fills_log"][0]["qty"], "2");
    assert_eq!(report["fills_log"][1]["qty"], "3");
}

#[test]
fn prediction_immediate_sells_shares_and_requires_the_bound_grant() {
    let rule = immediate_rule("sell", "FOK", "SELL", "quantity", "3");
    let mut f = immediate_fixture(vec![rule]).unwrap();
    let report = f.run();
    assert_eq!(report["orders_log"][0]["simulated_native_tif"], "FOK");
    assert_eq!(report["orders_log"][0]["state"], "FILLED");
    assert_eq!(report["fills"], 1);
    assert_eq!(report["fills_log"][0]["side"], "SELL");
    assert_eq!(report["fills_log"][0]["qty"], "3");
    assert_eq!(report["fills_log"][0]["price"], "0.48");
    f.config["execution_authorization"]["manifest_digest"] = json!("0".repeat(64));
    let path = f.dir.join("bad-grant.json");
    fs::write(&path, f.config.to_string()).unwrap();
    assert!(backtest::run(&path, None).is_err());
}

#[test]
fn prediction_immediate_rejects_resting_orders_and_wrong_units() {
    for (tif, side, unit) in [
        ("GTC", "BUY", "quantity"),
        ("FAK", "BUY", "quantity"),
        ("FOK", "SELL", "total_pusd"),
    ] {
        let rule = immediate_rule("invalid", tif, side, unit, "3");
        let reason = immediate_fixture(vec![rule])
            .err()
            .expect("composition must reject");
        let expected = if tif == "GTC" {
            "only immediate Polymarket FAK/FOK"
        } else {
            "invalid Polymarket native order terms or size units"
        };
        assert!(reason.contains(expected), "{tif} {side} {unit}: {reason}");
    }
}

#[test]
fn prediction_projection_cannot_install_as_a_worker_with_a_valid_backtest_grant() {
    use myrmeon_core::strategy::StrategyManifest;
    use myrmeon_runtime::worker::WorkerConfig;

    let rule = immediate_rule("buy", "FOK", "BUY", "total_pusd", "2.48");
    let f = immediate_fixture(vec![rule]).unwrap();
    assert_eq!(f.run()["orders_log"][0]["state"], "FILLED");
    let strategy = &f.config["strategy"];
    let manifest = StrategyManifest::from_json(
        &Json::parse(&strategy["manifest"].to_string()).unwrap(),
    ).unwrap();
    manifest.verify().unwrap();
    assert!(manifest.check_service_eligibility().is_err());

    let path = f.dir.join("worker.json");
    for mode in ["PAPER", "LIVE_CONTROLLED", "LIVE"] {
        let worker = json!({
            "mode":mode,"strategy_id":strategy["id"],"manifest":strategy["manifest"],
            "program":strategy["program"],"logical_run":f.config["logical_run"],
            "venue":"polymarket","product":"PREDICTION_CLAIM","instrument":f.config["base"],
            "service_addr":"127.0.0.1:1","token":"fixture","boot_file":f.dir.join("boot"),
            "state_path":f.dir.join("state"),"log_path":f.dir.join("log"),"ready_file":f.dir.join("ready")
        });
        fs::write(&path, worker.to_string()).unwrap();
        let err = WorkerConfig::load(&path).err().expect("projection must stay offline");
        assert!(err.to_string().contains("projection is Backtest-only"), "{mode}: {err}");
    }
}

fn check_balances(report: &Value, cash: &str, shares: &str) {
    let balances = report["ledger"]["strategies"][0]["balances"].as_array().unwrap();
    assert_eq!(balances.len(), 2);
    for row in balances {
        assert_eq!(row["reserved"], "0");
        assert_eq!(row["free"], if row["asset"] == "pUSD" { cash } else { shares });
    }
}

#[test]
fn prediction_projection_charges_quote_fees_on_each_side() {
    let mut buy = immediate_fixture(vec![immediate_rule("buy", "FOK", "BUY", "total_pusd", "2.604")]).unwrap();
    buy.config["fee_bps"] = json!(500);
    let report = buy.run();
    let fills = report["fills_log"].as_array().unwrap();
    assert_eq!(fills.len(), 2);
    assert_eq!(fills[0]["fee"], "0.02499");
    assert_eq!(fills[1]["fee"], "0.0375");
    assert!(fills.iter().all(|r| r["fee_asset"] == "pUSD"));
    check_balances(&report, "97.45751", "9");

    let mut sell = immediate_fixture(vec![immediate_rule("sell", "FOK", "SELL", "quantity", "3")]).unwrap();
    sell.config["fee_bps"] = json!(500);
    let report = sell.run();
    let fill = &report["fills_log"][0];
    assert_eq!(fill["gross_quote"], "1.44");
    assert_eq!(fill["fee_asset"], "pUSD");
    assert_eq!(fill["fee"], "0.03744");
    check_balances(&report, "101.40256", "1");

    let rule = immediate_rule("off-grid", "FAK", "SELL", "quantity", "3.011");
    let rejected = immediate_fixture(vec![rule]).unwrap().run();
    assert_eq!(rejected["orders_log"][0]["venue_disposition"], "PREDICTION_WIRE_GRID", "{}", rejected["orders_log"]);
    check_balances(&rejected, "100", "4");
}

fn prediction_exit(sell: bool) -> Fixture {
    let mut buy = immediate_rule("open", "FOK", "BUY", "total_pusd", "2.50");
    buy["when"] = json!({"kind":"COMPARE","left":{"kind":"BEST_BID"},"op":"EQ",
        "right":{"kind":"CONST","value":"0.40"}});
    let mut rules = vec![buy];
    if sell {
        let mut exit = immediate_rule("close", "FAK", "SELL", "quantity", "5");
        exit["when"] = json!({"kind":"COMPARE","left":{"kind":"BASE_FREE"},"op":"GT",
            "right":{"kind":"CONST","value":"0"}});
        exit["action"]["quantity"] = json!({"kind":"BASE_FREE"});
        rules.push(exit);
    }
    let mut f = immediate_fixture(rules).unwrap();
    // Every share must come from the opening fill, including any later redemption.
    f.config.as_object_mut().unwrap().remove("inventory");
    let claim = f.config["base"].as_str().unwrap().to_owned();
    f.config["balances"][claim] = json!("0");
    f.config["research_window"] = json!({"start_ns":100,"end_ns":140});
    f.config["prediction_settlement"] = json!({
        "available_at_ns":140,"payout_per_share":"1","evidence":"synthetic resolution"
    });
    let books = [(100, "0.40", "5"), (120, "0.48", "2"), (130, "0.49", "5")]
        .map(|(t, bid, qty)| {
            json!({"ts_ns":t,
                "bids":[{"price":bid,"qty":qty},{"price":"0.39","qty":"10"}],
                "asks":[{"price":"0.50","qty":"5"},{"price":"0.51","qty":"5"}]})
            .to_string()
        });
    fs::write(f.dir.join("book.jsonl"), books.join("\n")).unwrap();
    f
}

#[test]
fn prediction_hold_redeems_only_with_resolution_evidence_without_a_sell_fill() {
    let mut f = prediction_exit(false);
    for (payout, received, closing, pnl) in [
        ("1", "5", "102.5", "2.5"),
        ("0", "0", "97.5", "-2.5"),
        ("0.5", "2.5", "100", "0"),
    ] {
        f.config["prediction_settlement"]["payout_per_share"] = json!(payout);
        let r = f.run();
        let settlement = &r["prediction_settlement"];
        assert_eq!(settlement["status"], "SIMULATED_REDEEMED");
        assert_eq!(settlement["shares"], "5");
        assert_eq!(settlement["received"], received);
        assert_eq!(r["orders"], 1);
        assert_eq!(r["execution_summary"]["venue_fills"], 1);
        assert_eq!(r["fills_log"].as_array().unwrap().len(), 1);
        assert_eq!(r["fills_log"][0]["side"], "BUY");
        assert_eq!(r["fills_log"][0]["qty"], "5");
        assert_eq!(r["ledger"]["strategies"][0]["lots"], 0);
        assert_eq!(r["ledger"]["strategies"][0]["net_realized_pnl"], pnl);
        assert_eq!(r["equity_summary"]["closing_equity"], closing);
        assert_eq!(r["equity_curve"].as_array().unwrap().last().unwrap()["at_ns"], 140);
        check_balances(&r, closing, "0");
    }

    f.config.as_object_mut().unwrap().remove("prediction_settlement");
    let held = f.run();
    assert!(held["prediction_settlement"].is_null());
    assert_eq!(held["equity_summary"]["closing_equity"], "99.95");
    assert_eq!(held["ledger"]["strategies"][0]["net_realized_pnl"], "0");
    check_balances(&held, "97.5", "5");
}

#[test]
fn prediction_hold_defers_settlement_until_the_buy_report_is_visible() {
    let mut f = prediction_exit(false);
    f.config["fill_visibility_ns"] = json!(41);
    let r = f.run();
    assert_eq!(r["prediction_settlement"]["status"], "UNSETTLED_INCOMPLETE_EXECUTION");
    assert!(r["prediction_settlement"].get("received").is_none());
    assert_eq!(r["execution_summary"]["venue_fills"], 1);
    assert_eq!(r["execution_summary"]["open_order_obligations"], 1);
    let pending = &r["execution_summary"]["unreported_venue_fills"][0];
    assert_eq!(pending["side"], "BUY");
    assert_eq!(pending["qty"], "5");
    assert_eq!(pending["scheduled_report_visible_at_ns"], 141);
    assert_eq!(r["fills_log"], json!([]));
    assert_eq!(r["data_quality"]["result_may_be_presented_as_complete"], false);
    assert_eq!(r["equity_summary"]["closing_equity"], "100");

    f.config["fill_visibility_ns"] = json!(40);
    let visible = f.run();
    assert_eq!(visible["fills_log"][0]["visible_at_ns"], 140);
    assert_eq!(visible["prediction_settlement"]["status"], "SIMULATED_REDEEMED");
    check_balances(&visible, "102.5", "0");
}

#[test]
fn prediction_partial_fak_sells_only_the_residual_or_redeems_it_at_cutoff() {
    let mut f = prediction_exit(true);
    let r = f.run();
    let orders = r["orders_log"].as_array().unwrap();
    assert_eq!(orders.len(), 3, "{orders:?}");
    assert_eq!(orders[1]["qty"], "5");
    assert_eq!(orders[1]["filled_qty"], "2");
    assert_eq!(orders[1]["state"], "CANCELED");
    assert_eq!(orders[2]["qty"], "3");
    assert_eq!(orders[2]["state"], "FILLED");
    let fills = r["fills_log"].as_array().unwrap();
    assert_eq!(fills.len(), 3);
    assert_eq!(fills[0]["side"], "BUY");
    assert_eq!(fills[0]["qty"], "5");
    assert_eq!(fills[1]["side"], "SELL");
    assert_eq!(fills[1]["qty"], "2");
    assert_eq!(fills[1]["price"], "0.48");
    assert_eq!(fills[2]["side"], "SELL");
    assert_eq!(fills[2]["qty"], "3");
    assert_eq!(fills[2]["price"], "0.49");
    assert_eq!(r["prediction_settlement"]["status"], "NO_INVENTORY");
    assert_eq!(r["prediction_settlement"]["received"], "0");
    check_balances(&r, "99.93", "0");

    // A book arriving at the resolution instant cannot execute another exit.
    f.config["research_window"]["end_ns"] = json!(130);
    f.config["prediction_settlement"]["available_at_ns"] = json!(130);
    let partial = f.run();
    assert_eq!(partial["orders"], 2);
    assert_eq!(partial["fills_log"].as_array().unwrap(), &fills[..2]);
    assert_eq!(partial["prediction_settlement"]["status"], "SIMULATED_REDEEMED");
    assert_eq!(partial["prediction_settlement"]["shares"], "3");
    assert_eq!(partial["prediction_settlement"]["received"], "3");
    check_balances(&partial, "101.46", "0");
}

mod f1_generation {
    use super::*;

    // Keep the occurrence identity and sequence of every control row fixed.
    fn write(f: &Fixture, mark: bool, rows: &[(i64, i64, i64, i64)]) {
        let alias = if mark { "mark" } else { "book" };
        let b = &f.config["source_bindings"][usize::from(mark)];
        let data = rows.iter().map(|&(time, generation, sequence, price)| {
            let payload = if mark {
                json!({"kind":"PERP_MARK","price":price.to_string()})
            } else {
                json!({"kind":"BOOK","is_snapshot":true,
                    "bids":[{"price":(price - 1).to_string(),"qty":"10"}],
                    "asks":[{"price":price.to_string(),"qty":"10"}]})
            };
            let raw = json!({"binding":b,"channel":b["channel"],"schema_version":"fixture/1",
                "occurrence":format!("{alias}-{time}"),"source_sequence":sequence,"source_generation":generation,
                "logical_time":{"timeline":"recorded","ticks_ns":time},"occurred_at_ns":time,"received_at_ns":time,
                "available_at_ns":time,"provenance":"synthetic","rules_version":"test/1","continuity":"COMPLETE",
                "payload":payload});
            NormalizedMarketEvent::from_json(&Json::parse(&raw.to_string()).unwrap())
                .unwrap().to_json().canonical_string()
        }).collect::<Vec<_>>().join("\n");
        fs::write(
            f.dir.join(if mark { "marks.jsonl" } else { "book.jsonl" }),
            data,
        )
        .unwrap();
    }

    fn same_trading(control: &Value, late: &Value, alias: &str) {
        let accounting = &late["data_quality"]["accounting"];
        assert_eq!(accounting["stale_generation_events_dropped"], 1);
        assert_eq!(accounting["stale_generation_events_by_source"][alias], 1);
        assert_eq!(
            accounting["consumed_events"].as_u64().unwrap(),
            accounting["visible_events"].as_u64().unwrap() + 1
        );
        for key in [
            "visible_event_stream_digest",
            "market_events",
            "decisions",
            "intent_digest",
            "fills_log",
            "orders_log",
            "execution_summary",
            "ledger_digest",
            "equity_summary",
            "equity_curve",
            "liquidity_rebases_after_discontinuity",
        ] {
            assert!(control.get(key).is_some(), "{key}");
            assert_eq!(late[key], control[key], "{key}");
        }
    }

    #[test]
    fn f1_late_snapshot_cannot_reprice_an_inflight_order_but_a_new_baseline_can() {
        let mut f = Fixture::new("SPOT", &[]);
        f.config["historical_feeds"][0]["format"] = json!("NORMALIZED_MARKET_EVENT_JSONL");
        f.config["send_delay_ns"] = json!(10);
        write(
            &f,
            false,
            &[(100, 2, 1, 100), (120, 2, 2, 120), (140, 2, 3, 120)],
        );
        let control = f.run();
        assert_eq!(control["fills_log"][0]["at_ns"], 110);
        assert_eq!(control["fills_log"][0]["price"], "100");
        write(
            &f,
            false,
            &[
                (100, 2, 1, 100),
                (105, 1, 8, 80),
                (120, 2, 2, 120),
                (140, 2, 3, 120),
            ],
        );
        same_trading(&control, &f.run(), "book");
        write(
            &f,
            false,
            &[
                (100, 2, 1, 100),
                (105, 3, 1, 80),
                (120, 3, 2, 120),
                (140, 3, 3, 120),
            ],
        );
        let current = f.run();
        assert_eq!(current["fills_log"][0]["at_ns"], 110);
        assert_eq!(current["fills_log"][0]["price"], "80");
    }

    #[test]
    fn f1_late_mark_cannot_trigger_margin_during_report_delay() {
        let mut f = Fixture::new("PERP", &[(100, 99, 100), (140, 120, 121)]);
        f.collateral("10");
        f.marks(&[]);
        f.config["perp"] = json!({"initial_margin_bps":1000,"maintenance_margin_bps":1000});
        f.config["fill_visibility_ns"] = json!(30);
        write(&f, true, &[(90, 2, 1, 100), (120, 2, 2, 120)]);
        let control = f.run();
        assert_eq!(control["fills_log"][0]["price"], "100");
        write(
            &f,
            true,
            &[(90, 2, 1, 100), (110, 1, 8, 95), (120, 2, 2, 120)],
        );
        same_trading(&control, &f.run(), "mark");
        write(
            &f,
            true,
            &[(90, 2, 1, 100), (110, 3, 1, 95), (120, 3, 2, 120)],
        );
        let current = f.run();
        assert_eq!(
            current["outcome"]["reason"],
            "PERP_MAINTENANCE_MARGIN_BREACH"
        );
        assert_eq!(
            current["execution_summary"]["perp_maintenance"]["first_breach"]["at_ns"],
            110
        );
    }
}
