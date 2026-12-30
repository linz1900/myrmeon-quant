mod claim_fifo_tests {
    use super::cancel_binding_controls::{account, proposal};
    use super::*;
    use crate::event::ClaimPosition;

    fn cash(value: &str) -> Cash {
        Cash::parse(value).unwrap()
    }

    fn execution(
        f: &mut Fixture,
        ordinal: u32,
        side: Side,
        price: &str,
        height: u64,
        index: u64,
    ) -> VenueReport {
        let mut p = proposal(f, ordinal);
        let d = &f.core.config.descriptor;
        let limit = Price::parse(price).unwrap();
        p.actions = vec![Action::PlaceNative {
            venue: d.venue.clone(),
            instrument: d.instrument.clone(),
            product: d.product,
            side,
            price: limit,
            qty: Qty::parse("10").unwrap(),
            total_pusd: None,
            reduce_only: false,
            native_order: crate::native_order::NativeOrder {
                order_type: "GTC".into(),
                ..Default::default()
            },
        }];
        let receipt = f.core.admit(&p, &f.logical, &f.mono, Some(limit)).unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
        let order = &receipt.order_refs[0];
        let start = transport_start(f, order, u64::from(ordinal));
        f.core
            .install_transport_fact(&start, &f.logical, &f.mono)
            .unwrap();
        let trade = format!("137:0x{:064x}:{index}", 100 - ordinal);
        let mut row = fill_report(f, order, VenueReportKind::Filled, "10", price, "0", &trade);
        row.venue = order.venue.clone();
        row.instrument = order.instrument.clone();
        row.fee_asset = f.core.config.quote.clone();
        row.venue_order_id = format!("0x{:064x}", 7000 + ordinal);
        row.provenance = "polymarket:finalized-polygon-order:header-time".into();
        row.gross_quote = Some(limit.mul_qty_floor(row.qty).unwrap());
        row.claim_position = Some(ClaimPosition {
            height,
            log_index: index,
            block_hash: Digest::of(&height.to_be_bytes()),
        });
        row
    }

    fn buys(f: &mut Fixture) -> [VenueReport; 3] {
        // All timestamps coincide, transaction hashes run backwards and
        // block 11 starts a fresh sequence of log indices.
        [
            execution(f, 1, Side::Buy, "0.30", 10, 2),
            execution(f, 2, Side::Buy, "0.40", 10, 10),
            execution(f, 3, Side::Buy, "0.50", 11, 0),
        ]
    }

    fn page(rows: &[(&VenueReport, Side)]) -> ObservedVenueState {
        let trades = rows
            .iter()
            .map(|(r, side)| VenueTrade {
                claim_position: r.claim_position,
                gross_quote: r.gross_quote,
                instrument: Some(r.instrument.clone()),
                side: *side,
                fee_asset: Some(r.fee_asset.clone()),
                client_order_id: r.client_order_id.clone(),
                venue_order_id: r.venue_order_id.clone(),
                native_trade_id: r.native_trade_id.clone().unwrap(),
                qty: r.qty,
                price: r.price,
                fee: r.fee,
                at_ns: r.time.ticks_ns,
            })
            .collect();
        ObservedVenueState {
            trades,
            ..Default::default()
        }
    }

    fn book(f: &Fixture, pnl: &str, costs: &[&str]) {
        let b = f.core.ledger.strategy(&f.strategy).unwrap();
        assert_eq!(b.realized_pnl, cash(pnl));
        assert_eq!(
            b.lots.iter().map(|l| l.cost).collect::<Vec<_>>(),
            costs.iter().map(|c| cash(c)).collect::<Vec<_>>()
        );
    }

    fn checkpoint(f: &mut Fixture, replay: &mut EconomicCore) {
        let events = f.core.drain_events();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
        let state = f.core.to_state_json();
        f.core = EconomicCore::from_state_json(&state).unwrap();
        f.core =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(state, f.core.to_state_json());
    }

    #[test]
    fn c8_cross_order_late_buy_uses_proved_anchor_before_sale() {
        for delivery in [[0, 1, 2], [1, 2, 0], [2, 0, 1]] {
            let mut f = account(Mode::Live, Product::PredictionClaim, false);
            let mut replay = f.core.clone();
            let rows = buys(&mut f);
            for i in &delivery[..2] {
                f.core.apply_report(&rows[*i], &f.logical, &f.mono).unwrap();
            }
            checkpoint(&mut f, &mut replay);
            let last = &rows[delivery[2]];
            f.core.apply_report(last, &f.logical, &f.mono).unwrap();
            f.core.apply_report(last, &f.logical, &f.mono).unwrap();
            book(&f, "0", &["3", "4", "5"]);
            let events = f.core.drain_events();
            let event = &events[0];
            assert_eq!(event.event_type, DomainEventType::FillApplied);
            if delivery[2] != 2 {
                let anchor = EconomicCore::fill_key(&rows[delivery[2] + 1]).unwrap();
                assert_eq!(
                    event.payload.str_field("claim_fifo_before_v1").unwrap(),
                    anchor.hex()
                );
                let mut forged = event.clone();
                forged.payload = forged
                    .payload
                    .set("claim_fifo_before_v1", Json::str(Digest::ZERO.hex()));
                forged.payload_digest = Digest::of_json(&forged.payload);
                forged.event_id = forged.compute_event_id();
                let before = replay.semantic_digest();
                assert!(replay.replay_event(&forged).is_err());
                assert_eq!(before, replay.semantic_digest());
            } else {
                assert!(event.payload.get("claim_fifo_before_v1").is_none());
            }
            replay.replay_event(event).unwrap();
            let mut terminal = events[1].clone();
            assert_eq!(terminal.event_type, DomainEventType::OrderTerminal);
            let mut changed = last.clone();
            changed.claim_position.as_mut().unwrap().block_hash = Digest::of(b"fork");
            terminal.payload = terminal.payload.set("report", changed.to_json());
            terminal.payload_digest = Digest::of_json(&terminal.payload);
            terminal.event_id = terminal.compute_event_id();
            assert!(replay.replay_event(&terminal).is_err());
            replay.replay_events(&events[1..]).unwrap();
            let sale = execution(&mut f, 4, Side::Sell, "0.60", 12, 0);
            f.core.apply_report(&sale, &f.logical, &f.mono).unwrap();
            book(&f, "3", &["4", "5"]);
            checkpoint(&mut f, &mut replay);
        }
    }

    #[test]
    fn c8_receipt_before_a_settled_sale_stays_pending_across_restarts() {
        let mut f = account(Mode::Live, Product::PredictionClaim, false);
        let mut replay = f.core.clone();
        let [a, b, c] = buys(&mut f);
        let later = page(&[(&c, Side::Buy), (&b, Side::Buy)]);
        let got = f.core.reconcile(&later, &f.logical, &f.mono).unwrap();
        assert_eq!(
            got.installed_fills,
            vec![
                b.native_trade_id.clone().unwrap(),
                c.native_trade_id.clone().unwrap()
            ]
        );
        let sale = execution(&mut f, 4, Side::Sell, "0.60", 12, 1);
        f.core.apply_report(&sale, &f.logical, &f.mono).unwrap();
        book(&f, "2", &["5"]);
        checkpoint(&mut f, &mut replay);
        let sold = f.core.ledger.to_state_json();
        assert!(f.core.apply_report(&a, &f.logical, &f.mono).is_err());
        assert!(f.core.has_unresolved_settlement());
        assert_eq!(f.core.pending_fills.len(), 1);
        checkpoint(&mut f, &mut replay);
        let all = page(&[
            (&sale, Side::Sell),
            (&b, Side::Buy),
            (&a, Side::Buy),
            (&c, Side::Buy),
        ]);
        for _ in 0..2 {
            let result = f.core.reconcile(&all, &f.logical, &f.mono).unwrap();
            assert!(!result.can_send && result.installed_fills.is_empty());
            assert!(result
                .unresolved_fills
                .contains(a.native_trade_id.as_ref().unwrap()));
            assert_eq!(sold, f.core.ledger.to_state_json());
            book(&f, "2", &["5"]);
        }
        assert!(f.core.drain_events().is_empty());
    }

    #[test]
    fn c8_pending_sale_waits_for_earlier_claim_and_reconciles_in_chain_order() {
        let mut f = account(Mode::Live, Product::PredictionClaim, false);
        let mut replay = f.core.clone();
        let [a, b, c] = buys(&mut f);
        f.core.apply_report(&b, &f.logical, &f.mono).unwrap();
        let sale = execution(&mut f, 4, Side::Sell, "0.60", 12, 4);
        let mut unpaid = a.clone();
        unpaid.gross_quote = None;
        assert!(f.core.apply_report(&unpaid, &f.logical, &f.mono).is_err());
        assert!(f.core.apply_report(&sale, &f.logical, &f.mono).is_err());
        book(&f, "0", &["4"]);
        checkpoint(&mut f, &mut replay);
        let observed = page(&[(&c, Side::Buy), (&a, Side::Buy)]);
        let result = f.core.reconcile(&observed, &f.logical, &f.mono).unwrap();
        assert!(
            result.can_send && result.unresolved_fills.is_empty(),
            "{result:?}"
        );
        assert_eq!(result.installed_fills.len(), 3);
        book(&f, "3", &["4", "5"]);
        checkpoint(&mut f, &mut replay);
    }

    #[test]
    fn c8_forks_reused_logs_and_missing_live_proof_remain_unsettled() {
        for reason in ["fork", "reused", "missing"] {
            let mut f = account(Mode::Live, Product::PredictionClaim, false);
            let mut replay = f.core.clone();
            let [a, mut b, _] = buys(&mut f);
            f.core.apply_report(&a, &f.logical, &f.mono).unwrap();
            checkpoint(&mut f, &mut replay);
            match reason {
                "fork" => b.claim_position.as_mut().unwrap().block_hash = Digest::of(b"fork"),
                "reused" => {
                    b.claim_position = a.claim_position;
                    b.native_trade_id = Some(format!("137:0x{:064x}:2", 512));
                }
                _ => b.claim_position = None,
            }
            assert!(f.core.apply_report(&b, &f.logical, &f.mono).is_err());
            checkpoint(&mut f, &mut replay);
            let result = f
                .core
                .reconcile(&page(&[(&b, Side::Buy)]), &f.logical, &f.mono)
                .unwrap();
            assert!(!result.can_send && result.installed_fills.is_empty());
            assert_eq!(f.core.pending_fills.len(), 1);
            book(&f, "0", &["3"]);
        }
    }

    #[test]
    fn c8_independent_confirmation_must_match_the_booked_chain_position() {
        let mut f = account(Mode::Live, Product::PredictionClaim, false);
        let mut replay = f.core.clone();
        let booked = execution(&mut f, 1, Side::Buy, "0.30", 10, 2);
        f.core.apply_report(&booked, &f.logical, &f.mono).unwrap();
        checkpoint(&mut f, &mut replay);
        let mut conflicting = booked.clone();
        conflicting.claim_position.as_mut().unwrap().block_hash = Digest::of(b"other block");
        assert!(f
            .core
            .apply_report(&conflicting, &f.logical, &f.mono)
            .is_err());
        let events = f.core.drain_events();
        let fact = events
            .iter()
            .find(|e| e.payload.str_field("disposition") == Ok("FILL_CONFLICT"))
            .unwrap();
        let conflict = Digest::of_json(&fact.payload);
        replay.replay_events(&events).unwrap();
        let mut absent = booked.clone();
        absent.claim_position = None;
        for invalid in [absent, conflicting] {
            let confirmation = f.core.report_observation(&invalid, Some(Side::Buy));
            assert!(f
                .core
                .resolve_fill_conflict(
                    conflict,
                    &confirmation,
                    Digest::of(b"check"),
                    &f.logical,
                    &f.mono
                )
                .is_err());
            assert!(f.core.drain_events().is_empty());
        }
        let confirmation = f.core.report_observation(&booked, Some(Side::Buy));
        f.core
            .resolve_fill_conflict(
                conflict,
                &confirmation,
                Digest::of(b"check"),
                &f.logical,
                &f.mono,
            )
            .unwrap();
        checkpoint(&mut f, &mut replay);
    }

    #[test]
    fn c8_position_is_part_of_pending_and_settled_duplicate_identity() {
        for pending in [false, true] {
            for via_page in [false, true] {
                let mut f = account(Mode::Live, Product::PredictionClaim, false);
                let mut replay = f.core.clone();
                let mut row = execution(&mut f, 1, Side::Buy, "0.30", 10, 2);
                let mut first = row.clone();
                if pending {
                    first.gross_quote = None;
                }
                assert_eq!(
                    f.core.apply_report(&first, &f.logical, &f.mono).is_err(),
                    pending
                );
                checkpoint(&mut f, &mut replay);
                let ledger = f.core.ledger.to_state_json();
                row.claim_position.as_mut().unwrap().block_hash = Digest::of(b"fork");
                if via_page {
                    let result = f
                        .core
                        .reconcile(&page(&[(&row, Side::Buy)]), &f.logical, &f.mono)
                        .unwrap();
                    assert!(!result.can_send && result.installed_fills.is_empty());
                } else {
                    assert!(f.core.apply_report(&row, &f.logical, &f.mono).is_err());
                }
                assert!(f
                    .core
                    .account_observations
                    .disputed_fill(EconomicCore::fill_key(&row).unwrap()));
                checkpoint(&mut f, &mut replay);
                assert_eq!(ledger, f.core.ledger.to_state_json());
            }
        }
    }

    #[test]
    fn c8_earlier_sale_and_ambiguous_disposition_after_redemption_are_blocked() {
        for redeemed in [false, true] {
            let mut f = account(Mode::Live, Product::PredictionClaim, false);
            let mut replay = f.core.clone();
            let [a, b, c] = buys(&mut f);
            f.core.apply_report(&a, &f.logical, &f.mono).unwrap();
            f.core.apply_report(&c, &f.logical, &f.mono).unwrap();
            let sale = execution(
                &mut f,
                4,
                Side::Sell,
                "0.60",
                if redeemed { 12 } else { 10 },
                3,
            );
            if redeemed {
                let fact = Json::object()
                    .set("transaction_id", Json::str("a".repeat(64)))
                    .set(
                        "wallet",
                        Json::str("0x000000000000000000000000000000000000000a"),
                    )
                    .set(
                        "legs",
                        Json::array(vec![Json::object()
                            .set("instrument", Json::str("PM.YES"))
                            .set("burned_shares", Json::str("10"))
                            .set("collateral_asset", Json::str("pUSD"))
                            .set("received", Json::str("0"))
                            .set("fee_asset", Json::str("pUSD"))
                            .set("fee", Json::str("0"))
                            .set(
                                "owners",
                                Json::array(vec![Json::object()
                                    .set("strategy", Json::str(f.strategy.as_str()))
                                    .set("shares", Json::str("10"))]),
                            )]),
                    );
                f.core
                    .apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono)
                    .unwrap();
            }
            checkpoint(&mut f, &mut replay);
            let before = f.core.ledger.to_state_json();
            assert!(f.core.apply_report(&sale, &f.logical, &f.mono).is_err());
            if redeemed {
                assert!(f.core.apply_report(&b, &f.logical, &f.mono).is_err());
            }
            checkpoint(&mut f, &mut replay);
            assert_eq!(before, f.core.ledger.to_state_json());
            assert!(f.core.has_unresolved_settlement());
        }
    }

    #[test]
    fn c8_synthetic_controlled_fill_cannot_pass_pending_proof_in_an_empty_book() {
        let mut f = account(Mode::LiveControlled, Product::PredictionClaim, false);
        let mut replay = f.core.clone();
        let [mut positioned, mut synthetic, _] = buys(&mut f);
        positioned.gross_quote = None;
        synthetic.claim_position = None;
        synthetic.provenance = "sim".into();
        assert!(f
            .core
            .apply_report(&positioned, &f.logical, &f.mono)
            .is_err());
        checkpoint(&mut f, &mut replay);
        assert!(f
            .core
            .apply_report(&synthetic, &f.logical, &f.mono)
            .is_err());
        checkpoint(&mut f, &mut replay);
        let result = f
            .core
            .reconcile(&ObservedVenueState::default(), &f.logical, &f.mono)
            .unwrap();
        assert!(!result.can_send && result.installed_fills.is_empty());
        assert_eq!(f.core.pending_fills.len(), 2);
        book(&f, "0", &[]);
    }

    #[test]
    fn c8_reconcile_quarantines_both_competing_positions_before_posting() {
        for reason in [
            "fork",
            "reused-log",
            "reused-hash",
            "changed-proof",
            "changed-transaction-block",
            "changed-payment",
            "changed-fee",
        ] {
            let mut f = account(Mode::Live, Product::PredictionClaim, false);
            let mut replay = f.core.clone();
            let [a, mut b, c] = buys(&mut f);
            match reason {
                "fork" => b.claim_position.as_mut().unwrap().block_hash = Digest::of(b"fork"),
                "reused-log" => {
                    b.claim_position = a.claim_position;
                    b.native_trade_id = Some(format!("137:0x{:064x}:2", 512));
                }
                "reused-hash" => b.claim_position.as_mut().unwrap().height = 20,
                "changed-transaction-block" => {
                    b.native_trade_id = Some(format!("137:0x{:064x}:10", 99));
                    b.claim_position.as_mut().unwrap().height = 20;
                    b.claim_position.as_mut().unwrap().block_hash = Digest::of(b"another block");
                }
                "changed-payment" => {
                    b = a.clone();
                    b.gross_quote = Some(cash("3.01"));
                }
                "changed-fee" => {
                    b = a.clone();
                    b.fee = cash("0.01");
                }
                _ => {
                    b = a.clone();
                    b.claim_position.as_mut().unwrap().height = 20;
                    b.claim_position.as_mut().unwrap().block_hash = Digest::of(b"block-twenty");
                }
            }
            let mut tape = page(&[(&b, Side::Buy), (&c, Side::Buy), (&a, Side::Buy)]);
            let result = f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
            assert!(!result.can_send);
            assert_eq!(
                result.installed_fills,
                vec![c.native_trade_id.clone().unwrap()]
            );
            book(&f, "0", &["5"]);
            checkpoint(&mut f, &mut replay);
            for row in [&a, &b] {
                assert!(f
                    .core
                    .account_observations
                    .disputed_fill(EconomicCore::fill_key(row).unwrap()));
                assert!(f
                    .core
                    .order_by_client_id(&row.client_order_id)
                    .unwrap()
                    .fills
                    .is_empty());
                assert!(f.core.apply_report(row, &f.logical, &f.mono).is_err());
            }
            tape.trades.reverse();
            let repeated = f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
            assert!(!repeated.can_send && repeated.installed_fills.is_empty());
            assert!(f.core.drain_events().is_empty(), "{reason}");
            book(&f, "0", &["5"]);
        }
    }

    #[test]
    fn c8_conflicting_earlier_cost_blocks_a_later_sale_on_every_delivery() {
        let mut f = account(Mode::Live, Product::PredictionClaim, false);
        let mut replay = f.core.clone();
        let [a, b, _] = buys(&mut f);
        f.core.apply_report(&b, &f.logical, &f.mono).unwrap();
        let sale = execution(&mut f, 4, Side::Sell, "0.60", 12, 4);
        let mut fork = a.clone();
        fork.fee = cash("0.01");
        let mut tape = page(&[(&a, Side::Buy), (&fork, Side::Buy), (&sale, Side::Sell)]);
        for _ in 0..2 {
            let result = f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
            assert!(!result.can_send && result.installed_fills.is_empty());
            assert!(f
                .core
                .pending_fills
                .contains_key(&EconomicCore::fill_key(&sale).unwrap()));
            book(&f, "0", &["4"]);
            checkpoint(&mut f, &mut replay);
            tape.trades.reverse();
        }
    }

    #[test]
    fn c8_priced_duplicate_settles_on_first_page_in_either_order() {
        for reverse in [false, true] {
            let mut f = account(Mode::Live, Product::PredictionClaim, false);
            let mut replay = f.core.clone();
            let [a, b, _] = buys(&mut f);
            f.core.apply_report(&b, &f.logical, &f.mono).unwrap();
            let sale = execution(&mut f, 4, Side::Sell, "0.60", 12, 4);
            let mut incomplete = a.clone();
            incomplete.gross_quote = None;
            let mut tape = page(&[
                (&incomplete, Side::Buy),
                (&a, Side::Buy),
                (&a, Side::Buy),
                (&sale, Side::Sell),
            ]);
            tape.trades[1].fee_asset = None;
            if reverse {
                tape.trades.reverse();
            }
            let result = f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
            assert!(
                result.can_send && result.unresolved_fills.is_empty(),
                "{result:?}"
            );
            assert_eq!(result.installed_fills.len(), 2);
            assert!(f.core.pending_fills.is_empty());
            book(&f, "3", &["4"]);
            checkpoint(&mut f, &mut replay);
        }
    }

    #[test]
    fn c8_one_transaction_may_span_logs_but_never_blocks() {
        for (same_block, pending) in [(true, false), (false, false), (false, true)] {
            let mut f = account(Mode::Live, Product::PredictionClaim, false);
            let mut replay = f.core.clone();
            let [mut a, mut b, _] = buys(&mut f);
            b.native_trade_id = Some(format!("137:0x{:064x}:10", 99));
            if !same_block {
                b.claim_position.as_mut().unwrap().height = 12;
                b.claim_position.as_mut().unwrap().block_hash = Digest::of(b"second");
            }
            if pending {
                a.gross_quote = None;
            }
            assert_eq!(
                f.core.apply_report(&a, &f.logical, &f.mono).is_err(),
                pending
            );
            checkpoint(&mut f, &mut replay);
            assert_eq!(
                f.core.apply_report(&b, &f.logical, &f.mono).is_ok(),
                same_block
            );
            if same_block {
                book(&f, "0", &["3", "4"]);
            } else if pending {
                book(&f, "0", &[]);
            } else {
                book(&f, "0", &["3"]);
            }
            checkpoint(&mut f, &mut replay);
        }
    }

    #[test]
    fn c8_opening_inventory_cannot_hide_a_burn_or_implicate_another_market() {
        for burned in ["PM.YES", "pm.other"] {
            let mut f = account(Mode::Live, Product::PredictionClaim, false);
            let other = InstrumentId::new("pm.other").unwrap();
            let spec = Json::object()
                .set("market", Json::object())
                .set("asset_id", Json::str("512"))
                .set("tick_size", Json::str("0.001"))
                .set("fee_upper_bps", Json::int(100));
            f.core
                .register_personal_market(&other, &spec, &f.logical, &f.mono)
                .unwrap();
            for name in ["PM.YES", "pm.other"] {
                let asset = AssetId::new(name).unwrap();
                f.core.install_balance(&asset, cash("10")).unwrap();
                f.core
                    .allocate_inventory(&f.strategy, &asset, cash("10"), cash("2"))
                    .unwrap();
            }
            f.core.drain_events();
            let mut replay = f.core.clone();
            let buy = execution(&mut f, 1, Side::Buy, "0.30", 10, 2);
            f.core.apply_report(&buy, &f.logical, &f.mono).unwrap();
            let sale = execution(&mut f, 2, Side::Sell, "0.60", 12, 4);
            let fact = Json::object()
                .set("transaction_id", Json::str("a".repeat(64)))
                .set(
                    "wallet",
                    Json::str("0x000000000000000000000000000000000000000a"),
                )
                .set(
                    "legs",
                    Json::array(vec![Json::object()
                        .set("instrument", Json::str(burned))
                        .set("burned_shares", Json::str("10"))
                        .set("collateral_asset", Json::str("pUSD"))
                        .set("received", Json::str("0"))
                        .set("fee_asset", Json::str("pUSD"))
                        .set("fee", Json::str("0"))
                        .set(
                            "owners",
                            Json::array(vec![Json::object()
                                .set("strategy", Json::str(f.strategy.as_str()))
                                .set("shares", Json::str("10"))]),
                        )]),
                );
            f.core
                .apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono)
                .unwrap();
            checkpoint(&mut f, &mut replay);
            let before = f.core.ledger.to_state_json();
            assert_eq!(
                f.core.apply_report(&sale, &f.logical, &f.mono).is_ok(),
                burned == "pm.other"
            );
            assert_eq!(before == f.core.ledger.to_state_json(), burned == "PM.YES");
            checkpoint(&mut f, &mut replay);
        }
    }

    #[test]
    fn c8_new_position_on_legacy_fill_does_not_change_book_or_manufacture_order() {
        let mut f = account(Mode::LiveControlled, Product::PredictionClaim, false);
        let fact = execution(&mut f, 1, Side::Buy, "0.30", 10, 2);
        let mut legacy = fact.clone();
        legacy.claim_position = None;
        legacy.provenance = "sim".into();
        f.core.apply_report(&legacy, &f.logical, &f.mono).unwrap();
        let ledger = f.core.ledger.to_state_json();
        for _ in 0..2 {
            let result = f.core.reconcile(&page(&[(&fact, Side::Buy)]), &f.logical, &f.mono).unwrap();
            assert!(result.unresolved_fills.is_empty());
            assert_eq!(ledger, f.core.ledger.to_state_json());
            assert!(f.core.order_by_client_id(&fact.client_order_id).unwrap().fills[0].claim_position.is_none());
        }
        let mut changed = fact;
        changed.gross_quote = Some(cash("3.01"));
        let result = f.core.reconcile(&page(&[(&changed, Side::Buy)]), &f.logical, &f.mono).unwrap();
        assert!(!result.unresolved_fills.is_empty());
        assert_eq!(ledger, f.core.ledger.to_state_json());
    }

    #[test]
    fn c8_legacy_event_keeps_bytes_without_manufacturing_execution_order() {
        let mut f = account(Mode::LiveControlled, Product::PredictionClaim, false);
        let mut replay = f.core.clone();
        let [mut old, new, later] = buys(&mut f);
        old.claim_position = None;
        old.provenance = "sim".into();
        f.core.apply_report(&old, &f.logical, &f.mono).unwrap();
        checkpoint(&mut f, &mut replay);
        let installed = f.core.order_by_client_id(&old.client_order_id).unwrap();
        assert!(installed.fills[0].claim_position.is_none());
        let missing = [new.client_order_id.clone()].into_iter().collect();
        let sale = |owner: &StrategyId, instrument: &InstrumentId| f.core.placement_dependency(
            owner, instrument, Side::Sell, Price::parse("0.6").unwrap(), None, &missing,
        );
        assert_eq!(sale(&f.strategy, &new.instrument), Some("CLAIM_FIFO_POSITION_REQUIRED"));
        assert_eq!(sale(&f.strategy, &InstrumentId::new("pm.other").unwrap()), None);
        assert_eq!(sale(&StrategyId::new("another").unwrap(), &new.instrument), None);
        assert_eq!(f.core.placement_dependency(
            &f.strategy, &new.instrument, Side::Buy, new.price, None, &missing,
        ), None);
        let original = installed.to_state_json();
        // Verified buys can post and reorder among themselves only. The old
        // record cannot be moved, repriced or used to prove disposal basis.
        for row in [&later, &new, &new] {
            f.core.apply_report(row, &f.logical, &f.mono).unwrap();
            checkpoint(&mut f, &mut replay);
        }
        assert_eq!(f.core.order_by_client_id(&old.client_order_id).unwrap().to_state_json(), original);
        book(&f, "0", &["3", "4", "5"]);
        let fresh = execution(&mut f, 4, Side::Buy, "0.6", 12, 0);
        f.core.apply_report(&fresh, &f.logical, &f.mono).unwrap();
        checkpoint(&mut f, &mut replay);
        assert_eq!(f.core.placement_dependency(
            &f.strategy, &new.instrument, Side::Sell, new.price, None, &Default::default(),
        ), Some("CLAIM_FIFO_POSITION_REQUIRED"));
        book(&f, "0", &["3", "4", "5", "6"]);
    }
}
