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
fn unused_approval_replacement_is_atomic_and_never_overwrites_ownership() {
    let store = test_store("unused-grant");
    let name = "example";
    apply(&store,&put(name,"create",0,"44","LIVE")).unwrap();
    let request = Json::object().set("account_id",Json::str(name)).set("expected_revision",Json::int(1));
    verify_live(&store,&request,|_,_|Ok("44".into())).unwrap();
    let old = Digest::of(b"unused");
    let new = Digest::of(b"replacement");
    approve_lane(&store,name,1,"binance",Product::Spot,old,true).unwrap();
    let replace = |prior: Digest| commit_approval(&store,name,1,"binance",Product::Spot,new,true,Some((&prior.hex(),None)),None);
    let key = Reference { id:name.into(),revision:1 };
    let lease=key.load_in(&store,"binance",Product::Spot,"original".into(),Some(old)).unwrap();
    assert!(replace(old).is_err());
    drop(lease);
    assert!(replace(Digest::ZERO).is_err());
    let snapshot=store.read().unwrap();
    let row=&snapshot.rows().unwrap()[name];
    assert!(unused::unused(&row.clone().set("live_origin",Json::str(old.hex())),1,&old.hex()).is_err());
    assert!(unused::unused(&row.clone().set("owner",Json::str("busy")),1,&old.hex()).is_err());
    assert!(unused::unused(row,2,&old.hex()).is_err());
    replace(old).unwrap();
    assert!(replace(old).is_err());
    assert!(key.load_in(&store,"binance",Product::Spot,"original".into(),Some(old)).is_err());
    let replacement=key.load_in(&store,"binance",Product::Spot,"new".into(),Some(new)).unwrap();
    replacement.confirm("44").unwrap();
    drop(replacement);
    assert!(replace(new).is_err());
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
        if std::env::var("MYRMEON_TEST_APPROVED_ORIGINAL").as_deref() == Ok("1") {
            let lane = crate::service::ServiceConfig::load(&root.join("expired.json")).unwrap();
            assert_eq!(lane.account, "mock");
            assert_eq!(lane.product, Product::PredictionClaim);
            assert_eq!(lane.venue_name, "polymarket");
            assert_eq!(lane.live_credential_ref().unwrap().revision, 1);
            let origin = Json::array(["logical_run","timeline","domain","base","quote","balances",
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
        if std::env::var("MYRMEON_TEST_APPROVED_ORIGINAL").as_deref() != Ok("1") {
            let binding = unused::ticket_binding(row, 1, &Digest::of_json(&old).hex(), "mock").unwrap();
            let events = if old.get("execution_authorizations").and_then(Json::as_array).is_some_and(|items| !items.is_empty()) {
                let rows = refused_events(binding);
                unused::rejected_ticket(&old, binding, &rows, jsonutil::now_ns()).unwrap();
                rows
            } else {
                let rows = personal_refusals();
                unused::rejected_personal(&old, &rows).unwrap();
                rows
            };
            jsonutil::save(&root.join("rejected.json"), &Json::array(events)).unwrap();
        }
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
    fn owner_and_original_document_are_independent() {
        let (store, request) = fixture();
        let current = load(&store, &personal()).unwrap();
        let prior = personal().set("capital_management", Json::Bool(false));
        let legacy = load(&store, &prior).unwrap();
        let dedicated = load(&store, &pool()).unwrap();
        assert!(current.personal_order_owner() && legacy.personal_order_owner());
        assert!(!dedicated.personal_books());
        assert_eq!(Reference::live_owner(&legacy), Reference::live_owner(&current));
        assert_ne!(Reference::live_owner(&legacy), Reference::live_owner(&dedicated));
        assert_eq!(legacy.live_config_digest, Some(Digest::of_json(&prior)));
        assert_ne!(legacy.live_config_digest, current.live_config_digest);
        for doc in [prior, pool()] {
            let config = load(&store, &doc).unwrap();
            assert!(authorize_live(&store, &request, &config).is_err(), "legacy draft approved");
        }
        let config = load(&store, &personal()).unwrap();
        authorize_live(&store, &request, &config).unwrap();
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
    fn pool_inspection_requires_its_own_original_approval() {
        let (store, request) = fixture();
        let doc = pool();
        let lane = load(&store, &doc).unwrap();
        assert!(inspect_live(&store, &lane, &doc).is_err());
        approve_lane(&store,"example",1,"binance",Product::Spot,Digest::of_json(&doc),true).unwrap();
        let view = inspect_live(&store, &lane, &doc).unwrap();
        assert_eq!(view.str_field("funding_source"), Ok("UNALLOCATED"));
        assert_eq!(view.get("manual_operator"), Some(&Json::Null));
        assert_eq!(view.get("capital_management"), None);
        assert_eq!(lane.required_components(), ["journal","service","reader"]);
        let private = load(&store, &personal()).unwrap();
        let view = inspect_live(&store, &private, &personal()).unwrap();
        assert_eq!(view.str_field("manual_operator"), Ok("personal-order-v1"));
        assert_eq!(view.str_field("funding_source"), Ok("desk-tickets"));
        assert_eq!(private.required_components(), lane.required_components());
        assert!(authorize_live(&store, &request, &private).is_err());
        assert!(capital_access::issue(&private, &Json::object(), || panic!("opened store"))
            .unwrap_err().to_string().contains("DELEGATION_NOT_AUTHORIZED"));
        assert!(capital_access::authenticate(&private, &"0".repeat(64))
            .unwrap_err().to_string().contains("DELEGATION_NOT_AUTHORIZED"));
        let rewritten = doc.clone().set("order_deadline_ns", Json::int(500001));
        let other = load(&store, &rewritten).unwrap();
        assert!(inspect_live(&store, &other, &rewritten).is_err());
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
    fn static_operator_keeps_the_artifact_even_without_a_worker() {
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
        assert!(strategy.personal_books() && !strategy.personal_order_owner());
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
        let ticket = original.set("execution_authorizations", Json::array(vec![
            grant.set("single_execution", Json::object().set("id",Json::str("order"))
                .set("principal",Json::str("private-operator")))]));
        let lane = load(&store, &ticket).unwrap();
        assert_eq!(lane.required_components(), ["journal","service","reader"]);
        check_live_components(&cfg, &lane, &store.path, false).unwrap();
        assert_eq!(lane.live_grant_details().as_array().unwrap()[0].str_field("single_execution_id"),Ok("order"));
        assert_eq!(Reference::live_owner(&lane),Reference::live_owner(&strategy));
        assert!(load(&store, &ticket.set("capital_management",Json::Bool(true))).is_err());
    }

    #[test]
    fn only_known_single_sided_allocations_can_belong_to_a_rejected_stream() {
        let event = Json::parse(r#"{
            "schema":"myrmeon-capital-management/3","account":"example","venue":"binance","product":"SPOT",
            "settlement_asset":"USDT","authority_time_ms":1,
            "command":{"grant_id":"one","grant_generation":1,"command_id":"allocate","action":"ALLOCATE",
                "task_id":"desktop","allocation_id":"ticket","strategy_id":"desk-tickets","amount":"5",
                "allow_additional_principal":false},
            "effect":{"remaining_principal":"0","affected_allocations":[{"allocation_id":"ticket","task_id":"desktop",
                "strategy_id":"desk-tickets","principal":"5","allow_additional_principal":false,
                "reinvested_profit":"0","retained_profit":"0","profit_high_water":"0","settlement_sequence":0}]}
        }"#).unwrap();
        let domain = personal().get("domain").unwrap().clone();
        let check = |event: &Json| unused::legacy_refusal_event(event, &domain);
        check(&event).unwrap();
        assert!(check(&event.clone().set("schema",Json::str("myrmeon-capital-management/4"))).is_err());
        assert!(check(&event.clone().set("command",Json::object().set("action",Json::str("ALLOCATE")))).is_err());
        let effect = event.get("effect").unwrap().clone().set("source_debit",Json::str("5"));
        assert!(check(&event.clone().set("effect",effect)).is_err());
        let effect = event.get("effect").unwrap().clone();
        let row = effect.get("affected_allocations").unwrap().as_array().unwrap()[0].clone();
        assert!(check(&event.set("effect",effect.set("affected_allocations",Json::array(vec![
            row.set("retained_profit",Json::str("1"))])))).is_err());
    }

    fn delegation() -> Json {
        Json::parse(r#"{"principal":"private-operator","grant_id":"owner","grant_generation":1,
            "task_id":"desktop","manage":true,"use_contracts":false,"risk_select":false,
            "allocation_ids":["desk-tickets"],"instruments":["BTCUSDT"]}"#).unwrap()
            .set("expires_at_ms", Json::int(jsonutil::now_ns() / 1_000_000 + 120000))
    }

    #[test]
    fn t25_only_the_bound_original_pool_can_delegate() {
        let (store, request) = fixture();
        let open = || Ok(Store { path: store.path.clone() });
        let pool = pool().set("boot_file", Json::str(store.path.join("boot").to_str().unwrap()));
        let lane = load(&store, &pool).unwrap();
        let digest = Digest::of_json(&pool);
        assert!(capital_access::issue(&lane, &delegation(), open).is_err());
        approve_lane(&store,"example",1,"binance",Product::Spot,digest,true).unwrap();
        let owner = Reference::live_owner(&lane).hex();
        let lease = lane.live_credential_ref().unwrap()
            .load_in(&store,"binance",Product::Spot,owner,Some(digest)).unwrap();
        lease.confirm("44").unwrap();
        lease.bind_live_origin(true, Digest::of(b"pool-opening")).unwrap();
        drop(lease);
        let issued = capital_access::issue(&lane, &delegation(), open).unwrap();
        let token = issued.str_field("token").unwrap();
        assert!(capital_access::authenticate_in(&lane, token, open).is_ok());
        let changed = load(&store, &pool.set("order_deadline_ns", Json::int(500001))).unwrap();
        assert!(capital_access::issue(&changed, &delegation(), open).is_err());
        assert!(capital_access::authenticate_in(&changed, token, open).is_err());
        for doc in [personal(), personal().set("capital_management", Json::Bool(false))] {
            let private = load(&store, &doc).unwrap();
            let input = Json::object().set("capability", delegation())
                .set("service_config", request.get("service_config").unwrap().clone()).canonical_bytes();
            assert!(capital_operator_command("delegate", input.as_slice())
                .unwrap_err().to_string().contains("DELEGATION_NOT_AUTHORIZED"));
            assert!(capital_access::authenticate(&private, token)
                .unwrap_err().to_string().contains("DELEGATION_NOT_AUTHORIZED"));
        }
        apply(&store,&lifecycle("example","revoke",1)).unwrap();
        assert!(capital_access::issue(&lane, &delegation(), open).is_err());
        assert!(capital_access::authenticate_in(&lane, token, open).is_err());
    }

    fn controlled_pool() -> Json {
        pool().set("mode",Json::str("LIVE_CONTROLLED"))
            .set("venue",Json::object().set("adapter",Json::str("BINANCE_NATIVE_LOOPBACK"))
                .set("addr",Json::str("127.0.0.1:3333")).set("ca_der",Json::str("test"))
                .set("fixture_credentials",Json::str("not-opened")))
    }

    #[cfg(feature="capital-controlled-fixtures")]
    #[test]
    fn t25_controlled_pool_bearer_cannot_cover_desk_authority() {
        use myrmeon_core::capital::{CapitalAction, CapitalCommand};
        let (store, _) = fixture();
        let open = || Ok(Store { path: store.path.clone() });
        let original = controlled_pool()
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
            "principal_limit":"50","max_reinvest_bps":0,"instruments":["BTCUSDT"],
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
    fn controlled_pool_needs_an_isolated_loopback_fixture() {
        let (store, _) = fixture();
        let controlled = controlled_pool();
        assert!(load(&store, &controlled).is_err());
        let bound = controlled.set("capital_fixture_authority_dir",Json::str(store.path.to_str().unwrap()));
        assert_eq!(load(&store, &bound).is_ok(), cfg!(feature="capital-controlled-fixtures"));
        assert!(load(&store, &bound.set("bind",Json::str("0.0.0.0:1111"))).is_err());
    }

    #[test]
    fn used_slot_does_not_accept_a_copy_with_false_removed() {
        let (store, _) = fixture();
        let original = personal().set("capital_management", Json::Bool(false));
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

fn refused_events(binding: Digest) -> Vec<Json> {
    use myrmeon_core::{
        core::{cut_ref,proposal_for},
        event::{Action,DecisionReceipt,Disposition,DomainEvent,DomainEventType::*},
        ids::{ChannelId,DecisionKey,DecisionSlot,InstrumentId,LogicalRunId,Mode,RiskDomainId,ScopeId,StrategyId,TriggerKey,VenueId},
        strategy::StrategyManifest,
        time::{LogicalTime,MonoTime,TimelineId},
        Cash,Price,
    };
    use serde_json::json;
    let encode = |v: serde_json::Value| Json::parse(&v.to_string()).unwrap();
    let timeline = TimelineId::new("unused").unwrap();
    let run = LogicalRunId::new("demo").unwrap();
    let desk = StrategyId::new("desk-tickets").unwrap();
    let mut manifest = StrategyManifest::with_defaults("desk-tickets").unwrap();
    manifest.strategy_version = format!("v{}", &Digest::of(b"single").hex()[..24]);
    manifest.mode_compat = vec!["LIVE".into()];
    manifest.product_compat = vec![Product::PredictionClaim];
    let program = Json::object().set("fixture",Json::Bool(true));
    let definition = Json::object().set("instrument",Json::str("claim"))
        .set("manifest",manifest.to_json()).set("program",program.clone());
    let row = json!({"allocation_id":"original","strategy_id":"desk-tickets","task_id":"desktop","principal":"0.05",
        "allow_additional_principal":false,"reinvested_profit":"0","retained_profit":"0","profit_high_water":"0","settlement_sequence":0});
    let effect = json!({"remaining_principal":"0","affected_allocations":[row]});
    let posting = |command: Json, effect: Json| {
        encode(json!({"schema":"myrmeon-capital-management/1","account":"mock","venue":"polymarket",
            "product":"PREDICTION_CLAIM","settlement_asset":"pUSD","authority_time_ms":1}))
            .set("command", command.set("grant_id",Json::str("old")).set("grant_generation",Json::int(1)))
            .set("effect",effect)
    };
    let auth = posting(encode(json!({"command_id":"authorize","action":"AUTHORIZE","principal":"private-operator",
        "credential_binding":binding.hex(),"principal_limit":"0.05","expires_at_ms":2,"max_reinvest_bps":0,
        "instruments":["claim"],"task_limits":{"desktop":{"max_principal":"0.05","allow_additional_principal":false}}})),
        encode(json!({"remaining_principal":"0.05","affected_allocations":[]})));
    let alloc = posting(encode(json!({"command_id":"allocate","action":"ALLOCATE","task_id":"desktop",
        "allocation_id":"original","strategy_id":"desk-tickets","amount":"0.05","allow_additional_principal":false})),
        encode(effect.clone()));
    let contract = encode(json!({"allocation_id":"original","strategy_id":"desk-tickets","contract_id":"one","generation":1,
        "kind":"SINGLE_EXECUTION","execution_id":"single","expires_at_ms":2,"manifest_digest":manifest.digest().hex(),
        "program_digest":Digest::of_json(&program).hex(),"config_digest":Digest::of_json(&definition).hex()})).set("definition",definition);
    let activation = posting(encode(json!({"command_id":"activate","action":"ACTIVATE_CONTRACT"})).set("contract",contract),
        encode(effect).set("contract_id",Json::str("one")).set("contract_generation",Json::int(1)).set("execution_id",Json::str("single")));
    let trigger = TriggerKey {mode:Mode::Live,logical_run:run.clone(),scope:ScopeId::new("polymarket-claim").unwrap(),
        schedule_digest:Digest::of(b"schedule"),channel:ChannelId::new("book").unwrap(),canonical_occurrence_key:"cut".into()};
    let key = DecisionKey {strategy_id:desk.clone(),strategy_version:manifest.strategy_version,
        trigger_digest:trigger.digest(),predecessor_revision:0,decision_slot:DecisionSlot(0)};
    let receipt = DecisionReceipt {decision_key:key.as_string(),disposition:Disposition::Rejected {code:"LIMIT".into()},
        accepted_cursor:3,economic_revision:3,order_refs:vec![]};
    let proposal = proposal_for(key,trigger,cut_ref("polymarket-claim",1,&timeline).unwrap(),desk.clone(),run.clone(),1,0,
        vec![Action::BuyFakBudget {venue:VenueId::new("polymarket").unwrap(),instrument:InstrumentId::new("claim").unwrap(),
            product:Product::PredictionClaim,price:Price::parse("0.5").unwrap(),total:Cash::parse("0.05").unwrap()}]);
    let rejection = Json::object().set("code",Json::str("LIMIT")).set("decision_key",Json::str(&receipt.decision_key))
        .set("payload_digest",Json::str(proposal.payload_digest().hex())).set("receipt",receipt.to_json())
        .set("original_proposal",proposal.to_json());
    let stop = Json::object().set("reason",Json::str("closed")).set("auth_generation",Json::int(1));
    [auth,alloc,activation,rejection,stop].into_iter().enumerate().map(|(i,payload)| {
        let kind = match i { 3=>DecisionRejected,4=>StopEffective,_=>CapitalManagementInstalled };
        DomainEvent::issue(RiskDomainId::new("unused").unwrap(),1,i as u64+1,kind,payload,None,None,None,
            (i==3).then(||desk.clone()),run.clone(),1,(i as u64+1).min(3),vec![],
            LogicalTime::new(timeline.clone(),i as i64),MonoTime::new("fixture",i as i64),"economic-core").to_json()
    }).collect()
}

#[test]
fn a_different_rejection_cannot_retire_an_unactivated_book() {
    use myrmeon_core::event::DomainEvent;
    let grant = Json::parse(r#"{"schema":"myrmeon-strategy-execution-authorization/1","strategy_id":"single-order",
        "strategy_version":"v1","authorization_ref":"operator-test","auth_generation":1,"max_order_deadline_ns":100,
        "single_execution":{"principal":"private-operator","id":"single"},"expires_at_ns":2000000}"#).unwrap()
        .set("manifest_digest",Json::str(Digest::of(b"static").hex())).set("program_digest",Json::str(Digest::of(b"code").hex()));
    let service = Json::parse(r#"{"domain":{"account":"mock","risk_domain":"unused","venue":"polymarket",
        "product":"PREDICTION_CLAIM","instrument":"claim"},"quote":"pUSD","timeline":"unused","logical_run":"demo",
        "allocations":[],"execution_risk":{"account_watch":true,"manual_operator":"operator-test"}}"#).unwrap()
        .set("execution_authorizations",Json::array(vec![grant.clone()]));
    let binding = Digest::of(b"binding");
    let rows = refused_events(binding);
    let check = |events: &[Json]| unused::rejected_ticket(&service,binding,events,3_000_000);
    check(&rows).unwrap();
    assert!(unused::rejected_ticket(&service,Digest::ZERO,&rows,3_000_000).is_err());
    assert!(unused::rejected_ticket(&service,binding,&rows,1_999_999).is_err());
    for i in 0..5 {
        let mut incomplete = rows.clone();
        incomplete.remove(i);
        assert!(check(&incomplete).is_err());
    }
    let mut extra = rows.clone();
    extra.insert(2,rows[1].clone());
    assert!(check(&extra).is_err());
    let change = |i:usize, f:fn(&mut DomainEvent)| {
        let mut altered = rows.clone();
        let mut event = DomainEvent::from_json(&altered[i]).unwrap();
        f(&mut event);
        event.payload_digest = Digest::of_json(&event.payload);
        event.event_id = event.compute_event_id();
        altered[i] = event.to_json();
        assert!(check(&altered).is_err());
    };
    change(0,|e| {object(object(&mut e.payload).unwrap().get_mut("command").unwrap()).unwrap()
        .insert("expires_at_ms".into(),Json::int(4));});
    change(1,|e| {
        let p=object(&mut e.payload).unwrap();
        object(p.get_mut("command").unwrap()).unwrap().insert("allocation_id".into(),Json::str("A"));
        let Json::Array(books)=object(p.get_mut("effect").unwrap()).unwrap().get_mut("affected_allocations").unwrap() else {panic!()};
        object(&mut books[0]).unwrap().insert("allocation_id".into(),Json::str("A"));
    });
    change(2,|e| {
        let command=object(object(&mut e.payload).unwrap().get_mut("command").unwrap()).unwrap();
        object(command.get_mut("contract").unwrap()).unwrap().insert("expires_at_ms".into(),Json::int(4));
    });
    change(3,|e| e.strategy_instance=Some(myrmeon_core::ids::StrategyId::new("other").unwrap()));
    change(3,|e| e.payload=Json::object());
    change(4,|e| e.payload=Json::object());
    let active = service.clone().set("execution_authorizations",Json::array(vec![grant.set("expires_at_ns",Json::int(4_000_000))]));
    assert!(unused::rejected_ticket(&active,binding,&rows,3_000_000).is_err());
}

fn personal_refusals() -> Vec<Json> {
    use myrmeon_core::{
        core::{descriptor_for, EconomicCore, EconomicCoreConfig},
        ids::{AssetId, LogicalRunId, Mode, StrategyId},
        risk::CapitalAuthorization, time::{LogicalTime, MonoTime, TimelineId}, Cash, fixed::Bps,
    };
    let timeline = TimelineId::new("unused").unwrap();
    let quote = AssetId::new("pUSD").unwrap();
    let amount = Cash::parse("20").unwrap();
    let config = EconomicCoreConfig {
        descriptor: descriptor_for("personal-lane", "unused", Mode::Live, "polymarket", "mock", "claim",
            Product::PredictionClaim, &["claim", "pUSD"]).unwrap(),
        base: AssetId::new("claim").unwrap(), quote: quote.clone(), fee_bps: Bps(1000),
        limits: Default::default(), capital: CapitalAuthorization::fixed(amount),
        client_namespace: "demo".into(), logical_run: LogicalRunId::new("demo").unwrap(),
        next_client_ordinal: 1, order_deadline_ns: 1000, risk_contract_version: "risk/1".into(),
    };
    let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
    core.install_balance(&quote, amount).unwrap();
    core.allocate(&StrategyId::new("desk-tickets").unwrap(), &quote, amount).unwrap();
    let mut replay = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
    let request = Json::parse(r#"{
        "schema":"myrmeon-order-request/1","account_scope":"mock","book":"personal","origin":"PERSONAL",
        "authorization_generation":1,"policy_version":1,"deadline_ns":"2000","wait_policy":"UNTIL_DEADLINE",
        "order":{"venue":"polymarket","product":"PREDICTION_CLAIM","instrument":"claim","side":"BUY",
            "order_type":"GTC","price":"0.5","quantity_kind":"SHARES","quantity":"2","fee_upper_bps":1000}
    }"#).unwrap();
    for (n, id) in [(1, "first"), (3, "second")] {
        let terms = request.clone().set("request_id", Json::str(id));
        let ack = Json::object().set("request_id", Json::str(id))
            .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
        core.submit_personal_request(&terms, &ack, &LogicalTime::new(timeline.clone(), n),
            &MonoTime::new("test", n)).unwrap();
        core.reject_personal_request(id, "STALE", &LogicalTime::new(timeline.clone(), n+1),
            &MonoTime::new("test", n+1)).unwrap();
    }
    core.stop("closed", &LogicalTime::new(timeline, 5), &MonoTime::new("test", 5)).unwrap();
    let events = core.drain_events();
    replay.replay_events(&events).unwrap();
    assert_eq!(core.semantic_digest(), replay.semantic_digest());
    events.iter().map(|e| e.to_json()).collect()
}

#[test]
fn personal_retirement_requires_the_original_closed_request_pairs() {
    use myrmeon_core::event::DomainEvent;
    let service = Json::parse(r#"{"timeline":"unused","logical_run":"demo","domain":{"domain_id":"personal-lane",
        "risk_domain":"unused","account":"mock","venue":"polymarket","product":"PREDICTION_CLAIM"}}"#).unwrap();
    let rows = personal_refusals();
    let check = |events: &[Json]| unused::rejected_personal(&service, events);
    check(&rows).unwrap();
    assert!(check(&rows[..4]).is_err());
    for key in ["account_scope", "request_id", "book"] {
        let mut altered = rows.clone();
        let mut e = DomainEvent::from_json(&rows[1]).unwrap();
        let terms = e.payload.get("terms").unwrap().clone().set(key, Json::str("different"));
        e.payload = e.payload.set("terms_sha256", Json::str(Digest::of_json(&terms).hex())).set("terms", terms);
        e.payload_digest = Digest::of_json(&e.payload);
        e.event_id = e.compute_event_id();
        altered[1] = e.to_json();
        assert!(check(&altered).is_err());
    }
    // Both events carry the same malformed terms. Recompute every envelope
    // so only the historical decoder, not a stale hash, can reject the pair.
    for (key, value) in [
        ("policy_version", Json::int(0)),
        ("order", Json::object().set("venue",Json::str("polymarket")).set("product",Json::str("PREDICTION_CLAIM"))),
        ("unrecognized", Json::Bool(true)),
        ("wait_policy", Json::str("NO_WAIT")),
        ("deadline_ns", Json::str("02000")),
        ("request_id", Json::str("invalid id")),
    ] {
        let mut altered = rows.clone();
        for row in &mut altered[..2] {
            let mut event = DomainEvent::from_json(row).unwrap();
            let terms = event.payload.get("terms").unwrap().clone().set(key, value.clone());
            event.payload = event.payload.set("terms_sha256", Json::str(Digest::of_json(&terms).hex())).set("terms",terms);
            event.payload_digest = Digest::of_json(&event.payload);
            event.event_id = event.compute_event_id();
            *row = event.to_json();
        }
        assert!(check(&altered).is_err(), "retired malformed personal terms: {key}");
    }
    let mut pending = rows.clone();
    let mut stop = DomainEvent::from_json(&rows[4]).unwrap();
    stop.sequence = 4;
    stop.event_id = stop.compute_event_id();
    pending[3] = stop.to_json();
    assert!(check(&pending[..4]).is_err());
}
