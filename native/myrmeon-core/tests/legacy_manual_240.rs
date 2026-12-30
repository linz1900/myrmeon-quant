//! Bytes produced by the private 2.4.0 control, before any range or STOP format change.
use myrmeon_core::core::EconomicCore;
use myrmeon_core::event::DomainEvent;
use myrmeon_core::Json;

#[test]
fn pinned_manual_ticket_survives_full_replay_and_waiting_checkpoint() {
    let raw = include_str!("fixtures/manual-ticket-240.json");
    let doc = Json::parse(raw).unwrap();
    assert_eq!(doc.canonical_string(), raw);
    let events = doc.get("events").unwrap().as_array().unwrap().iter()
        .map(|r| DomainEvent::from_json(r).unwrap()).collect::<Vec<_>>();
    assert_eq!(events.len(), 5);
    let id = "fixture-gtc-001";
    for (key, skip) in [("opening", 0), ("waiting_checkpoint", 1)] {
        let mut core = EconomicCore::from_state_json(doc.get(key).unwrap()).unwrap();
        assert_eq!(core.config().client_namespace, "acct.run");
        assert_eq!(core.seq(), skip as u64);
        assert_eq!(core.orders().count(), 0);
        if skip == 1 {
            assert_eq!(core.personal_waiting(), [id]);
        }
        core.replay_events(&events[skip..]).unwrap();
        for restored in [
            EconomicCore::from_state_json(&core.to_state_json()).unwrap(),
            EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap(),
        ] {
            assert_eq!(restored.semantic_digest().hex(), doc.str_field("digest").unwrap());
            assert_eq!(restored.next_client_ordinal(), 2);
            assert_eq!(restored.personal_request(id).as_ref(), doc.get("expected_status"));
            let original = restored.personal_order_ref(id).unwrap();
            assert_eq!(original.client_order_id.as_str(), "acct.run-1");
            let order = restored.order_by_client_id("acct.run-1").unwrap();
            assert_eq!(order.id, original.logical_order_id);
            assert!(order.reserved_cash.is_positive());
            assert!(restored.personal_waiting().is_empty());
            assert_eq!(restored.pending_event_count(), 0);
        }
    }
}
