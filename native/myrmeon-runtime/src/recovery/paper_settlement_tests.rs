use super::*;
use myrmeon_core::ids::AssetId;

fn balance(asset: &str, free: &str, locked: &str) -> Json {
    Json::object()
        .set("asset", Json::str(asset))
        .set("free", Json::str(free))
        .set("locked", Json::str(locked))
}

fn settled_account() -> (EconomicCore, DomainEvent) {
    let mut image = crate::history::order_metrics_tests::fixture_core();
    for (asset, amount) in [("BTC", "2"), ("USDT", "298")] {
        image
            .install_balance(&AssetId::new(asset).unwrap(), Cash::parse(amount).unwrap())
            .unwrap();
    }
    let scope = &image.config().descriptor;
    let statement = Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str(scope.risk_domain.as_str()))
        .set("account", Json::str(scope.account.as_str()))
        .set("venue", Json::str(scope.venue.as_str()))
        .set("product", Json::str(scope.product.as_str()))
        .set("cutoff_ns", Json::int(42))
        .set(
            "coverage",
            Json::object()
                .set("complete", Json::Bool(true))
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(42)),
        )
        .set("positions", Json::array(vec![]))
        .set("settlements", Json::array(vec![]))
        .set(
            "balances",
            Json::array(vec![balance("BTC", "2", "0"), balance("USDT", "298", "0")]),
        );
    let mut observer = image.clone();
    let logical = LogicalTime::new(image.timeline().clone(), 100);
    assert!(observer
        .reconcile_account_witness(&statement, &logical, &MonoTime::new("fixture", 100))
        .unwrap()
        .is_empty());
    (image, observer.drain_events().pop().unwrap())
}

#[test]
fn shared_paper_settlement_requires_a_clean_first_replacement() {
    let (image, mut row) = settled_account();
    assert!(clean_account(image.clone(), &row, 42));
    assert!(!clean_account(image.clone(), &row, 43));
    let payload = row.payload.clone();
    row.payload = payload
        .clone()
        .set("disposition", Json::str("ACCOUNT_SETTLEMENT"));
    assert!(!clean_account(image.clone(), &row, 42));
    row.payload = payload
        .clone()
        .set("differences", Json::array(vec![Json::str("cash")]));
    assert!(!clean_account(image.clone(), &row, 42));
    let statement = payload.get("witness").unwrap();
    for key in ["from_ns", "through_ns", "complete"] {
        let coverage = statement
            .get("coverage")
            .unwrap()
            .clone()
            .set(key, Json::Null);
        row.payload = payload
            .clone()
            .set("witness", statement.clone().set("coverage", coverage));
        assert!(!clean_account(image.clone(), &row, 42));
    }
}

#[test]
fn shared_paper_settlement_rechecks_scope_and_shadow_balances() {
    let (image, mut row) = settled_account();
    let statement = row.payload.get("witness").unwrap().clone();
    let mut reject = |changed| {
        row.payload = row.payload.clone().set("witness", changed);
        assert!(!clean_account(image.clone(), &row, 42));
    };
    for key in [
        "account",
        "venue",
        "risk_domain",
        "product",
        "balances",
        "positions",
        "settlements",
    ] {
        reject(statement.clone().set(key, Json::Null));
    }
    reject(
        statement
            .clone()
            .set("account", Json::str("another-account")),
    );
    let btc = balance("BTC", "2", "0");
    for rows in [
        vec![],
        vec![btc.clone()],
        vec![btc.clone(), balance("USDT", "298.01", "0")],
        vec![btc.clone(), balance("USDT", "297", "1")],
        vec![btc.clone(), btc, balance("USDT", "298", "0")],
    ] {
        reject(statement.clone().set("balances", Json::array(rows)));
    }
}

#[test]
fn shared_paper_loss_matches_replayed_trade_and_observation_clock() {
    let id = Json::object()
        .set("instrument", Json::str("BTCUSDT"))
        .set("native_trade_id", Json::str("17"))
        .set("account", Json::str("local-account"));
    let fill = Json::object()
        .set("native_trade_id", Json::str("17"))
        .set("qty", Json::str("1"))
        .set("price", Json::str("101"))
        .set("economic_fill_id", id.clone());
    let receipt = fill
        .clone()
        .set("source", Json::str("venue-account-trade-tape"))
        .set("occurrence_ns", Json::int(42))
        .set("observed_logical_ns", Json::int(100));
    assert!(matches_tape(&receipt, &fill, 42, 100));
    for (key, value) in [
        ("native_trade_id", Json::str("18")),
        (
            "economic_fill_id",
            id.set("account", Json::str("another-account")),
        ),
        ("qty", Json::str("2")),
        ("price", Json::str("100")),
        ("occurrence_ns", Json::int(41)),
        ("observed_logical_ns", Json::int(42)),
        ("source", Json::str("other")),
        ("disposition", Json::str("ACCOUNT_DIFFERENCES")),
    ] {
        assert!(
            !matches_tape(&receipt.clone().set(key, value), &fill, 42, 100),
            "{key}"
        );
    }
}
