//! Reopen the original static book. Only Journal replay can supply A, B and C.
use super::*;
use myrmeon_core::state::{capital_to_json, limits_to_json};

pub(super) fn prepare(lane: &Path, journal: &Json, venue: SocketAddr) -> ServiceConfig {
    assert!(lane.is_absolute());
    let addr: SocketAddr = journal.str_field("bind").unwrap().parse().unwrap();
    assert!(addr.ip().is_loopback() && addr.port() != 0);
    let pg = journal.get("pg").unwrap();
    assert_eq!(pg.str_field("host"), Ok("127.0.0.1"));
    let sim = Sim::product_fixture(Product::Spot, false, None, false);
    let stream = sim.rt.journal.stream_id().to_owned();
    let mut seed = sim.rt.config.clone();
    drop(sim);
    seed.limits.max_open_orders = 5;
    seed.limits.max_in_flight_notional = cash("50.05");
    seed.spot_instruments.insert(
        "ETHUSDT".into(),
        ("ETH".into(), BTreeSet::from(["C".into()])),
    );
    let [grant] = seed.execution_authorizations.as_slice() else {
        panic!("expected the original static operator")
    };
    let [(asset, balance)] = seed.balances.as_slice() else {
        panic!("expected a single opening balance")
    };
    let [(strategy, quote, amount)] = seed.allocations.as_slice() else {
        panic!("expected a single opening allocation")
    };
    assert!(seed.inventory.is_empty());
    let allocation = Json::object()
        .set("strategy", Json::str(strategy))
        .set("asset", Json::str(quote))
        .set("amount", Json::str(amount.to_canonical()));
    let eth = Json::object()
        .set("instrument", Json::str("ETHUSDT"))
        .set("base", Json::str("ETH"))
        .set("quote", Json::str(&seed.quote))
        .set("strategies", Json::array(vec![Json::str("C")]));
    let domain = Json::object()
        .set("domain_id", Json::str(&seed.domain_id))
        .set("risk_domain", Json::str(&seed.risk_domain))
        .set("account", Json::str(&seed.account))
        .set("venue", Json::str(&seed.venue_name))
        .set("product", Json::str(seed.product.as_str()))
        .set("instrument", Json::str(&seed.instrument))
        .set("spot_instruments", Json::array(vec![eth]));
    let limits =
        limits_to_json(&seed.limits).set("confirmed_position_basis", Json::str("SPOT_REFERENCE"));

    // Provision the same disposable key as the signed history peer. The
    // Service parser binds the endpoint and credential path in its own digest.
    peer_config(&lane.join("status.json"), venue, KEY).unwrap();
    let path = |name: &str| Json::str(lane.join(name).to_str().unwrap());
    let native = Json::object()
        .set("adapter", Json::str("BINANCE_NATIVE_LOOPBACK"))
        .set("addr", Json::str(venue.to_string()))
        .set("ca_der", Json::str(CA))
        .set("fixture_credentials", path("rc4-history-fixture.json"));
    let opening = Json::object()
        .set("account_schema", Json::str(ACCOUNT_SCHEMA))
        .set("mode", Json::str(seed.mode.as_str()))
        .set("bind", Json::str("127.0.0.1:0"))
        .set("token", Json::str("rc4-disposable-service"))
        .set("control_token", Json::str("rc4-disposable-control"))
        .set("boot_file", path("boot.txt"))
        .set("ready_file", path("ready.json"))
        .set("status_file", path("status.json"))
        .set("stop_file", path("stop.json"))
        .set(
            "capital_fixture_authority_dir",
            Json::str(lane.to_str().unwrap()),
        )
        .set("logical_run", Json::str(&seed.logical_run))
        .set("timeline", Json::str(&seed.timeline))
        .set("domain", domain)
        .set("base", Json::str(&seed.base))
        .set("quote", Json::str(&seed.quote))
        .set("fee_bps", Json::int(seed.fee_bps.raw()))
        .set(
            "risk_contract_version",
            Json::str(&seed.risk_contract_version),
        )
        .set("limits", limits)
        .set("capital", capital_to_json(&seed.capital))
        .set("client_namespace", Json::str(&seed.client_namespace))
        .set("order_deadline_ns", Json::int(seed.order_deadline_ns))
        .set("execution_risk", seed.execution_risk.clone().unwrap())
        .set(
            "execution_authorizations",
            Json::array(vec![grant.to_json()]),
        )
        .set(
            "balances",
            Json::object().set(asset, Json::str(balance.to_canonical())),
        )
        .set("allocations", Json::array(vec![allocation]))
        .set(
            "market_sources",
            Json::array(vec![c_worker::market_source().to_json()]),
        )
        .set("venue", native)
        .set(
            "journal",
            Json::object()
                .set("addr", Json::str(addr.to_string()))
                .set("token", Json::str(TOKEN)),
        )
        .set("recovery", Json::object().set("pg", pg.clone()));
    let file = lane.join("service.json");
    jsonutil::save(&file, &opening).unwrap();
    let loaded = ServiceConfig::load(&file).unwrap();
    assert_eq!(loaded.mode, Mode::LiveControlled);
    assert_eq!(
        loaded.opening_book,
        Some(OpeningBook::Static(grant.strategy_id.clone()))
    );
    assert_eq!(
        loaded.capital_fixture,
        Some((Digest::of_json(&opening), lane.to_owned()))
    );
    assert!(loaded.live_config_digest.is_none() && loaded.live_credential_ref().is_none());
    assert!(!protection::watching(&loaded).unwrap());
    assert_eq!(loaded.spot_instruments, seed.spot_instruments);
    assert_eq!(loaded.balances, seed.balances);
    assert_eq!(loaded.allocations, seed.allocations);
    assert_eq!(
        core_config_from_service(&loaded).unwrap(),
        core_config_from_service(&seed).unwrap()
    );
    assert_eq!(build_recovery_config(&loaded).unwrap().stream_id, stream);
    loaded
}
