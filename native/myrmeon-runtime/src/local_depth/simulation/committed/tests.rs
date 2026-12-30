use super::*;
use crate::local_depth::placement::commitment;
use myrmeon_core::strategy::Rule;

fn request(actors: usize) -> Json {
    let program = Program {
        rules: vec![Rule {
            id: "buy".into(),
            when: Expr::Always,
            action: RuleAction::BuyIoc {
                cash_bps: 2000,
                price_offset_bps: 0,
            },
        }],
    };
    let actor = |id: &str| {
        Json::object()
            .set("id", Json::str(id))
            .set("allocation", Json::str("400"))
            .set("program", program.to_json())
    };
    let contract=Json::parse(r#"{
        "schema":"local-cash-run/3", "as_of_ns":32, "mode":"PAPER","run":"reconstruct",
        "wallet":"fixture","capital":"800","max_order_notional":"90","venue_base":"10","venue_quote":"1000",
        "binding":{"schema":"myrmeon-source-binding/1","alias":"btc","venue":"local-cash",
          "product":"SPOT","instrument":"asset-171","channel":"BOOK_SNAPSHOT","schema_version":"local-depth/1",
          "required_fields":["bids","asks"],"required_depth":1,"freshness_ns":5,"authorized_scope":"local:simulation"}
    }"#).unwrap();
    contract
        .set(
            "strategies",
            Json::array(["a", "b"].into_iter().take(actors).map(actor).collect()),
        )
        .set(
            "listings",
            Json::parse(include_str!(
                "../../../../../myrmeon-core/tests/fixtures/local-listings.json"
            ))
            .unwrap(),
        )
        .set(
            "rows",
            Json::parse(include_str!("../../../../tests/fixtures/local-depth.json")).unwrap(),
        )
}

fn record(doc: &Json) -> (Vec<DomainEvent>, Vec<Placement>, Json) {
    Contract::read(doc, Digest::of_json(doc))
        .unwrap()
        .open(|mut run, mut source| {
            let clock = VirtualClock::new(run.core.timeline().clone(), 0);
            let (row, cut) = run.advance(&mut source, &clock)?;
            let at = &row.logical_time;
            let mut records = vec![];
            for i in 0..run.actors.len() {
                let receipt = run.decide(i, &row, &cut, &clock)?;
                let [order] = receipt.order_refs.as_slice() else {
                    panic!("one IOC")
                };
                run.transport(order, at)?;
                let reports = run.venue.submit_ioc(
                    &order.client_order_id,
                    order.side,
                    order.price,
                    order.qty,
                    at.clone(),
                )?;
                let pin = commitment(&run.core, run.terms, order, &reports).unwrap();
                run.settle(order, &reports, at, None)?;
                records.push(Placement {
                    commitment: pin,
                    order: order.clone(),
                    observed: reports[1..].to_vec(),
                    reports,
                });
            }
            run.balanced()?;
            let report = run.report(0)?;
            Ok((run.journal, records, report))
        })
        .unwrap()
}

fn witness<'a>(doc: &Json, events: &[DomainEvent], records: &'a [Placement]) -> Evidence<'a> {
    let request = Digest::of_json(doc);
    let journal = Digest::of_json(&Json::array(
        events.iter().map(DomainEvent::to_json).collect(),
    ));
    let pins = records.iter().map(|p| p.commitment).collect::<Vec<_>>();
    Evidence {
        request,
        journal,
        through: 1,
        placements: records,
        binding: bind(request, 1, journal, &pins).unwrap(),
    }
}

fn epoch(events: &[DomainEvent]) -> DurableEpoch {
    DurableEpoch {
        epoch: 1,
        durable_prefix: events.len() as u64,
        durable_digest: events.last().unwrap().event_id,
        events: events.to_vec(),
    }
}

fn check(doc: &Json, events: &[DomainEvent], records: &[Placement]) -> Result<Audit> {
    reconstruct(doc, &[epoch(events)], &witness(doc, events, records))
}

#[test]
fn missing_simulator_ack_needs_original_journal_evidence_on_either_listing() {
    for other in [false, true] {
        for mode in ["PAPER", "BACKTEST"] {
            let mut doc = request(2)
                .set("mode", Json::str(mode))
                .set("as_of_ns", Json::int(12));
            let mut row = doc.get("rows").unwrap().as_array().unwrap()[0].clone();
            if other {
                // Same native ticker and source alias, different listing, fee and units.
                let mut listings = doc.get("listings").unwrap().as_array().unwrap().clone();
                listings.push(
                    listings[0]
                        .clone()
                        .set("venue", Json::str("v-8k72"))
                        .set("listing", Json::str("m-61r3"))
                        .set("base", Json::str("JADE"))
                        .set("quote", Json::str("OCHRE"))
                        .set("settlement", Json::str("OCHRE"))
                        .set("tick", Json::str("0.0625"))
                        .set("step", Json::str("0.125"))
                        .set("min_qty", Json::str("0.125"))
                        .set("fee_bps", Json::int(37)),
                );
                let binding = doc
                    .get("binding")
                    .unwrap()
                    .clone()
                    .set("venue", Json::str("v-8k72"))
                    .set("instrument", Json::str("m-61r3"));
                doc = doc
                    .set("binding", binding)
                    .set("listings", Json::array(listings));
                // The opaque market accepts eighths. A budget of 80 buys
                // exactly 1.25 at 64. The second order can fill only 0.375.
                let level = |price: &str, qty: &str| {
                    Json::array(vec![Json::object()
                        .set("price", Json::str(price))
                        .set("qty", Json::str(qty))])
                };
                row = row
                    .set("venue", Json::str("v-8k72"))
                    .set("bids", level("63.9375", "1"))
                    .set("asks", level("64", "1.625"));
            }
            doc = doc.set("rows", Json::array(vec![row]));
            let (events, records, _) = record(&doc);
            assert_eq!(records.len(), 2);
            assert_eq!(
                records[1].reports[1].qty.to_canonical(),
                if other { "0.375" } else { "0.2" }
            );
            let ack = events
                .iter()
                .rposition(|e| e.event_type == DomainEventType::OrderAcknowledged)
                .unwrap();
            for end in [ack, ack + 1, events.len()] {
                let prefix = &events[..end];
                let pin = witness(&doc, prefix, &records).binding.hex();
                let inspect = |index: usize| {
                    let placements = records
                        .iter()
                        .enumerate()
                        .map(|(i, record)| {
                            let reports = if i == index {
                                &record.observed
                            } else {
                                &record.reports
                            };
                            Json::object()
                                .set("commitment", Json::str(record.commitment.hex()))
                                .set("order", record.order.to_json())
                                .set(
                                    "reports",
                                    Json::array(reports.iter().map(VenueReport::to_json).collect()),
                                )
                                .set(
                                    "observed",
                                    Json::array(
                                        record.observed.iter().map(VenueReport::to_json).collect(),
                                    ),
                                )
                        })
                        .collect();
                    let capture = Json::object()
                        .set("schema", Json::str("local-cash-evidence/1"))
                        .set("request", doc.clone())
                        .set("through", Json::int(1))
                        .set("epoch", Json::int(1))
                        .set("durable_prefix", Json::int(end as i64))
                        .set(
                            "durable_digest",
                            Json::str(prefix.last().unwrap().event_id.hex()),
                        )
                        .set(
                            "journal",
                            Json::array(prefix.iter().map(DomainEvent::to_json).collect()),
                        )
                        .set("placements", Json::array(placements))
                        .canonical_bytes();
                    assert!(inspect_cut(capture.as_slice(), &pin).is_err());
                    if end == ack {
                        let original = Json::parse(std::str::from_utf8(&capture).unwrap()).unwrap();
                        for fault in [
                            "prior-fee",
                            "prior-observed",
                            "account",
                            "client",
                            "listing",
                        ] {
                            let mut rows = array(&original, "placements").unwrap().to_vec();
                            let prior = fault.starts_with("prior-");
                            let target = usize::from(!prior);
                            for key in ["reports", "observed"] {
                                if key == "reports" && fault == "prior-observed" {
                                    continue;
                                }
                                let mut reports = array(&rows[target], key).unwrap().to_vec();
                                let at = usize::from(prior && key == "reports");
                                let (field, value) = match fault {
                                    "account" => ("account", "unrelated-wallet"),
                                    "client" => ("client_order_id", "unrelated-client"),
                                    "listing" => ("instrument", "other-listing"),
                                    _ => ("fee", "0"),
                                };
                                reports[at] = reports[at].clone().set(field, Json::str(value));
                                rows[target] = rows[target].clone().set(key, Json::array(reports));
                            }
                            let changed = original.clone().set("placements", Json::array(rows));
                            let bytes = changed.canonical_bytes();
                            assert_ne!(bytes, capture);
                            let expected = if prior {
                                "disputed prior local receipt"
                            } else {
                                "unrelated local handoff observation"
                            };
                            assert_eq!(
                                review_cut(bytes.as_slice(), &pin),
                                Err(mismatch(expected)),
                                "{fault}"
                            );
                        }
                    }
                    review_cut(capture.as_slice(), &pin).unwrap()
                };
                let summary = inspect(1);
                assert_eq!(summary.bool_field("freeze_required"), Ok(true));
                assert_eq!(summary.bool_field("send_authority"), Ok(false));
                assert_eq!(summary.int_field("submissions"), Ok(0));
                if end == ack {
                    assert_eq!(summary.str_field("status"), Ok("EXTERNAL_UNATTRIBUTED"));
                    assert!(summary.get("projection_sha256").is_none());
                } else {
                    assert_eq!(summary.str_field("ack_source"), Ok("PINNED_JOURNAL"));
                    if end == events.len() {
                        let Audit::Settled(full) = check(&doc, prefix, &records).unwrap() else {
                            panic!()
                        };
                        assert_eq!(summary.str_field("status"), Ok("SETTLED"));
                        assert_eq!(
                            summary.get("projection_sha256"),
                            Some(&Json::str(Digest::of_json(&full).hex()))
                        );
                        assert_eq!(inspect(0), summary);
                    } else {
                        assert_eq!(summary.str_field("status"), Ok("RECEIPTS_PENDING"));
                    }
                }
            }
        }
    }
}

#[test]
fn only_complete_report_boundaries_can_supply_a_tail() {
    let doc = request(2);
    let (events, records, full) = record(&doc);
    assert_eq!(events.len(), 14);
    // First IOC takes 0.8. The second gets only 0.2 and the remainder is cancelled.
    assert_eq!(records[1].reports[1].qty.to_canonical(), "0.2");
    for n in 1..events.len() {
        let result = check(&doc, &events[..n], &records);
        if n < 11 {
            assert!(
                result.is_err(),
                "missing admission, sibling or handoff at {n}"
            );
        } else {
            let Audit::ReceiptTail {
                after,
                last_event,
                events: tail,
            } = result.unwrap()
            else {
                panic!("premature completion")
            };
            assert_eq!(after, n as u64);
            assert_eq!(last_event, events[n - 1].event_id);
            assert_eq!(tail, events[n..]);
        }
    }
    let Audit::Settled(report) = check(&doc, &events, &records).unwrap() else {
        panic!("lost settlement")
    };
    assert_eq!(report, full);
    let mut repeated = events.clone();
    repeated.push(events.last().unwrap().clone());
    assert!(check(&doc, &repeated, &records).is_err());

    let doc = request(1);
    let (events, records, _) = record(&doc);
    assert_eq!(events.len(), 7);
    // One FILLED report produces two economic events. A split within it is unsupported.
    assert!(check(&doc, &events[..6], &records).is_err());
}

#[test]
fn incomplete_reordered_or_disputed_placement_history_stays_stopped() {
    let doc = request(2);
    let (events, original, _) = record(&doc);
    let end = &events[..11];
    assert!(check(&doc, end, &original[..1]).is_err());
    for change in 0..9 {
        let mut records = original.clone();
        match change {
            0 => records.swap(0, 1),
            1 => records[1].commitment = Digest::ZERO,
            2 => records[1].observed.swap(0, 1),
            3 => records[1].observed[0].fee = Cash::ZERO,
            4 => records[1].reports[1].fee = Cash::ZERO,
            5 => records[1].reports[0].venue_order_id = "other".into(),
            6 => records[1].order = records[0].order.clone(),
            7 => records.push(records[1].clone()),
            _ => {
                records[1].reports.pop();
                records[1].observed.pop();
            }
        }
        assert!(
            check(&doc, end, &records).is_err(),
            "history variant {change}"
        );
    }
    let mut altered = end.to_vec();
    altered[0].provenance = "different".into();
    assert!(check(&doc, &altered, &original).is_err());
    let mut stale = epoch(end);
    stale.durable_digest = Digest::ZERO;
    assert!(reconstruct(&doc, &[stale], &witness(&doc, end, &original)).is_err());
}

#[test]
fn valid_experiments_cannot_exchange_pins_even_with_identical_observed_prefixes() {
    let doc = request(1);
    let (events, records, _) = record(&doc);
    let short = doc
        .clone()
        .set(
            "rows",
            Json::array(vec![array(&doc, "rows").unwrap()[0].clone()]),
        )
        .set("as_of_ns", Json::int(12));
    let (other_events, other_records, _) = record(&short);
    assert_eq!(events, other_events);
    assert_eq!(records[0].commitment, other_records[0].commitment);
    let proof = witness(&doc, &events, &records);
    let foreign = Evidence {
        request: Digest::of_json(&short),
        ..proof
    };
    assert!(reconstruct(&short, &[epoch(&events)], &foreign).is_err());
    let Audit::Settled(full) = check(&short, &other_events, &other_records).unwrap() else {
        panic!()
    };
    let Audit::Settled(prefix) = check(&doc, &events, &records).unwrap() else {
        panic!()
    };
    assert_eq!(full.str_field("status").unwrap(), "COMPLETE");
    assert_eq!(prefix.str_field("status").unwrap(), "PREFIX");
}
