use super::*;

fn test_store(label: &str) -> Store {
    // Parallel cases with the same label can run on the same clock tick.
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let folder = std::env::temp_dir().join(format!(
        "myrmeon-{label}-{}-{}-{}",
        std::process::id(),
        jsonutil::now_ns(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    Store { path: folder }
}

fn put(account: &str, command: &str, expected: i64, scope: &str, environment: &str) -> Json {
    Json::object()
        .set("action", Json::str("put"))
        .set("account_id", Json::str(account))
        .set("expected_revision", Json::int(expected))
        .set("command_id", Json::str(command))
        .set("venue", Json::str("binance"))
        .set("product", Json::str("SPOT"))
        .set("environment", Json::str(environment))
        .set("account_scope", Json::str(scope))
        .set("signature_type", Json::str("HMAC_SHA256"))
        .set(
            "credentials",
            Json::object()
                .set("api_key", Json::str("fixture-x-canary"))
                .set(
                    "hmac_secret",
                    Json::str(format!("fixture-test-secret-{command}")),
                ),
        )
}

fn lifecycle(account: &str, action: &str, expected: i64) -> Json {
    Json::object()
        .set("action", Json::str(action))
        .set("account_id", Json::str(account))
        .set("expected_revision", Json::int(expected))
        .set("command_id", Json::str(action))
}

#[test]
fn testnet_registration_fails_without_creating_a_catalogue() {
    let store = test_store("testnet-unsupported");
    let request = SecretJson(put("sandbox", "register", 0, "12345", "TESTNET"));
    assert!(apply(&store, &request.0).unwrap_err().to_string().contains("TESTNET_UNSUPPORTED"));
    assert!(!store.path.exists());
}

#[test]
fn lease_blocks_changes_and_stale_generation_keeps_reconciliation_only() {
    let store = test_store("lease");
    let command = SecretJson(put("alpha", "put", 0, "12345", CONTROLLED));
    let initial = apply(&store, &command.0).unwrap();
    assert_eq!(initial, apply(&store, &command.0).unwrap());
    assert!(!initial.canonical_string().contains("canary"));
    assert!(!initial.canonical_string().contains("12345"));
    let mut r = Reference {
        id: "alpha".into(),
        revision: 1,
    };
    let lease = r
        .load_bound(&store, "binance", Product::Spot, "owner".into())
        .unwrap();
    assert!(lease.can_write);
    assert!(lease.confirm("6789").is_err());
    lease.confirm("12345").unwrap();

    let revoke = lifecycle("alpha", "revoke", 1);
    assert!(
        apply(&store, &revoke)
            .unwrap_err()
            .to_string()
            .contains("ACCOUNT_IN_USE")
    );
    assert!(
        r.load_bound(&store, "binance", Product::Spot, "owner".into())
            .is_err()
    );
    drop(lease);
    assert!(
        r.load_bound(&store, "binance", Product::Spot, "different-owner".into())
            .is_err()
    );
    assert!(apply(&store, &put("alias", "put-alt", 0, "12345", CONTROLLED)).is_err());
    assert!(apply(&store, &revoke).is_ok());
    let reopened = r
        .load_bound(&store, "binance", Product::Spot, "owner".into())
        .unwrap();
    assert!(!reopened.can_write);
    assert_eq!(
        reopened.secret("hmac_secret").unwrap(),
        command
            .0
            .get("credentials")
            .unwrap()
            .str_field("hmac_secret")
            .unwrap()
    );
    drop(reopened);

    let rotation = SecretJson(put("alpha", "rotate", 2, "12345", CONTROLLED));
    assert!(apply(&store, &rotation.0).is_ok());
    assert!(
        apply(&store, &revoke)
            .unwrap_err()
            .to_string()
            .contains("STALE")
    );
    r.revision = 3;
    assert!(
        r.load_bound(&store, "binance", Product::Spot, "owner".into())
            .unwrap()
            .can_write
    );
    let deleted = apply(&store, &lifecycle("alpha", "delete", 3)).unwrap();
    assert_eq!(
        deleted.get("account").unwrap().str_field("state"),
        Ok("DELETED")
    );
    assert_eq!(
        deleted
            .get("account")
            .unwrap()
            .bool_field("reconciliation_retained"),
        Ok(true)
    );
    assert!(
        r.load_bound(&store, "binance", Product::Spot, "owner".into())
            .is_err()
    );
    r.revision = 1;
    assert!(
        !r.load_bound(&store, "binance", Product::Spot, "owner".into())
            .unwrap()
            .can_write
    );

    let projection = status(&store).unwrap().canonical_string();
    assert!(!projection.contains("fixture-") && !projection.contains("12345"));
    #[cfg(windows)]
    {
        let sealed = std::fs::read(store.path.join("catalogue.sec")).unwrap();
        let haystack = String::from_utf8_lossy(&sealed);
        assert!(!haystack.contains("fixture-") && !haystack.contains("12345"));
    }
}

#[test]
fn environment_and_product_checks_refuse_material_without_disclosing_it() {
    let store = test_store("bad");
    assert_eq!(
        status(&store)
            .unwrap()
            .get("accounts")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(!store.path.exists());
    let wrong = put("exc", "try", 0, "99", "PAPER");
    assert!(
        apply(&store, &wrong)
            .unwrap_err()
            .to_string()
            .contains("ENVIRONMENT")
    );
    let keyless = put("exc", "try", 0, "99", CONTROLLED).set("credentials", Json::object());
    assert!(apply(&store, &keyless).is_err());
    let wrong_signature =
        put("exc", "try", 0, "99", CONTROLLED).set("signature_type", Json::str("RSA"));
    assert!(
        apply(&store, &wrong_signature)
            .unwrap_err()
            .to_string()
            .contains("SIGNATURE")
    );
    let production = SecretJson(put("exc", "try", 0, "99", "LIVE"));
    let reply = apply(&store, &production.0).unwrap();
    assert_eq!(
        reply.get("account").unwrap().str_field("verification"),
        Ok("NOT_TESTED")
    );
    assert_eq!(
        reply.get("account").unwrap().bool_field("live_enabled"),
        Ok(false)
    );
    let binding = Reference {
        id: "exc".into(),
        revision: 1,
    };
    let denied = binding.load_bound(&store, "binance", Product::Spot, "owner".into());
    assert!(matches!(denied, Err(e) if e.to_string().contains("NOT_AUTHORIZED")));
    apply(&store, &lifecycle("exc", "delete", 1)).unwrap();
    let catalog = store.read().unwrap();
    assert!(
        slot_list(catalog.rows().unwrap().get("exc").unwrap())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn live_account_read_never_grants_sending_or_claims_recovery_ownership() {
    let store = test_store("live-read");
    apply(&store, &put("alpha", "put", 0, "12345", "LIVE")).unwrap();
    let request = Json::object().set("account_id", Json::str("alpha")).set("expected_revision", Json::int(1));
    assert!(verify_live(&store, &request, |_, _| Ok("999".into())).is_err());
    let stale = request.clone().set("expected_revision", Json::int(2));
    assert!(verify_live(&store, &stale, |_, _| panic!("stale reference contacted exchange")).is_err());
    let result = verify_live(&store, &request, |_, _| Ok("12345".into())).unwrap();
    assert_eq!(result.str_field("verification").unwrap(), "LIVE_ACCOUNT_READ_VERIFIED");
    assert!(!result.bool_field("live_enabled").unwrap());
    let catalog = store.read().unwrap();
    let row = &catalog.rows().unwrap()["alpha"];
    assert_eq!(row.get("owner"), Some(&Json::Null));
    assert_eq!(slot_list(row).unwrap()[0].bool_field("used"), Ok(false));
    assert!(!result.canonical_string().contains("12345"));
    assert!(!result.canonical_string().contains("canary"));
}

#[test]
fn live_permission_binds_exact_configuration_and_never_reopens_a_used_account_as_fresh() {
    let store = test_store("live-approval");
    let name = "live-user";
    apply(&store,&put(name,"create",0,"44","LIVE")).unwrap();
    let key = Reference { id:name.into(),revision:1 };
    let request = Json::object().set("account_id",Json::str(name)).set("expected_revision",Json::int(1));
    let cfg = Digest::of(b"first configured lane");
    let origin = Digest::of(b"opening epoch");
    assert!(authorize_revision(&store,name,1,"binance",Product::Spot,cfg).is_err());
    verify_live(&store,&request,|_,_|Ok("44".into())).unwrap();
    assert!(key.load_in(&store,"binance",Product::Spot,"owner".into(),Some(cfg)).is_err());
    assert!(authorize_revision(&store,name,1,"binance",Product::Perpetual,cfg).is_err());
    approve_lane(&store,name,1,"binance",Product::Spot,cfg,true).unwrap();
    approve_lane(&store,name,1,"binance",Product::Spot,cfg,true).unwrap();
    assert!(approve_lane(&store,name,1,"binance",Product::Spot,Digest::ZERO,true).is_err());
    assert!(key.load_in(&store,"binance",Product::Spot,"owner".into(),Some(Digest::ZERO)).is_err());
    let lease=key.load_in(&store,"binance",Product::Spot,"owner".into(),Some(cfg)).unwrap();
    lease.confirm("44").unwrap();
    lease.bind_live_origin(true,origin).unwrap();
    assert!(lease.bind_live_origin(true,origin).is_err());
    assert!(lease.bind_live_origin(false,Digest::ZERO).is_err());
    drop(lease);
    apply(&store,&lifecycle(name,"revoke",1)).unwrap();
    let retired=key.load_in(&store,"binance",Product::Spot,"owner".into(),Some(cfg)).unwrap();
    assert!(!retired.can_write);
    retired.bind_live_origin(false,origin).unwrap();
    assert!(retired.bind_live_origin(true,origin).is_err());
}


#[test]
fn even_an_unused_approval_cannot_be_rebound() {
    let store = test_store("unused-grant");
    let name = "example";
    apply(&store,&put(name,"create",0,"44","LIVE")).unwrap();
    let request = Json::object().set("account_id",Json::str(name)).set("expected_revision",Json::int(1));
    verify_live(&store,&request,|_,_|Ok("44".into())).unwrap();
    let old = Digest::of(b"unused");
    let new = Digest::of(b"replacement");
    approve_lane(&store,name,1,"binance",Product::Spot,old,true).unwrap();
    let replace = || approve_lane(&store,name,1,"binance",Product::Spot,new,true);
    let key = Reference { id:name.into(),revision:1 };
    assert!(replace().is_err());
    let lease = key.load_in(&store,"binance",Product::Spot,"original".into(),Some(old)).unwrap();
    assert!(replace().is_err());
    lease.confirm("44").unwrap();
    drop(lease);
    assert!(replace().is_err());
    assert!(key.load_in(&store,"binance",Product::Spot,"new".into(),Some(new)).is_err());
    assert!(key.load_in(&store,"binance",Product::Spot,"original".into(),Some(old)).is_ok());
}

// Invoked only by tools/check_unused_owner.py. Create an isolated test store
// from scratch. Never touch the process's default profile or a real account.
#[cfg(feature="polymarket-native")]
#[test]
#[ignore = "requires the disposable workspace from tools/check_unused_owner.py"]
fn seed_unused_owner_fixture() {
    use crate::polymarket::{signing::eoa_address, wallet::Wallet};
    let root=PathBuf::from(std::env::var_os("MYRMEON_UNUSED_TEST_ROOT").unwrap());
    let folder=root.join("isolated-operator");
    std::fs::create_dir(&folder).unwrap();
    let store=Store{path:folder.join("Myrmeon-credentials")};
    let key=k256::ecdsa::SigningKey::from_slice(&[0x11;32]).unwrap();
    let fixture=Json::object()
        .set("private_key",Json::str(format!("0x{}","11".repeat(32))))
        .set("api_key",Json::str("00000000-0000-0000-0000-000000000000"))
        .set("api_secret",Json::str("cHVibGljLWZpeHR1cmUtb25seQ=="))
        .set("passphrase",Json::str("public-fixture-only"));
    setup::save_polymarket_wallet(&store,"mock",0,&fixture,Wallet::eoa(eoa_address(&key)),false).unwrap();
    let old=jsonutil::load(&root.join("expired.json")).unwrap();
    assert_eq!(old.str_field("mode"),Ok("LIVE"));
    approve_lane(&store,"mock",1,"polymarket",Product::PredictionClaim,Digest::of_json(&old),true).unwrap();
    if old.get("logical_run").is_some() {
        let mut catalogue=store.read().unwrap();
        let row=catalogue.rows_mut().unwrap().get_mut("mock").unwrap();
        let data=object(row).unwrap();
        if std::env::var("MYRMEON_TEST_APPROVED_ORIGINAL").as_deref() == Ok("1")
            && crate::service::ServiceConfig::require_current_opening(&old).is_ok() {
            let lane = crate::service::ServiceConfig::load(&root.join("expired.json")).unwrap();
            assert_eq!(lane.account, "mock");
            assert_eq!(lane.product, Product::PredictionClaim);
            assert_eq!(lane.venue_name, "polymarket");
            assert_eq!(lane.live_credential_ref().unwrap().revision, 1);
            let origin = Json::array(["account_schema","logical_run","timeline","domain","base","quote","balances",
                "allocations","inventory","client_namespace"].iter()
                .map(|key| old.get(key).cloned().unwrap_or(Json::Null)).collect());
            data.insert("owner".into(),Json::str(Reference::live_owner(&lane).hex()));
            data.insert("live_origin".into(),Json::str(Digest::of_json(&origin).hex()));
        } else {
            data.insert("owner".into(),Json::str(Digest::of(b"fixture-owner").hex()));
            data.insert("live_origin".into(),Json::str(Digest::of(b"fixture-origin").hex()));
        }
        let Some(Json::Array(slots))=data.get_mut("slots") else {panic!()};
        object(&mut slots[0]).unwrap().insert("used".into(),Json::Bool(true));
        store.save(&catalogue).unwrap();
    }
}

fn observed_account(scope: &str) -> Json {
    Json::object()
        .set("identity", read_observed(Json::str(scope)))
        .set("balances", read_observed(Json::array(vec![
            Json::object().set("asset", Json::str("USDT")).set("free", Json::str("34.2")),
        ])))
}

#[test]
fn named_read_corrects_an_unused_identity_even_after_prior_read_verification() {
    let store = test_store("named-read");
    apply(&store, &put("rin", "legacy", 0, "12345", "LIVE")).unwrap();
    let verification = Json::object().set("account_id", Json::str("rin")).set("expected_revision", Json::int(1));
    verify_live(&store, &verification, |_, _| Ok("12345".into())).unwrap();

    let recorded = read_account_in(&store, "rin", |_, material| {
        assert_eq!(material.str_field("api_key"), Ok("fixture-x-canary"));
        Ok(observed_account("67890"))
    }).unwrap();
    assert_eq!(recorded.str_field("binding_comparison"), Ok("MISMATCH"));
    assert_eq!(recorded.str_field("identity_update"), Ok("UPDATED"));
    assert_eq!(recorded.str_field("previous_identity"), Ok("12345"));
    assert_eq!(recorded.str_field("configured_identity"), Ok("67890"));
    assert_eq!(recorded.int_field("credential_revision"), Ok(2));
    assert!(recorded.canonical_string().contains("34.2"));
    assert!(!recorded.canonical_string().contains("canary"));
    let after = status(&store).unwrap();
    let account = &after.get("accounts").unwrap().as_array().unwrap()[0];
    assert_eq!(account.str_field("verification"), Ok("NOT_TESTED"));
    assert_eq!(account.bool_field("live_enabled"), Ok(false));
    assert!(authorize_revision(&store, "rin", 2, "binance", Product::Spot, Digest::ZERO).is_err());

    let repeated = read_account_in(&store, "rin", |_, _| Ok(observed_account("67890"))).unwrap();
    assert_eq!(repeated.str_field("identity_update"), Ok("UNCHANGED"));
    assert_eq!(status(&store).unwrap(), after);
}

#[test]
fn named_read_keeps_balances_when_lease_approval_or_recovery_blocks_identity_update() {
    let store = test_store("named-read-responsibility");
    apply(&store, &put("rin", "create", 0, "12345", "LIVE")).unwrap();
    let request = Json::object().set("account_id", Json::str("rin")).set("expected_revision", Json::int(1));
    let key = Reference { id: "rin".into(), revision: 1 };
    let cfg = Digest::of(b"existing authorized configuration");
    let check_read = |reason: &str| {
        let before = status(&store).unwrap();
        let read = read_account_in(&store, "rin", |_, _| Ok(observed_account("67890"))).unwrap();
        assert_eq!(read.str_field("identity_update"), Ok("RETAINED"));
        assert!(read.str_field("identity_update_reason").unwrap().contains(reason));
        assert!(read.canonical_string().contains("34.2"));
        assert_eq!(read.str_field("configured_identity"), Ok("12345"));
        assert_eq!(status(&store).unwrap(), before);
    };

    let lock = store.account_lock("rin").unwrap();
    check_read("ACCOUNT_IN_USE_STOP_AND_EXIT");
    drop(lock);
    verify_live(&store, &request, |_, _| Ok("12345".into())).unwrap();
    authorize_revision(&store, "rin", 1, "binance", Product::Spot, cfg).unwrap();
    check_read("ACCOUNT_BINDING_HAS_LIVE_RESPONSIBILITY");
    let lease = key.load_in(&store, "binance", Product::Spot, "owner".into(), Some(cfg)).unwrap();
    lease.confirm("12345").unwrap();
    drop(lease);
    apply(&store, &put("rin", "rotate", 1, "12345", "LIVE")).unwrap();
    check_read("ACCOUNT_BINDING_HAS_LIVE_RESPONSIBILITY");
    let retired = key.load_in(&store, "binance", Product::Spot, "owner".into(), Some(cfg)).unwrap();
    assert!(!retired.can_write && retired.require_scope("12345").is_ok());
}

#[test]
fn fees_are_read_only_revision_bound_and_redacted() {
    let store = test_store("fees");
    apply(&store, &put("rin", "create", 0, "12345", "LIVE")).unwrap();
    let before = status(&store).unwrap();
    let receipt = fees_in(&store, "rin", 1, "BTCUSDT", |product, key, secret, scope, symbol| {
        assert_eq!(product, Product::Spot);
        assert_eq!((scope, symbol), ("12345", "BTCUSDT"));
        assert_eq!((key, secret), ("fixture-x-canary", "fixture-test-secret-create"));
        Ok(7)
    }).unwrap();
    assert_eq!(receipt, Json::parse(r#"{"ok":true,"account_id":"rin","credential_revision":1,"venue":"binance","product":"SPOT","symbol":"BTCUSDT","fee_upper_bps":7}"#).unwrap());
    assert!(fees_in(&store, "rin", 2, "BTCUSDT", |_, _, _, _, _| unreachable!()).is_err());
    assert!(fees_in(&store, "rin", 1, "BTCUSDT&qty=1", |_, _, _, _, _| unreachable!()).is_err());
    let failed = fees_in(&store, "rin", 1, "BTCUSDT", |_, _, _, _, _| Err(error("sensitive")));
    assert!(!failed.unwrap_err().to_string().contains("sensitive"));
    assert_eq!(status(&store).unwrap(), before);
    assert!(fees_in(&store, "rin", 1, "BTCUSDT", |_, _, _, _, _| {
        apply(&store, &put("rin", "rotate", 1, "12345", "LIVE"))?;
        Ok(7)
    }).is_err());
}

#[test]
fn named_read_returns_data_if_a_concurrent_rotation_preempts_identity_update() {
    let store = test_store("named-read-concurrent");
    apply(&store, &put("rin", "create", 0, "12345", "LIVE")).unwrap();
    let read = read_account_in(&store, "rin", |_, _| {
        apply(&store, &put("rin", "rotate", 1, "12345", "LIVE"))?;
        Ok(observed_account("67890"))
    }).unwrap();
    assert_eq!(read.str_field("identity_update"), Ok("RETAINED"));
    assert!(read.str_field("identity_update_reason").unwrap().contains("STALE_CREDENTIAL_REVISION"));
    assert!(read.canonical_string().contains("34.2"));
    let catalogue = store.read().unwrap();
    let account = &catalogue.rows().unwrap()["rin"];
    assert_eq!(account.int_field("revision"), Ok(2));
    assert_eq!(account.get("binding").unwrap().str_field("account_scope"), Ok("12345"));
}

#[cfg(feature = "polymarket-native")]
#[test]
fn registered_polymarket_wallet_reopens_with_separate_public_and_private_reads() {
    use crate::polymarket::{clob::tests::controlled_wallet_snapshot, signing::eoa_address, wallet::Wallet};
    let store = test_store("poly-wallet-binding");
    let key = k256::ecdsa::SigningKey::from_slice(&[0x11; 32]).unwrap();
    let signer = eoa_address(&key);
    let fixture = Json::parse(include_str!("../../tests/fixtures/polymarket-wallet-sdk.json")).unwrap();
    let expected = fixture.get("examples").unwrap().as_array().unwrap().iter()
        .find(|row| row.str_field("wallet") == Ok("BEACON_DEPOSIT")).unwrap();
    let wallet = Wallet::bind(signer, expected.str_field("funder").unwrap().parse().unwrap()).unwrap();
    assert_ne!(wallet.signer, wallet.funder);
    let material = SecretJson(Json::object()
        .set("private_key", Json::str(format!("0x{}", "11".repeat(32))))
        .set("api_key", Json::str("00000000-0000-0000-0000-000000000000"))
        .set("api_secret", Json::str("cHVibGljLWZpeHR1cmUtb25seQ=="))
        .set("passphrase", Json::str("public-fixture-only")));

    let registered = setup::save_polymarket_wallet(&store, "poly-fixture", 0, &material.0, wallet, false).unwrap();
    assert_eq!(registered.str_field("signature_type"), Ok("POLY_1271"));
    assert_eq!(registered.str_field("verification"), Ok("LIVE_ACCOUNT_READ_VERIFIED"));
    assert_eq!(registered.bool_field("live_enabled"), Ok(false));
    assert!(!registered.canonical_string().contains(&format!("{:#x}", wallet.funder)));

    let reopened = Store { path: store.path.clone() };
    for (private, public) in [(true, true), (false, true), (true, false)] {
        let result = read_account_in(&reopened, "poly-fixture", |bind, saved| {
            assert_eq!(Wallet::configured(bind)?, wallet);
            let key = crate::polymarket::clob::live_key(saved.str_field("private_key")?)?;
            Ok(controlled_wallet_snapshot(wallet, &key, private, public))
        }).unwrap();
        assert_eq!(result.int_field("credential_revision"), Ok(1));
        let readings = result.get("readings").unwrap();
        if !private {
            assert_eq!(readings.get("private_authentication").unwrap().str_field("reason"), Ok("CLOB_AUTH_REJECTED"));
        }
        assert_eq!(readings.get("balances").unwrap().str_field("status"), Ok(if private {"OBSERVED"} else {"UNAVAILABLE"}));
        assert_eq!(readings.get("positions").unwrap().str_field("status"), Ok(if public {"OBSERVED"} else {"UNAVAILABLE"}));
        let polygon = readings.get("polygon_collateral").unwrap().get("data").unwrap();
        assert_eq!(polygon.str_field("collateral_base_units"), Ok("4000123"));
    }

    let reference = Reference { id: "poly-fixture".into(), revision: 1 };
    let lane_hash = Digest::of(b"isolated Polymarket capability");
    assert!(reference.load_in(&reopened, "polymarket", Product::PredictionClaim, "fixture-lane".into(),
                             Some(lane_hash)).is_err());
    authorize_revision(&reopened, "poly-fixture", 1, "polymarket", Product::PredictionClaim, lane_hash).unwrap();
    let lease = reference.load_in(&reopened, "polymarket", Product::PredictionClaim, "fixture-lane".into(),
                                  Some(lane_hash)).unwrap();
    assert!(lease.can_write && lease.wallet == Some(wallet));
    assert!(lease.require_scope(&format!("{:#x}", wallet.signer)).is_err());
    lease.require_scope(&format!("{:#x}", wallet.funder)).unwrap();
    lease.confirm(&format!("{:#x}", wallet.funder)).unwrap();
    drop(lease);
    let alternate = Wallet::eoa(wallet.signer);
    assert!(setup::save_polymarket_wallet(&reopened, "poly-fixture", 1, &material.0, alternate, true)
        .unwrap_err().to_string().contains("ACCOUNT_BINDING_HAS_LIVE_RESPONSIBILITY"));
    let rotated = material.0.clone().set("api_key", Json::str("10101010-0101-0101-0101-010101010101"));
    let result = setup::save_polymarket_wallet(&reopened, "poly-fixture", 1, &rotated, wallet, false).unwrap();
    assert_eq!(result.int_field("revision"), Ok(2));
    assert_eq!(result.bool_field("live_enabled"), Ok(false));
    let previous = reference.load_in(&reopened, "polymarket", Product::PredictionClaim, "fixture-lane".into(),
                                     Some(lane_hash)).unwrap();
    assert!(!previous.can_write);
    assert_eq!(previous.wallet, Some(wallet));
}

// Only synthetic documents and a disposable catalogue. Never open an exchange connection.
pub(super) mod account_compatibility {
    use super::*;
    use crate::service::ServiceConfig;

    pub(in crate::credentials) fn personal() -> Json {
        reviewed(legacy_personal())
    }

    fn legacy_personal() -> Json {
        Json::parse(r#"{
            "mode":"LIVE","bind":"127.0.0.1:1111","token":"fixture","control_token":"separate",
            "boot_file":"boot","logical_run":"run","timeline":"timeline","order_deadline_ns":500000,
            "domain":{"venue":"binance","domain_id":"d","risk_domain":"risk","product":"SPOT",
                      "instrument":"BTCUSDT","account":"example"},
            "venue":{"adapter":"BINANCE_NATIVE_LIVE","credential_ref":"example","credential_revision":1},
            "journal":{"addr":"127.0.0.1:2222","token":"test"},"recovery":{},
            "risk_contract_version":"myrmeon-risk/2","client_namespace":"test","base":"BTC","quote":"USDT",
            "fee_bps":10,"balances":{"USDT":"50"},"capital":{"policy":"FIXED_CAPITAL","cap":"50"},
            "limits":{"max_order_notional":"50","min_order_notional":"0","max_in_flight_notional":"50",
                      "max_open_orders":1,"price_band_bps":null},
            "ready_file":"ready","status_file":"status","stop_file":"stop",
            "execution_authorizations":[],"allocations":[{"strategy":"desk-tickets","asset":"USDT","amount":"50"}],
            "execution_risk":{"manual_operator":"personal-order-v1","account_watch":true}
        }"#).unwrap()
    }

    fn reviewed(doc: Json) -> Json {
        let mut sources = Json::object().set("capital.cap", Json::str("EXPLICIT"));
        for key in doc.get("limits").unwrap().as_object().unwrap().keys() {
            sources = sources.set(key, Json::str("EXPLICIT"));
        }
        doc.set("account_schema", Json::str("myrmeon-account/2"))
            .set("execution_risk", Json::object().set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true)))
            .set("account_policy", Json::object().set("schema", Json::str("personal-policy/1")).set("sources", sources))
    }

    #[test]
    fn reviewed_manual_opening_rejects_a_retired_operator_and_needs_its_own_approval() {
        let (store, request) = fixture();
        assert!(load(&store, &legacy_personal()).is_err());
        let doc = personal();
        let replaced = doc.clone().set("execution_risk", legacy_personal().get("execution_risk").unwrap().clone());
        assert!(load(&store, &replaced).is_err());
        let new = load(&store, &doc).unwrap();
        assert!(new.has_manual_book() && new.live_desk_owner());
        assert_eq!(new.manual_operator(), Some("private-operator"));
        assert_eq!(new.required_components(), ["journal","service","reader"]);
        let old_owner = Digest::of_json(&Json::array(vec![Json::str("personal-recovery/1"),
            Json::str("binance"), Json::str("SPOT"), Json::str("d"), Json::str("risk"), Json::str("run")]));
        assert_ne!(Reference::live_owner(&new), old_owner);
        assert_eq!(new.limits.max_open_orders, 1);
        let lease = |lane: &ServiceConfig| lane.live_credential_ref().unwrap().load_in(
            &store, "binance", Product::Spot, Reference::live_owner(lane).hex(), lane.live_config_digest);
        assert!(lease(&new).is_err());
        authorize_live(&store, &request, &new).unwrap();
        assert!(lease(&new).is_ok());
        assert_ne!(new.live_config_digest, Some(Digest::of_json(&replaced)));
        let changed = doc.get("account_policy").unwrap().clone().set("sources",
            doc.get("account_policy").unwrap().get("sources").unwrap().clone()
                .set("max_open_orders",Json::str("DEFAULT")));
        let changed = load(&store, &doc.set("account_policy", changed)).unwrap();
        assert_eq!(changed.limits.max_open_orders, 1);
        assert!(lease(&changed).is_err());
    }

    #[test]
    fn private_operator_alone_cannot_authorize_an_account_or_strategy() {
        use myrmeon_core::{ids::StrategyId, strategy::ExecutionAuthorization};
        let (store, _) = fixture();
        let doc = personal();
        let risk = doc.get("execution_risk").unwrap().clone();
        let grant = ExecutionAuthorization::new("private-operator",StrategyId::new("A").unwrap(),
            "1", Digest::of(b"manifest"),500000,1).unwrap().to_json()
            .set("program_digest",Json::str(Digest::of(b"program").hex()));
        for invalid in [
            legacy_personal().set("execution_risk", risk.clone()),
            doc.clone().set("execution_risk", risk.clone().set("account_watch", Json::Bool(false))),
            doc.clone().set("execution_risk", risk.clone().set("manual_operator", Json::str("operator-x"))),
            doc.clone().set("execution_risk", risk.set("manual_exit", Json::Bool(true))),
            doc.clone().set("execution_authorizations", Json::array(vec![grant])),
            doc.clone().set("account_policy", Json::parse(r#"{"schema":"personal-policy/1","sources":{"capital.cap":"EXPLICIT"}}"#).unwrap()),
            doc.clone().set("account_policy", doc.get("account_policy").unwrap().clone().set("schema", Json::str("unknown"))),
            doc.clone().set("allocations", Json::parse(r#"[{"strategy":"desk-tickets","asset":"BTC","amount":"0"}]"#).unwrap()),
            doc.clone().set("allocations", Json::parse(r#"[{"strategy":"A","asset":"USDT","amount":"50"}]"#).unwrap()),
            doc.clone().set("balances", Json::parse(r#"{"USDT":"49"}"#).unwrap()),
            doc.clone().set("capital_management", Json::Bool(false)),
        ] {
            assert!(load(&store, &invalid).is_err(), "invalid manual approval accepted: {invalid:?}");
        }
        let perp = legacy_personal().set("domain", doc.get("domain").unwrap().clone().set("product", Json::str("PERP")))
            .set("perp", Json::parse(r#"{"initial_margin_bps":1000,"maintenance_margin_bps":500}"#).unwrap());
        assert!(load(&store, &perp).err().unwrap().to_string().contains("REINITIALIZE_REQUIRED"));
        let perp = reviewed(perp);
        assert!(load(&store, &perp).is_err());
        let fixed = perp.get("domain").unwrap().clone().set("margin_policy", Json::str("FIXED_USDM_BOOKS_V1"));
        let current = load(&store, &perp.clone().set("domain", fixed.clone())).unwrap();
        assert!(current.has_manual_book() && !current.live_desk_owner());
        assert_eq!(current.manual_operator(), Some("private-operator"));
        assert_eq!(current.required_components(), ["journal", "service", "reader"]);
        assert_ne!(Reference::live_owner(&current), Reference::live_owner(&load(&store, &doc).unwrap()));
        assert!(load(&store, &perp.set("domain", fixed.set("position_mode", Json::str("HEDGE")))).is_err());
    }

    #[cfg(feature="polymarket-native")]
    #[test]
    fn prediction_uses_the_same_reviewed_manual_opening() {
        let (store, _) = fixture();
        let doc = legacy_personal().set("domain", personal().get("domain").unwrap().clone()
            .set("product",Json::str("PREDICTION_CLAIM")).set("venue",Json::str("polymarket"))
            .set("instrument",Json::str("claim")))
            .set("base", Json::str("claim")).set("quote", Json::str("pUSD"))
            .set("balances", Json::parse(r#"{"pUSD":"50"}"#).unwrap())
            .set("allocations", Json::parse(r#"[{"strategy":"desk-tickets","asset":"pUSD","amount":"50"}]"#).unwrap())
            .set("venue", personal().get("venue").unwrap().clone().set("adapter", Json::str("POLYMARKET_NATIVE_LIVE")));
        assert!(load(&store, &doc).is_err());
        let new = load(&store, &reviewed(doc)).unwrap();
        assert!(new.live_desk_owner());
        let spot = load(&store, &personal()).unwrap();
        assert_ne!(Reference::live_owner(&new), Reference::live_owner(&spot));
        assert_eq!(new.live_grant_details(), Json::array(vec![]));
    }

    fn pool() -> Json {
        personal().set("capital_management", Json::Bool(true))
            .set("allocations", Json::array(vec![])).set("execution_risk", Json::object())
    }

    pub(in crate::credentials) fn fixture() -> (Store, Json) {
        let store = test_store("account-compat");
        apply(&store, &put("example","create",0,"44","LIVE")).unwrap();
        let request = Json::object().set("account_id", Json::str("example"))
            .set("expected_revision",Json::int(1))
            .set("service_config", Json::str(store.path.join("fixture.json").to_str().unwrap()));
        verify_live(&store, &request, |_,_| Ok("44".into())).unwrap();
        (store, request)
    }

    pub(in crate::credentials) fn load(store: &Store, doc: &Json) -> Result<ServiceConfig> {
        let path = store.path.join("fixture.json");
        jsonutil::save(&path, doc)?;
        ServiceConfig::load(&path)
    }

    #[test]
    fn retired_live_openings_require_reinitialization_even_when_approved() {
        for doc in [pool(), personal().set("capital_management", Json::Bool(false)),
            personal().set("capital_management", Json::Null), legacy_personal()] {
            let (store, _) = fixture();
            approve_lane(&store,"example",1,"binance",Product::Spot,Digest::of_json(&doc),true).unwrap();
            let reason = load(&store, &doc).err().unwrap().to_string();
            assert!(reason.contains("REINITIALIZE_REQUIRED"), "{reason}");
        }
    }

    #[test]
    fn an_empty_grant_list_does_not_supply_an_owner() {
        let (store, _) = fixture();
        for doc in [
            personal().set("capital_management", Json::str("false")),
            personal().set("capital_management", Json::Null),
            personal().set("capital_management", Json::Bool(true)),
            pool().set("capital_management", Json::Bool(false)),
            pool().set("execution_risk", personal().get("execution_risk").unwrap().clone()),
            personal().set("execution_risk", Json::object()),
            personal().set("allocations", Json::array(vec![])),
        ] {
            assert!(load(&store, &doc).is_err(), "invalid ownership accepted: {doc:?}");
        }
    }

    #[test]
    fn inspection_does_not_transfer_a_retired_approval() {
        let (store, request) = fixture();
        approve_lane(&store,"example",1,"binance",Product::Spot,Digest::of_json(&pool()),true).unwrap();
        let doc = personal();
        let private = load(&store, &doc).unwrap();
        let view = inspect_live(&private, &doc).unwrap();
        assert_eq!(view.str_field("manual_operator"), Ok("private-operator"));
        assert_eq!(view.str_field("funding_source"), Ok("desk-tickets"));
        assert_eq!(view.get("capital_management"), None);
        assert!(authorize_live(&store, &request, &private).is_err());
        assert!(capital_access::issue(&private, &Json::object(), || panic!("opened store"))
            .unwrap_err().to_string().contains("DELEGATION_NOT_AUTHORIZED"));
        assert!(capital_access::authenticate(&private, &"0".repeat(64))
            .unwrap_err().to_string().contains("DELEGATION_NOT_AUTHORIZED"));
        let rewritten = doc.set("order_deadline_ns", Json::int(500001));
        assert!(inspect_live(&private, &rewritten).is_err());
    }

    fn plan(store: &Store, lane: &ServiceConfig) -> crate::supervisor::SupervisorConfig {
        let root = &store.path;
        let file = root.join("supervisor.json");
        let mut components = Json::object();
        for name in lane.required_components() {
            let program = match name {
                "service" => "myrmeon-trading-service",
                "worker" => "myrmeon-strategy-worker",
                "reader" => "myrmeon-reader",
                "journal" => "myrmeon-journal",
                _ => unreachable!(),
            };
            components = components.set(name, Json::object().set("log", Json::str("unused"))
                .set("config", Json::str(root.join(format!("{name}.json")).to_str().unwrap()))
                .set("program", Json::str(root.join(format!("{program}{}", std::env::consts::EXE_SUFFIX)).to_str().unwrap())));
        }
        let doc = Json::object().set("mode",Json::str("LIVE")).set("product_lane",Json::Bool(true))
            .set("scope",Json::str(lane.scope.as_str())).set("work_dir",Json::str(root.to_str().unwrap()))
            .set("boot_file",Json::str(lane.boot_file.to_str().unwrap())).set("token",Json::str(&lane.token))
            .set("control_token",Json::str(&lane.control_token)).set("control_addr",Json::str(&lane.bind))
            .set("report_path",Json::str(root.join("supervisor-report.json").to_str().unwrap()))
            .set("components", components).set("scenario",Json::array(vec![]));
        jsonutil::save(&file, &doc).unwrap();
        crate::supervisor::SupervisorConfig::load(&file).unwrap()
    }

    #[test]
    fn static_strategy_keeps_its_reviewed_artifact_but_cannot_arm_a_live_ticket() {
        use myrmeon_core::{ids::StrategyId, strategy::ExecutionAuthorization};
        let (store, _) = fixture();
        let grant = ExecutionAuthorization::new("operator-a",StrategyId::new("single-order").unwrap(),
            "1", Digest::of(b"manifest"),500000,1).unwrap().to_json()
            .set("program_digest",Json::str(Digest::of(b"program").hex()))
            .set("expires_at_ns",Json::int(1234567));
        let original = personal().set("ready_file",Json::str(store.path.join("service-ready.json").to_str().unwrap()))
            .set("allocations", Json::array(vec![]))
            .set("execution_risk", Json::object().set("account_watch",Json::Bool(true))
                .set("manual_operator",Json::str("operator-a")))
            .set("execution_authorizations", Json::array(vec![grant.clone()]));
        let strategy = load(&store, &original).unwrap();
        assert!(strategy.personal_books() && !strategy.has_manual_book());
        assert_eq!(strategy.required_components(), ["journal","service","reader","worker"]);
        use crate::supervisor::check_live_components;
        let mut cfg = plan(&store, &strategy);
        check_live_components(&cfg, &strategy, &store.path, false).unwrap();
        for name in strategy.required_components() {
            let mut changed = cfg.clone();
            changed.components.get_mut(name).unwrap().config = store.path.join("other.json");
            assert!(check_live_components(&changed, &strategy, &store.path, false).is_err());
            changed.components.remove(name);
            assert!(check_live_components(&changed, &strategy, &store.path, false).is_err());
        }
        cfg.components.remove("worker");
        check_live_components(&cfg, &strategy, &store.path, true).unwrap();
        let forged = original.clone().set("execution_authorizations", Json::array(vec![
            grant.clone().set("strategy_id", Json::str("desk-tickets"))]));
        assert!(load(&store, &forged).err().unwrap().to_string().contains("REINITIALIZE_REQUIRED"));
        let ticket = original.set("execution_authorizations", Json::array(vec![
            grant.set("single_execution", Json::object().set("id",Json::str("order"))
                .set("principal",Json::str("private-operator")))]));
        assert!(load(&store, &ticket).err().unwrap().to_string().contains("REINITIALIZE_REQUIRED"));
    }

    fn delegation() -> Json {
        Json::parse(r#"{"principal":"private-operator","grant_id":"owner","grant_generation":1,
            "task_id":"desktop","manage":true,"use_contracts":false,"risk_select":false,
            "allocation_ids":["desk-tickets"],"instruments":["BTCUSDT"]}"#).unwrap()
            .set("expires_at_ms", Json::int(jsonutil::now_ns() / 1_000_000 + 120000))
    }

    #[test]
    fn t25_live_manual_cannot_delegate() {
        let (store, request) = fixture();
        let private = load(&store, &personal()).unwrap();
        let input = Json::object().set("capability", delegation())
            .set("service_config", request.get("service_config").unwrap().clone()).canonical_bytes();
        assert!(capital_operator_command("delegate", input.as_slice())
            .unwrap_err().to_string().contains("DELEGATION_NOT_AUTHORIZED"));
        assert!(capital_access::authenticate(&private, &"0".repeat(64))
            .unwrap_err().to_string().contains("DELEGATION_NOT_AUTHORIZED"));
    }

    #[test]
    fn controlled_spot_requires_confirmed_slot_and_exact_lane() {
        use myrmeon_core::{ids::StrategyId, strategy::ExecutionAuthorization};
        let store = test_store("controlled-capital");
        apply(&store, &put("synthetic", "create", 0, "7819", CONTROLLED)).unwrap();
        let grant = ExecutionAuthorization::new("operator-a", StrategyId::new("opening").unwrap(),
            "1", Digest::of(b"manifest"), 500000, 1).unwrap().to_json();
        let doc = personal().set("mode", Json::str(CONTROLLED))
            .set("domain", personal().get("domain").unwrap().clone()
                .set("account", Json::str("synthetic")))
            .set("venue", Json::parse(r#"{"adapter":"BINANCE_NATIVE_LOOPBACK","addr":"127.0.0.1:3333",
                "ca_der":"not-opened","credential_ref":"synthetic","credential_revision":1}"#).unwrap())
            .set("allocations", Json::array(vec![]))
            .set("execution_risk", Json::object().set("account_watch", Json::Bool(true))
                .set("manual_operator", Json::str("operator-a")))
            .set("execution_authorizations", Json::array(vec![grant]));
        let lane = load(&store, &doc).unwrap();
        let binding = |lane: &ServiceConfig| capital::capital_credential_binding_in(&store, lane);
        assert!(binding(&lane).is_err());
        let lease = lane.live_credential_ref().unwrap().load_bound(
            &store, "binance", Product::Spot, Reference::live_owner(&lane).hex(),
        ).unwrap();
        assert!(lease.confirm("7820").is_err());
        assert!(binding(&lane).is_err());
        lease.confirm("7819").unwrap();
        let current = binding(&lane).unwrap();
        assert_eq!(current, myrmeon_core::core::IndependentSpotEvidence::controlled_binding(
            7819, 1, Digest::of_json(&doc),
        ));
        capital::check_controlled_review(&store, current);
        let changed = load(&store, &doc.set("order_deadline_ns", Json::int(500001))).unwrap();
        assert_ne!(current, binding(&changed).unwrap());
        drop(lease);
        apply(&store, &lifecycle("synthetic", "revoke", 1)).unwrap();
        assert!(binding(&lane).is_err());
    }

    fn controlled_fixture() -> Json {
        personal().set("mode", Json::str("LIVE_CONTROLLED"))
            .set("allocations", Json::array(vec![])).set("execution_risk", Json::object())
            .set("venue",Json::object().set("adapter",Json::str("BINANCE_NATIVE_LOOPBACK"))
                .set("addr",Json::str("127.0.0.1:3333")).set("ca_der",Json::str("test"))
                .set("fixture_credentials",Json::str("not-opened")))
    }

    #[cfg(feature="capital-controlled-fixtures")]
    #[test]
    fn t25_controlled_fixture_bearer_cannot_cover_desk_authority() {
        use myrmeon_core::capital::{CapitalAction, CapitalCommand};
        let (store, _) = fixture();
        let open = || Ok(Store { path: store.path.clone() });
        let original = controlled_fixture()
            .set("boot_file",Json::str(store.path.join("boot").to_str().unwrap()))
            .set("capital_fixture_authority_dir",Json::str(store.path.to_str().unwrap()));
        let lane = load(&store, &original).unwrap();
        let issued = capital_access::issue(&lane, &delegation(), open).unwrap();
        let token = issued.str_field("token").unwrap();
        let cap = capital_access::authenticate_in(&lane, token, open).unwrap();
        let different = load(&store, &original.clone().set("order_deadline_ns", Json::int(500001))).unwrap();
        assert!(capital_access::authenticate_in(&different, token, open).is_err());
        let command = Json::parse(r#"{"command_id":"authorize","action":"AUTHORIZE",
            "grant_id":"owner","grant_generation":1,"principal":"private-operator",
            "principal_limit":"50","instruments":["BTCUSDT"],
            "task_limits":{"desktop":{"max_principal":"50","allow_additional_principal":false}}}"#).unwrap()
            .set("credential_binding",Json::str(Digest::of_json(&original).hex()))
            .set("expires_at_ms",issued.get("expires_at_ms").unwrap().clone());
        let source = Json::parse(r#"{"schema":"myrmeon-desk-principal/1","book":"desk-tickets",
            "venue":"binance","product":"SPOT","mode":"LIVE_CONTROLLED","account":"example",
            "settlement_asset":"USDT","rule":"REVOLVING","rotation_tasks":[],
            "strategies_by_task":{"desktop":["A"]}}"#).unwrap();
        let covers = |doc: &Json| {
            let CapitalAction::Authorize(grant) = CapitalCommand::from_json(doc).unwrap().action else { unreachable!() };
            cap.covers(&grant)
        };
        assert!(covers(&command));
        assert!(!covers(&command.set("principal_source",source)));
    }

    #[test]
    fn delegated_access_requires_an_isolated_loopback_fixture() {
        let (store, _) = fixture();
        let controlled = controlled_fixture();
        let eligible = |doc: &Json| load(&store, doc).and_then(|lane| capital_access::require_delegable_source(&lane));
        assert!(eligible(&controlled).is_err());
        let bound = controlled.set("capital_fixture_authority_dir",Json::str(store.path.to_str().unwrap()));
        assert_eq!(eligible(&bound).is_ok(), cfg!(feature="capital-controlled-fixtures"));
        assert!(eligible(&bound.clone().set("capital_management", Json::Bool(true))).is_err());
        assert!(eligible(&bound.set("bind",Json::str("0.0.0.0:1111"))).is_err());
    }

    #[test]
    fn used_slot_does_not_accept_a_different_approval() {
        let (store, _) = fixture();
        let original = personal().set("order_deadline_ns", Json::int(500001));
        let lane = load(&store, &original).unwrap();
        let owner = Reference::live_owner(&lane).hex();
        let key = lane.live_credential_ref().unwrap();
        let open = |doc: &Json| key.load_in(&store,"binance",Product::Spot,owner.clone(),Some(Digest::of_json(doc)));
        approve_lane(&store,"example",1,"binance",Product::Spot,Digest::of_json(&original),true).unwrap();
        let lease = open(&original).unwrap();
        assert!(lease.can_write);
        lease.confirm("44").unwrap();
        drop(lease);
        assert!(open(&personal()).is_err());
        apply(&store,&lifecycle("example","revoke",1)).unwrap();
        assert!(!open(&original).unwrap().can_write);
        assert!(open(&personal()).is_err());
    }
}

#[cfg(feature = "polymarket-native")]
#[test]
fn empty_legacy_wallet_handoff_preserves_other_accounts_and_invalidates_old_approval() {
    use crate::polymarket::{clob::tests::controlled_wallet_snapshot, signing::eoa_address, wallet::Wallet};
    let store = test_store("poly-handoff");
    let key = k256::ecdsa::SigningKey::from_slice(&[0x11; 32]).unwrap();
    let signer = eoa_address(&key);
    let fixture = Json::parse(include_str!("../../tests/fixtures/polymarket-wallet-sdk.json")).unwrap();
    let expected = fixture.get("examples").unwrap().as_array().unwrap().iter()
        .find(|row| row.str_field("wallet") == Ok("BEACON_DEPOSIT")).unwrap();
    let wallet = Wallet::bind(signer, expected.str_field("funder").unwrap().parse().unwrap()).unwrap();
    assert_ne!(wallet.signer, wallet.funder);
    let material = SecretJson(Json::object()
        .set("private_key", Json::str(format!("0x{}", "11".repeat(32))))
        .set("api_key", Json::str("00000000-0000-0000-0000-000000000000"))
        .set("api_secret", Json::str("cHVibGljLWZpeHR1cmUtb25seQ=="))
        .set("passphrase", Json::str("public-fixture-only")));

    let registered = setup::save_polymarket_wallet(&store, "poly-fixture", 0, &material.0, wallet, false).unwrap();

    assert_eq!(registered.int_field("revision"), Ok(1));
    apply(&store, &put("other", "other-account", 0, "42", CONTROLLED)).unwrap();
    let name = "poly-fixture";
    let service = store.path.join("service.json");
    let path = store.path.join("status.json");
    let doc = Json::object().set("mode",Json::str("LIVE")).set("capital_management",Json::object())
        .set("venue",Json::object().set("credential_ref",Json::str(name)).set("credential_revision",Json::int(1)))
        .set("status_file",Json::str(path.to_str().unwrap()));
    jsonutil::save_durable(&service,&doc).unwrap();
    let hash = Digest::of_json(&doc);
    commit_approval(&store,name,1,"polymarket",Product::PredictionClaim,hash,true,
        Some((service.to_str().unwrap(),"risk"))).unwrap();
    let reference = Reference { id: name.into(), revision: 1 };
    let lease = reference.load_in(&store,"polymarket",Product::PredictionClaim,"owner".into(),Some(hash)).unwrap();
    lease.confirm(&format!("{:#x}",wallet.funder)).unwrap();
    lease.bind_live_origin(true,hash).unwrap();
    let before = store.read().unwrap();
    let mut state = Json::object().set("risk_domain",Json::str("risk"))
        .set("economic_restore_complete",Json::Bool(true)).set("reconciled_in_memory",Json::Bool(true))
        .set("unresolved_settlement",Json::Bool(false)).set("historical_order_read_pending",Json::Bool(false));
    for k in ["open_orders","archived_orders","fills","pending_events","gateway_claimed","journal_received","journal_durable"] {
        state=state.set(k,Json::int(0));
    }
    let empty = |scope| read_observed(Json::array(vec![])).set("coverage",Json::str(scope));
    let snapshot = controlled_wallet_snapshot(wallet,&key,true,true)
        .set("open_orders",empty("COMPLETE_OPEN_ORDERS")).set("positions",empty("COMPLETE_OPEN_POSITIONS"));
    let attempt = |v: &Json| setup::archive_empty_owner(&store,name,1,|_,_|Ok(v.clone()));
    jsonutil::save_durable(&path,&state).unwrap();
    assert!(attempt(&snapshot).is_err());
    drop(lease);
    for k in ["fills","pending_events","open_orders","archived_orders","gateway_claimed"] {
        jsonutil::save_durable(&path,&state.clone().set(k,Json::int(1))).unwrap();
        assert!(attempt(&snapshot).is_err());
    }
    jsonutil::save_durable(&path,&state).unwrap();
    for k in ["open_orders","positions","wallet_authority","private_authentication","balances","polygon_collateral"] {
        assert!(attempt(&snapshot.clone().set(k,read_unavailable("unavailable"))).is_err());
    }
    for k in ["open_orders","positions"] {
        assert!(attempt(&snapshot.clone().set(k,snapshot.get(k).unwrap().clone()
            .set("data",Json::array(vec![Json::object()])))).is_err());
    }
    assert!(store.read().unwrap().0.0 == before.0.0);
    let receipt = attempt(&snapshot).unwrap();
    assert_eq!(receipt.int_field("revision"), Ok(2));
    assert_eq!(receipt.bool_field("live_enabled"), Ok(false));
    assert!(attempt(&snapshot).is_err());
    assert!(reference.load_in(&store,"polymarket",Product::PredictionClaim,"owner".into(),Some(hash)).is_err());
    let after = store.read().unwrap();
    assert!(after.rows().unwrap()["other"] == before.rows().unwrap()["other"]);
    assert!(after.0.0.get("retired").unwrap().get("poly-fixture:1")==Some(&before.rows().unwrap()[name]));
    assert!(after.rows().unwrap()[name].get("binding")==before.rows().unwrap()[name].get("binding"));
    let next = Reference { id:name.into(), revision:2 };
    let fresh = Digest::of(b"new approved opening");
    assert!(next.load_in(&store,"polymarket",Product::PredictionClaim,"fresh".into(),Some(fresh)).is_err());
    authorize_revision(&store,name,2,"polymarket",Product::PredictionClaim,fresh).unwrap();
    let new = next.load_in(&store,"polymarket",Product::PredictionClaim,"fresh".into(),Some(fresh)).unwrap();
    assert_eq!(new.wallet,Some(wallet));
    new.confirm(&format!("{:#x}",wallet.funder)).unwrap();
    new.bind_live_origin(true,fresh).unwrap();
}

#[test]
fn rv2_indexed_independent_frontier_refuses_rollback_and_survives_replacement() {
    let store = test_store("rv2-independent-bound");
    apply(&store, &put("rv2", "create", 0, "60438", CONTROLLED)).unwrap();
    let mut reference = Reference { id: "rv2".into(), revision: 1 };
    let lease = reference.load_bound(&store, "binance", Product::Spot, "owner".into()).unwrap();
    lease.confirm("60438").unwrap();
    let marker = |event, end| Json::object().set("event", Json::int(event))
        .set("end_exclusive", Json::int(end)).set("opening", Json::str("unchanged-origin"))
        .set("seed", Json::str("original-history"));
    let first = marker(6, 100);
    let second = marker(7, 200);
    assert!(!lease.has_native_frontier);
    lease.check_client_frontier(None, None).unwrap();
    lease.check_client_frontier(None, Some(&first)).unwrap();
    lease.check_client_frontier(None, Some(&first)).unwrap();
    assert!(lease.check_client_frontier(None, Some(&second)).is_err());
    assert!(lease.check_client_frontier(Some(&first), Some(&marker(8, 100))).is_err());
    let changed = second.clone().set("seed", Json::str("different-history"));
    assert!(lease.check_client_frontier(Some(&first), Some(&changed)).is_err());
    lease.check_client_frontier(Some(&first), Some(&second)).unwrap();
    assert!(lease.check_client_frontier(Some(&first), Some(&first)).is_err());
    assert!(lease.check_client_frontier(Some(&second), Some(&first)).is_err());
    assert!(lease.check_client_frontier(None, None).is_err());
    drop(lease);
    apply(&store, &lifecycle("rv2", "revoke", 1)).unwrap();
    let disabled = reference.load_bound(&store, "binance", Product::Spot, "owner".into()).unwrap();
    assert!(disabled.has_native_frontier);
    assert!(disabled.check_client_frontier(Some(&second), Some(&marker(9, 300))).is_err());
    drop(disabled);
    apply(&store, &put("rv2", "replacement", 2, "60438", CONTROLLED)).unwrap();
    reference.revision = 3;
    let next = reference.load_bound(&store, "binance", Product::Spot, "owner".into()).unwrap();
    assert!(next.has_native_frontier);
    next.check_client_frontier(Some(&second), Some(&second)).unwrap();
    assert!(next.check_client_frontier(Some(&first), Some(&first)).is_err());
    assert!(!status(&store).unwrap().canonical_string().contains("original-history"));
    drop(next);
    assert_eq!(store.path.parent(), Some(std::env::temp_dir().as_path()));
    std::fs::remove_dir_all(store.path).unwrap();
}
