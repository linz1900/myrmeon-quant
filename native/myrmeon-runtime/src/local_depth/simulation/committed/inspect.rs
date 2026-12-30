//! Offline check of a separately witnessed local cash cut. Only the original
//! binding is trusted. The result is a diagnostic, never a receipt or cursor.
use super::*;

fn digest(s: &str) -> Result<Digest> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(mismatch("expected local evidence digest"));
    }
    let pin = Digest::parse_hex(s)?;
    if pin.hex() != s {
        return Err(mismatch("noncanonical local evidence digest"));
    }
    Ok(pin)
}

fn reports(value: &Json, key: &'static str) -> Result<Vec<VenueReport>> {
    let rows = array(value, key)?;
    if rows.len() > myrmeon_core::event::MAX_CUT_DEPTH + 2 {
        return Err(mismatch("too many local reports"));
    }
    rows.iter()
        .map(|row| {
            let report = VenueReport::from_json(row)?;
            if &report.to_json() != row {
                return Err(mismatch("noncanonical local report"));
            }
            Ok(report)
        })
        .collect()
}

fn placement(row: &Json) -> Result<Placement> {
    row.config_fields(
        "local placement",
        &["commitment", "order", "reports", "observed"],
    )?;
    let raw = field(row, "order")?;
    let order = ApprovedOrderRef::from_json(raw)?;
    if &order.to_json() != raw {
        return Err(mismatch("noncanonical local order"));
    }
    Ok(Placement {
        commitment: digest(row.str_field("commitment")?)?,
        order,
        reports: reports(row, "reports")?,
        observed: reports(row, "observed")?,
    })
}

/// Read a single bounded canonical document. Obtain the original binding from
/// an independent record before calling this reader. An older valid witness
/// cannot establish recency. Never return an appendable tail or a resume token.
pub fn inspect_cut(input: impl Read, original: &str) -> Result<Json> {
    inspect(input, original, false)
}

/// Review one lost initial acceptance in a retained simulator response.
/// The strict audit still requires every original native receipt.
pub fn review_cut(input: impl Read, original: &str) -> Result<Json> {
    inspect(input, original, true)
}

// A missing final ACK cannot excuse a different response for a previous
// placement. Rebuild each earlier pre-ACK state in one pass over the bound
// Journal. No report from the unresolved placement enters the replay.
fn verify_earlier(
    opening: &EconomicCore,
    terms: &SpotTerms,
    events: &[DomainEvent],
    earlier: &[Placement],
) -> Result<()> {
    let mut acknowledgments = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.event_type == DomainEventType::OrderAcknowledged);
    if !earlier.is_empty() {
        let mut core = opening.clone();
        let mut start = 0;
        for placement in earlier {
            let (end, ack) = acknowledgments
                .next()
                .ok_or_else(|| mismatch("missing prior ACK"))?;
            core = core.replay_owned_batch(&events[start..end])?;
            let id = placement.order.logical_order_id;
            if ack.order_ref != Some(id)
                || placement.reports.first().map(VenueReport::to_json).as_ref()
                    != ack.payload.get("report")
                || classify(
                    Some(placement.commitment),
                    &core,
                    terms,
                    &placement.order,
                    &placement.reports,
                    &placement.observed,
                ) != Origin::Matched
            {
                return Err(mismatch("disputed prior local receipt"));
            }
            start = end;
        }
    }
    if acknowledgments.next().is_some() {
        return Err(mismatch("unrepresented prior local receipt"));
    }
    Ok(())
}

fn inspect(input: impl Read, original: &str, review: bool) -> Result<Json> {
    let binding = digest(original)?;
    let mut raw = Vec::new();
    input
        .take((REPORT_LIMIT + 3) as u64)
        .read_to_end(&mut raw)
        .map_err(|_| mismatch("local evidence input"))?;
    let body = raw
        .strip_suffix(b"\r\n")
        .or_else(|| raw.strip_suffix(b"\n"))
        .unwrap_or(&raw);
    if body.len() > REPORT_LIMIT {
        return Err(mismatch("local evidence length"));
    }
    let doc =
        Json::parse(std::str::from_utf8(body).map_err(|_| mismatch("local evidence encoding"))?)?;
    doc.config_fields(
        "local evidence",
        &[
            "schema",
            "request",
            "through",
            "epoch",
            "durable_prefix",
            "durable_digest",
            "journal",
            "placements",
        ],
    )?;
    if doc.canonical_bytes() != body || doc.str_field("schema")? != "local-cash-evidence/1" {
        return Err(mismatch("local evidence envelope"));
    }
    let request = field(&doc, "request")?;
    let through = doc.uint_field::<usize>("through")?;
    let mode = request.str_field("mode")?;
    let journal = field(&doc, "journal")?;
    let source = array(&doc, "journal")?;
    let captures = array(&doc, "placements")?;
    let end = doc.uint_field::<u64>("durable_prefix")?;
    if request.str_field("schema")? != "local-cash-run/3"
        || !matches!(mode, "PAPER" | "BACKTEST")
        || request.canonical_bytes().len() > INPUT_LIMIT
        || array(request, "rows")?.len() != through
        || captures.len() > MAX_DECISIONS
        || source.is_empty()
        || source.len() as u64 != end
        || doc.int_field("epoch")? != 1
    {
        return Err(mismatch("invalid local evidence cut"));
    }
    let mut placements = captures.iter().map(placement).collect::<Result<Vec<_>>>()?;
    let request_pin = Digest::of_json(request);
    let journal_pin = Digest::of_json(journal);
    let epoch = DurableEpoch {
        epoch: 1,
        durable_prefix: end,
        durable_digest: digest(doc.str_field("durable_digest")?)?,
        events: source
            .iter()
            .map(DomainEvent::from_json)
            .collect::<Result<Vec<_>>>()?,
    };
    let mut recovered = false;
    if review {
        use myrmeon_core::event::VenueReportKind;
        let pins = placements.iter().map(|p| p.commitment).collect::<Vec<_>>();
        if binding == Digest::ZERO
            || pins.contains(&Digest::ZERO)
            || bind(request_pin, through, journal_pin, &pins)? != binding
            || epoch.events.last().map(|e| e.event_id) != Some(epoch.durable_digest)
            || epoch
                .events
                .iter()
                .zip(source)
                .any(|(e, raw)| e.to_json() != *raw)
        {
            return Err(mismatch("unbound local receipt review"));
        }
        let count = placements.len();
        let mut lost = placements.iter().enumerate().filter(|(_, p)| {
            p.reports
                .first()
                .is_none_or(|r| r.kind != VenueReportKind::Accepted)
        });
        let (index, p) = lost
            .next()
            .ok_or_else(|| mismatch("no missing local acceptance"))?;
        if lost.next().is_some()
            || p.reports.is_empty()
            || p.reports != p.observed
            || p.reports
                .iter()
                .any(|r| r.kind == VenueReportKind::Accepted)
        {
            return Err(mismatch("ambiguous local receipt gap"));
        }
        let id = p.order.logical_order_id;
        let mut acks = epoch.events.iter().filter(|e| {
            e.event_type == DomainEventType::OrderAcknowledged && e.order_ref == Some(id)
        });
        if let Some(event) = acks.next() {
            let raw = field(&event.payload, "report")?;
            let ack = VenueReport::from_json(raw)?;
            if acks.next().is_some()
                || ack.kind != VenueReportKind::Accepted
                || ack.to_json() != *raw
            {
                return Err(mismatch("ambiguous durable acceptance"));
            }
            // Only original bytes from the bound Journal can supply this row.
            // Full reconstruction must still match the pre-loss simulator hash.
            placements[index].reports.insert(0, ack);
            recovered = true;
        } else {
            // A committed handoff alone says nothing about ownership of the
            // observed executions. Preserve the entire scope as unresolved.
            if index + 1 != count
                || !epoch.events.last().is_some_and(|event| {
                    event.order_ref == Some(id)
                        && event.event_type == DomainEventType::TransportInstalled
                })
            {
                return Err(mismatch("missing handoff boundary"));
            }
            return Contract::read(request, request_pin)?.open(|mut stage, _| {
                // Even an unattributed observation must belong to the
                // reviewed simulated market and account. A matching alias
                // alone does not establish that scope or identify an owner.
                let scope = &stage.core.config().descriptor;
                if p.observed.iter().any(|r| {
                    r.venue != scope.venue
                        || r.instrument != scope.instrument
                        || r.account != scope.account
                        || r.time.timeline_id != *stage.core.timeline()
                        || r.client_order_id != p.order.client_order_id.as_str()
                }) {
                    return Err(mismatch("unrelated local handoff observation"));
                }
                verify_earlier(
                    &stage.core,
                    stage.terms,
                    &epoch.events,
                    &placements[..index],
                )?;
                replay_durable_epochs(std::slice::from_ref(&epoch), &mut stage.core)?;
                let order = stage
                    .core
                    .order(&id)
                    .ok_or_else(|| mismatch("no local order"))?;
                let mut approved = stage
                    .core
                    .accepted_receipts()
                    .flat_map(|r| &r.order_refs)
                    .filter(|candidate| candidate.logical_order_id == id);
                if !order.handed_off
                    || order.venue_order_id.is_some()
                    || !order.fills.is_empty()
                    || !stage.core.order_obligation_open(order)
                    || approved.next() != Some(&p.order)
                    || approved.next().is_some()
                {
                    return Err(mismatch("unverified local handoff"));
                }
                Ok(Json::object()
                    .set("schema", Json::str("local-cash-receipt-review/1"))
                    .set("status", Json::str("EXTERNAL_UNATTRIBUTED"))
                    .set("mode", Json::str(mode))
                    .set("binding", Json::str(original))
                    .set("durable_prefix", Json::int(end as i64))
                    .set("durable_digest", Json::str(epoch.durable_digest.hex()))
                    .set("freeze_required", Json::Bool(true))
                    .set("send_authority", Json::Bool(false))
                    .set("submissions", Json::int(0)))
            });
        }
    }
    let proof = Evidence {
        request: request_pin,
        through,
        journal: journal_pin,
        placements: &placements,
        binding,
    };
    // reconstruct verifies the original binding, canonical event bodies,
    // actual durable head, ordered peer observations and complete economics.
    let (status, projection, pending) = match reconstruct(request, &[epoch], &proof)? {
        Audit::Settled(report) => ("SETTLED", Json::str(Digest::of_json(&report).hex()), vec![]),
        Audit::ReceiptTail { events, .. } => (
            "RECEIPTS_PENDING",
            Json::Null,
            events
                .iter()
                .map(|e| Json::str(e.event_type.as_str()))
                .collect(),
        ),
    };
    let summary = Json::object()
        .set("schema", Json::str("local-cash-audit/1"))
        .set("status", Json::str(status))
        .set("mode", Json::str(mode))
        .set("binding", Json::str(original))
        .set("through", Json::int(through as i64))
        .set("durable_prefix", Json::int(end as i64))
        .set(
            "durable_digest",
            Json::str(doc.str_field("durable_digest")?),
        )
        .set("submissions", Json::int(0))
        .set("projection_sha256", projection)
        .set("pending", Json::array(pending));
    if recovered {
        Ok(summary
            .set("schema", Json::str("local-cash-receipt-review/1"))
            .set("ack_source", Json::str("PINNED_JOURNAL"))
            .set("freeze_required", Json::Bool(true))
            .set("send_authority", Json::Bool(false)))
    } else {
        Ok(summary)
    }
}
