//! Read-only comparison of a parent-witnessed Spot transfer. No Service,
//! Journal client, permission publisher or Gateway exists in this process.
use super::*;
use std::io::Read;

#[test]
#[ignore = "synthetic Spot desk only, run with check_desk_funding.py"]
fn rv1_transfer_observer() {
    if let Some(file) = std::env::var_os("MYRMEON_TEST_TRANSFER_OPENING") {
        let cfg = ServiceConfig::load(std::path::Path::new(&file)).unwrap();
        assert_eq!(cfg.mode, Mode::LiveControlled);
        assert_eq!(cfg.product, Product::Spot);
        assert!(cfg.account.starts_with("fixture-"));
        assert_eq!(cfg.venue_name, "binance");
        assert_eq!(cfg.instrument, "BTCUSDT");
        let mut core = configured_core(&cfg, &TimelineId::new(cfg.timeline.clone()).unwrap()).unwrap();
        install_opening_state(&cfg, &mut core).unwrap();
        assert_eq!(core.financial_revision(), 0);
        println!("TRANSFER_OPENING {}", core.recovery_image().unwrap().canonical_string());
        return;
    }

    // Parent holds the original digest across writer and database removal.
    // Check bytes before parsing any old configuration or event.
    let pin = std::env::var("MYRMEON_TEST_TRANSFER_DIGEST").unwrap();
    let mut bytes = Vec::new();
    std::io::stdin().take(1_048_577).read_to_end(&mut bytes).unwrap();
    if bytes.is_empty() || bytes.len() > 1_048_576 || Digest::of(&bytes).hex() != pin {
        println!("TRANSFER_REFUSED ORIGINAL_REQUIRED");
        return;
    }
    let doc = Json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
    let opening = doc.get("opening").unwrap();
    let events: Vec<_> = doc.get("events").unwrap().as_array().unwrap().iter()
        .map(|row| DomainEvent::from_json(row).unwrap()).collect();
    assert_eq!(events.len(), 13);
    let fill = Digest::parse_hex(doc.str_field("source_fill").unwrap()).unwrap();
    assert_eq!(events[8].fill_ref, Some(fill));
    let new_core = || EconomicCore::from_recovery_image(opening.clone()).unwrap();
    let mut direct = new_core();
    let desc = &direct.config().descriptor;
    assert_eq!(desc.mode, Mode::LiveControlled);
    assert_eq!(desc.product, Product::Spot);
    assert!(desc.account.as_str().starts_with("fixture-"));
    assert_eq!(desc.account.as_str(), doc.str_field("account").unwrap());
    let mut restored = Vec::new();
    let mut snapshots = Vec::new();
    for (i, event) in events.iter().enumerate() {
        assert_eq!(event.sequence, (i + 1) as u64);
        assert_eq!(event.stream_epoch, 1);
        direct.replay_event(event).unwrap();
        assert_eq!(direct.financial_revision(), event.financial_revision);
        snapshots.push(direct.semantic_digest());
        if i >= 10 {
            assert_eq!(direct.financial_revision(), (i - 1) as u64);
            assert_eq!(direct.capital().grant().unwrap().revoked, i == 12);
            assert_eq!(direct.capital().confirmed_grant().is_some(), i < 12);
            assert_eq!(direct.capital().position_transfers().count(), usize::from(i >= 11));
            let lot = |name: &str, qty: &str, basis: &str, fee: &str| {
                let book = direct.ledger().strategy(&StrategyId::new(name).unwrap()).unwrap();
                assert_eq!(book.lots.len(), 1);
                let item = book.lots.iter().next().unwrap();
                assert_eq!(item.fill_ref, Some(fill));
                assert_eq!(item.asset.as_str(), "BTC");
                assert_eq!(item.qty.to_canonical(), qty);
                assert_eq!(item.cost.to_canonical(), basis);
                assert_eq!(item.open_entry_fee().unwrap().to_canonical(), fee);
            };
            if i == 10 {
                lot("desk-tickets", "0.1", "10.1", "0.00000001");
            } else {
                lot("desk-tickets", "0.04", "4.04", "0.00000001");
                lot("B", "0.06", "6.06", "0");
            }
            restored.push((i, direct.recovery_image().unwrap()));
        }
    }

    // Compare a contiguous batch and each valid boundary around the lost reply.
    let mut batch = new_core();
    assert_eq!(batch.replay_events(&events).unwrap().applied, 13);
    assert_eq!(batch.semantic_digest(), direct.semantic_digest());
    let duplicate = batch.replay_events(&events[11..]).unwrap();
    assert_eq!((duplicate.applied, duplicate.duplicates), (0, 2));
    assert_eq!(batch.semantic_digest(), direct.semantic_digest());
    for (cut, image) in restored {
        let mut core = EconomicCore::from_recovery_image(image).unwrap();
        assert_eq!(core.semantic_digest(), snapshots[cut]);
        // A restored image retains its head identity, not the old replay cache.
        let head = core.replay_events(&events[cut..=cut]).unwrap();
        assert_eq!((head.applied, head.duplicates), (0, 1));
        assert_eq!(core.semantic_digest(), snapshots[cut]);
        for i in cut + 1..events.len() {
            core.replay_event(&events[i]).unwrap();
            assert_eq!(core.semantic_digest(), snapshots[i]);
        }
        assert_eq!(core.semantic_digest(), direct.semantic_digest());
        assert!(core.capital().confirmed_grant().is_none());
    }
    let mut missing = new_core();
    missing.replay_events(&events[..10]).unwrap();
    let before = missing.semantic_digest();
    assert!(missing.replay_event(&events[11]).is_err());
    assert_eq!(missing.semantic_digest(), before);
    println!("TRANSFER_VERIFIED cuts=11,12,13 held=0.04/4.04/0.00000001 B=0.06/6.06/0 revoked=true state={}",
             direct.semantic_digest().hex());
}
