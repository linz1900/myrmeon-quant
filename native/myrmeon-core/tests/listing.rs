use myrmeon_core::core::{descriptor_for, EconomicCoreConfig};
use myrmeon_core::ids::{AccountId, AssetId, Product};
use myrmeon_core::listing::{legacy_config, CustodyMap, LocalListings, SpotTerms};
use myrmeon_core::multidomain::{DomainRoute, MultiDomain};
use myrmeon_core::time::TimelineId;
use myrmeon_core::{Bps, Digest, InstrumentId, Json, Mode, Price, Qty, VenueId};

fn rows() -> Vec<Json> {
    Json::parse(include_str!("fixtures/local-listings.json"))
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}
fn book(rows: Vec<Json>) -> myrmeon_core::Result<LocalListings> {
    let doc = Json::array(rows);
    LocalListings::read(&doc, Digest::of_json(&doc))
}
fn terms<'a>(
    book: &'a LocalListings,
    venue: &str,
    at: i64,
    cutoff: i64,
) -> myrmeon_core::Result<&'a SpotTerms> {
    book.resolve(
        &VenueId::new(venue)?,
        Product::Spot,
        &InstrumentId::new("BTC-USD")?,
        at,
        cutoff,
    )
}
fn original() -> Json {
    let doc = Json::parse(include_str!("fixtures/manual-ticket-240.json")).unwrap();
    doc.get("opening").unwrap().get("config").unwrap().clone()
}

#[test]
fn pinned_historical_reader_leaves_native_names_and_terms_intact() {
    let doc = original();
    let pin = Digest::of_json(&doc);
    let cfg = legacy_config(&doc, pin).unwrap();
    assert_eq!(cfg.descriptor.product, Product::PredictionClaim);
    assert_eq!(cfg.quote.as_str(), "pUSD");
    assert_eq!(cfg, EconomicCoreConfig::from_json(&doc).unwrap());
    assert_eq!(cfg.descriptor.account.as_str(), "fixture-wallet");
    assert!(legacy_config(&doc.clone().set("fee_bps", Json::int(11)), pin).is_err());
    let bad = doc.clone().set("schema", Json::str("future"));
    assert!(legacy_config(&bad, Digest::of_json(&bad)).is_err());
    assert!(LocalListings::read(&doc, pin).is_err());
    let spot = config().to_json();
    let descriptor = spot.get("descriptor").unwrap().clone();
    for invalid in [
        spot.clone()
            .set("spot_fees", Json::object().set("basis", Json::str("BASE"))),
        spot.clone().set(
            "descriptor",
            descriptor
                .clone()
                .set("settlement_assets", Json::array(vec![Json::str("BTC")])),
        ),
        spot.clone().set(
            "descriptor",
            descriptor.clone().set("wallet", Json::str("injected")),
        ),
    ] {
        assert!(legacy_config(&invalid, Digest::of_json(&invalid)).is_err());
    }
    let explicit = spot.set(
        "descriptor",
        descriptor.set("spot_fees", Json::object().set("basis", Json::str("QUOTE"))),
    );
    assert_eq!(
        legacy_config(&explicit, Digest::of_json(&explicit)).unwrap(),
        config()
    );
}

#[test]
fn independent_namespaces_and_historical_visibility() {
    let mut definitions = rows();
    definitions.push(
        definitions[0]
            .clone()
            .set("listing", Json::str("successor"))
            .set("from_ns", Json::int(200))
            .set("until_ns", Json::int(300)),
    );
    let book = book(definitions).unwrap();
    let early = terms(&book, "local-cash", 99, 150).unwrap();
    let later = terms(&book, "local-cash", 100, 103).unwrap();
    assert_eq!(early.id(), later.id());
    assert_ne!(early.digest(), later.digest());
    assert_ne!(
        early.id(),
        terms(&book, "other-cash", 99, 150).unwrap().id()
    );
    assert_ne!(
        early.id(),
        terms(&book, "local-cash", 200, 200).unwrap().id()
    );
    for (time, cutoff) in [(99, 98), (100, 102), (300, 300), (-1, 30)] {
        assert!(terms(&book, "local-cash", time, cutoff).is_err());
    }
    assert!(book
        .resolve(
            &early.id().venue,
            Product::Perpetual,
            early.native(),
            99,
            99
        )
        .is_err());
    let check = |v: &SpotTerms, p: &str, q: &str| {
        v.check_order(
            Mode::Paper,
            Price::parse(p).unwrap(),
            Qty::parse(q).unwrap(),
        )
    };
    check(early, "100.01", "1").unwrap();
    assert!(check(later, "100.01", "1").is_err());
    check(later, "100", "0.01").unwrap();
    check(later, "100", "10").unwrap();
    for (price, qty) in [
        ("0", "1"),
        ("100", "0.0101"),
        ("100.05", "10"),
        ("99.95", "0.01"),
        ("1", "11"),
    ] {
        assert!(check(later, price, qty).is_err());
    }
    for mode in [Mode::Live, Mode::LiveControlled] {
        assert!(early
            .check_order(mode, Price::parse("100").unwrap(), Qty::parse("1").unwrap())
            .is_err());
    }
}

#[test]
fn ambiguous_aliases_gaps_invalid_units_and_unknown_rules_do_not_fall_back() {
    let source = rows();
    for (key, value) in [
        ("from_ns", Json::int(99)),
        ("from_ns", Json::int(101)),
        ("revision", Json::int(1)),
        ("product", Json::str("PERP")),
        ("base", Json::str("ETH")),
        ("settlement", Json::str("USDT")),
        ("model", Json::str("equity/1")),
        ("fee_rule", Json::str("quote-bps/2")),
        ("extra", Json::int(1)),
        ("tick", Json::str("0.000000001")),
        ("step", Json::str("0")),
        ("max_qty", Json::str("184467440738")),
        ("tick", Json::str("92233720369")),
        ("max_notional", Json::str("-1")),
        ("fee_bps", Json::int(-1)),
    ] {
        let mut bad = source.clone();
        bad[1] = bad[1].clone().set(key, value);
        assert!(book(bad).is_err(), "{key}");
    }
    let mut copied = source.clone();
    copied.push(source[0].clone().set("listing", Json::str("copy")));
    assert!(book(copied).is_err());
    assert!(LocalListings::read(&Json::array(source), Digest::ZERO).is_err());
}

fn config() -> EconomicCoreConfig {
    let mut cfg = EconomicCoreConfig::from_json(&original()).unwrap();
    cfg.descriptor = descriptor_for(
        "local",
        "owner",
        Mode::Paper,
        "local-cash",
        "api-a",
        "asset-171",
        Product::Spot,
        &["BTC", "USD"],
    )
    .unwrap();
    cfg.base = AssetId::new("BTC").unwrap();
    cfg.quote = AssetId::new("USD").unwrap();
    cfg
}
fn binding(cfg: &EconomicCoreConfig, wallet: &str) -> Json {
    Json::object()
        .set("route", DomainRoute::of(cfg).to_json())
        .set(
            "risk_domain",
            Json::str(cfg.descriptor.risk_domain.as_str()),
        )
        .set("custodian", Json::str("custodian-a"))
        .set("wallet", Json::str(wallet))
}
fn wallets(bindings: Vec<Json>) -> myrmeon_core::Result<CustodyMap> {
    let doc = Json::object()
        .set("schema", Json::str("myrmeon-custody-map/1"))
        .set("bindings", Json::array(bindings));
    CustodyMap::read(&doc, Digest::of_json(&doc))
}

#[test]
fn one_pool_survives_aliases_and_repricing_without_rekeying_fills() {
    let cfg = config();
    let mut alias = cfg.clone();
    alias.descriptor.account = AccountId::new("api-b").unwrap();
    alias.fee_bps = Bps(15);
    let old = binding(&cfg, "real-pool");
    let other = binding(&alias, "real-pool");
    let pools = wallets(vec![old.clone(), other.clone()]).unwrap();
    let catalog = book(rows()).unwrap();
    let early = terms(&catalog, "local-cash", 99, 99).unwrap();
    let later = terms(&catalog, "local-cash", 150, 150).unwrap();
    assert_eq!(
        pools.native_trade(&cfg, early, "t/1").unwrap(),
        pools.native_trade(&alias, later, "t/1").unwrap()
    );
    assert!(pools.bind(&alias, early).is_err());
    assert!(pools
        .bind(&cfg, terms(&catalog, "other-cash", 99, 99).unwrap())
        .is_err());
    let mut md = MultiDomain::new("isolated", TimelineId::new("test").unwrap()).unwrap();
    assert!(pools.audit(&md).is_err());
    md.install_lane(cfg.clone()).unwrap();
    pools.audit(&md).unwrap();
    let image = md.to_state_json();
    pools
        .audit(&MultiDomain::from_state_json(&image).unwrap())
        .unwrap();
    assert!(wallets(vec![old.clone(), binding(&alias, "different")]).is_err());
    assert!(wallets(vec![
        old.clone(),
        other.set("risk_domain", Json::str("other"))
    ])
    .is_err());
    assert!(wallets(vec![old.clone(), old]).is_err());
    alias.descriptor.risk_domain = "other".parse().unwrap();
    alias.descriptor.domain_id = "another".parse().unwrap();
    alias.client_namespace = "second".to_string();
    md.install_lane(alias.clone()).unwrap();
    let before = md.to_state_json();
    assert!(pools.audit(&md).is_err());
    assert_eq!(md.to_state_json(), before);
    assert!(pools.bind(&alias, later).is_err());
    alias.descriptor.product = Product::Perpetual;
    assert!(wallets(vec![
        binding(&cfg, "real-pool"),
        binding(&alias, "real-pool")
    ])
    .is_err());
}
