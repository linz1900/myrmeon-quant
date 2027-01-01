//! One bounded observer per configured lane. No posting, no polling on the writer.
use super::*;
use myrmeon_core::ids::Side;
pub(super) mod loss;
use crate::account_watch::{unavailable, Fence, Read, Snapshot};
use crate::account_watch::current_resources::inventory::{
    Block, Current as InventoryCurrent, Cut as InventoryCut, Gap, Inventory, InventoryGuard, Origin, FirstShortage,
    Update as InventoryUpdate,
};

const ACCOUNT: &str = "account-watch";
const INVENTORY: &str = "account-inventory/";

fn inventory_scope(gap: &Gap) -> String {
    format!("{INVENTORY}{}/{}", gap.domain, gap.asset)
}

const INVENTORY_RESOLVED: &str = "account-inventory-resolved/";

fn resolution_scope(gap: &Gap) -> String {
    format!("{INVENTORY_RESOLVED}{}/{}", gap.domain, gap.asset)
}

fn inventory_origin_value(origin: &Origin) -> Json {
    Json::object()
        .set("wallet", Json::str(origin.wallet.clone()))
        .set("chain", Json::int(origin.chain as i64))
        .set("height", Json::int(origin.height as i64))
        .set("hash", Json::str(origin.hash.clone()))
        .set("claims", Json::array(origin.claims.iter().map(|(i, c)| {
            Json::object().set("instrument", Json::str(i.clone())).set("claim", Json::str(c.clone()))
        }).collect()))
        .set("sells", Json::array(origin.sells.iter().map(|(i, id)| {
            Json::object().set("instrument", Json::str(i.clone())).set("order", Json::str(id.clone()))
        }).collect()))
}

fn inventory_origin(value: &Json) -> Result<Origin> {
    let mut origin = Origin {
        wallet: value.str_field("wallet")?.to_owned(),
        chain: value.uint_field("chain")?,
        height: value.uint_field("height")?,
        hash: value.str_field("hash")?.to_owned(),
        claims: BTreeMap::new(),
        sells: BTreeSet::new(),
    };
    for row in value.get("claims").and_then(Json::as_array)
        .ok_or(EconError::Unsupported("missing inventory claims"))? {
        origin.claims.insert(row.str_field("instrument")?.to_owned(), row.str_field("claim")?.to_owned());
    }
    for row in value.get("sells").and_then(Json::as_array)
        .ok_or(EconError::Unsupported("missing inventory orders"))? {
        origin.sells.insert((row.str_field("instrument")?.to_owned(), row.str_field("order")?.to_owned()));
    }
    if !origin.valid() || inventory_origin_value(&origin) != *value {
        return Err(EconError::Unsupported("invalid inventory origin"));
    }
    Ok(origin)
}

/// Deterministic gap identity bound into both the ACTIVE record and any later
/// RESOLVED record.  Resolution evidence must reproduce this digest so a
/// record for another account, asset, epoch, sample or version cannot unlock.
fn inventory_gap_identity(gap: &Gap) -> Json {
    let value = Json::object()
        .set("schema", Json::str("myrmeon-inventory-gap/1"))
        .set("domain", Json::str(gap.domain.clone()))
        .set("asset", Json::str(gap.asset.clone()))
        .set("account", Json::str(gap.account.clone()))
        .set("epoch", Json::int(gap.epoch as i64))
        .set("generation", Json::int(gap.generation as i64))
        .set("sample", Json::int(gap.sample as i64))
        .set("economic_sequence", Json::int(gap.economic_sequence as i64))
        .set("asset_version", Json::int(gap.asset_version as i64))
        .set("owned", Json::str(Cash::from_raw(gap.owned).to_canonical()))
        .set(
            "venue_total",
            Json::str(Cash::from_raw(gap.venue_total).to_canonical()),
        )
        .set(
            "missing",
            Json::str(Cash::from_raw(gap.missing().unwrap_or(0)).to_canonical()),
        )
        .set(
            "own_fills",
            Json::array(gap.own_fills.iter().map(|id| Json::str(id.clone())).collect()),
        );
    match gap.origin.as_ref() {
        Some(origin) => value.set("schema", Json::str("myrmeon-inventory-gap/2"))
            .set("origin", inventory_origin_value(origin)),
        None => value,
    }
}

/// Only deterministic, gap-identifying facts go into the risk record so the
/// same incident has the same value across observations and replay. The risk
/// scope is deliberately separate from the whole-account `ACCOUNT` latch.
fn inventory_gap_value(gap: &Gap) -> Json {
    inventory_gap_identity(gap)
        .set("state", Json::str("ACTIVE"))
        .set("attribution", Json::str("desk-tickets"))
        .set("source", Json::str("account_watch"))
        .set("reason", Json::str("venue total below attributed inventory"))
}

/// Exact evidence written with a RESOLVED record.  `gap_digest` binds it to
/// one original incident; `fills` are the verified late own fills that explain
/// the ownership change.  A charge/deposit/timeout carries no such evidence.
fn inventory_resolution_value(
    gap: &Gap,
    expected_sequence: u64,
    fills: &BTreeSet<String>,
    owned_now: Cash,
) -> Json {
    let gap_digest = Digest::of_json(&inventory_gap_identity(gap));
    let evidence = Json::object()
        .set("schema", Json::str("myrmeon-inventory-resolution/1"))
        .set("kind", Json::str("LATE_OWN_FILLS"))
        .set("gap_digest", Json::str(gap_digest.hex()))
        .set("expected_sequence", Json::int(expected_sequence as i64))
        .set(
            "fills",
            Json::array(fills.iter().map(|id| Json::str(id.clone())).collect()),
        )
        .set(
            "owned_at_gap",
            Json::str(Cash::from_raw(gap.owned).to_canonical()),
        )
        .set("owned_now", Json::str(owned_now.to_canonical()));
    // v1 put the actor outside the digest. Preserve its decoder, but bind
    // the actor inside the proof for all newly eligible incidents.
    let evidence = if gap.origin.is_some() {
        evidence.set("actor", Json::str("account-observer"))
    } else { evidence };
    let proof_digest = Digest::of_json(&evidence);
    inventory_gap_identity(gap)
        .set("state", Json::str("RESOLVED"))
        .set("attribution", Json::str("desk-tickets"))
        .set("source", Json::str("account_watch"))
        .set("reason", Json::str("verified late own fills explain the gap"))
        .set(
            "resolution",
            evidence
                .set("proof_digest", Json::str(proof_digest.hex()))
                .set("actor", Json::str("account-observer")),
    )
}

const INVENTORY_ATTRIBUTION_SCHEMA: &str = "myrmeon-inventory-attribution/1";
const INVENTORY_ATTRIBUTION_RESOLUTION: &str = "EXTERNAL_ATTRIBUTION";
const RESOLVE_INVENTORY_GAP: &str = "RESOLVE_INVENTORY_GAP";

/// Validate one operator-attested external attribution against the exact gap.
/// The service cannot independently see an external trade document; it binds
/// the assertion to the original finalized wallet cut, the exact missing
/// quantity and a later cut of the same wallet/claims, then records it in the
/// Journal.  It never converts the assertion into a strategy fill or PnL.
fn inventory_attribution_origin(gap: &Gap, evidence: &Json) -> Result<Origin> {
    let first = gap
        .origin
        .as_ref()
        .ok_or(EconError::Unsupported("inventory attribution lacks original cut"))?;
    if evidence.str_field("schema")? != INVENTORY_ATTRIBUTION_SCHEMA
        || !matches!(
            evidence.str_field("kind")?,
            "EXTERNAL_SALE" | "EXTERNAL_TRANSFER"
        )
    {
        return Err(EconError::Unsupported(
            "inventory attribution evidence kind",
        ));
    }
    let reference = evidence.str_field("reference")?;
    if reference.trim().is_empty() || reference.len() > 512 {
        return Err(EconError::Unsupported(
            "inventory attribution evidence reference",
        ));
    }
    if evidence.str_field("asset")? != gap.asset {
        return Err(EconError::Unsupported(
            "inventory attribution evidence asset",
        ));
    }
    let quantity = Cash::parse(evidence.str_field("quantity")?)?;
    if Some(quantity.raw()) != gap.missing() {
        return Err(EconError::Unsupported(
            "inventory attribution evidence quantity",
        ));
    }
    let expected_digest = Digest::of_json(&inventory_gap_identity(gap));
    if evidence.str_field("gap_digest")? != expected_digest.hex() {
        return Err(EconError::Unsupported(
            "inventory attribution evidence gap",
        ));
    }
    let proof = Origin {
        wallet: evidence.str_field("wallet")?.to_ascii_lowercase(),
        chain: evidence.uint_field::<u64>("chain")?,
        height: evidence.uint_field::<u64>("block_number")?,
        hash: evidence.str_field("block_hash")?.to_ascii_lowercase(),
        claims: first.claims.clone(),
        sells: first.sells.clone(),
    };
    // Evidence may cite the first shortage cut itself or any later cut of the
    // same wallet/claims.  The handler additionally requires the cited cut not
    // to be newer than the latest accepted observation.  Requiring *strictly*
    // later here would force callers to know an internal follow-up block even
    // when the original finalized cut already identifies the event.
    if proof.wallet != first.wallet
        || proof.chain != first.chain
        || proof.claims != first.claims
        || !proof.valid()
        || !proof.covers(first.height, &first.hash)
    {
        return Err(EconError::Unsupported(
            "inventory attribution evidence cut",
        ));
    }
    Ok(proof)
}

fn inventory_attribution_value(
    gap: &Gap,
    expected_sequence: u64,
    evidence: &Json,
    evidence_digest: Digest,
    request_id: &str,
    actor: &str,
) -> Json {
    let assertion = Json::object()
        .set("schema", Json::str("myrmeon-inventory-resolution/1"))
        .set("kind", Json::str(INVENTORY_ATTRIBUTION_RESOLUTION))
        .set(
            "gap_digest",
            Json::str(Digest::of_json(&inventory_gap_identity(gap)).hex()),
        )
        .set("expected_sequence", Json::int(expected_sequence as i64))
        .set("evidence_digest", Json::str(evidence_digest.hex()))
        .set("evidence", evidence.clone())
        .set(
            "owned_at_gap",
            Json::str(Cash::from_raw(gap.owned).to_canonical()),
        )
        .set(
            "owned_now",
            Json::str(Cash::from_raw(gap.venue_total).to_canonical()),
        )
        .set("request_id", Json::str(request_id))
        .set("actor", Json::str(actor));
    let proof_digest = Digest::of_json(&assertion).hex();
    inventory_gap_identity(gap)
        .set("state", Json::str("RESOLVED"))
        .set("attribution", Json::str("desk-tickets"))
        .set("source", Json::str("account_watch"))
        .set("reason", Json::str("authorized external attribution"))
        .set(
            "resolution",
            assertion.set("proof_digest", Json::str(proof_digest)),
        )
}

/// Parse and fully validate one inventory risk record.  Returns `(gap, active)`;
/// `active == false` means a matching RESOLVED record awaiting replay and a
/// fresh observation.  Corrupt, cross-domain, cross-account or misbound
/// records are fatal, never silently treated as unlocked.
fn inventory_record_from_risk(
    row: &Json,
    domain: &str,
    account: &str,
) -> Result<Option<(Gap, bool)>> {
    let value = row
        .get("value")
        .filter(|value| value.as_object().is_some())
        .ok_or(EconError::Unsupported("invalid inventory risk record"))?;
    if row.uint_field::<u64>("sequence")? == 0 {
        return Err(EconError::Unsupported("missing inventory sequence"));
    }
    let origin = match value.str_field("schema")? {
        "myrmeon-inventory-gap/1" if value.get("origin").is_none() => None,
        "myrmeon-inventory-gap/2" => {
            if value.str_field("account")?.is_empty() || value.get("own_fills").is_none() {
                return Err(EconError::Unsupported("missing inventory identity"));
            }
            value.uint_field::<u64>("asset_version")?;
            Some(inventory_origin(value.get("origin")
                .ok_or(EconError::Unsupported("missing inventory origin"))?)?)
        }
        _ => return Err(EconError::Unsupported("inventory risk schema")),
    };
    let active = match value.str_field("state")? {
        "ACTIVE" => true,
        "RESOLVED" => false,
        _ => return Err(EconError::Unsupported("inventory risk state")),
    };
    if value.str_field("domain")? != domain {
        return Err(EconError::Unsupported("inventory risk domain mismatch"));
    }
    let epoch = value.uint_field::<u64>("epoch")?;
    let generation = value.uint_field::<u64>("generation")?;
    let sample = value.uint_field::<u64>("sample")?;
    let economic_sequence = value.uint_field::<u64>("economic_sequence")?;
    let asset_version = match value.get("asset_version") {
        Some(_) => value.uint_field::<u64>("asset_version")?,
        None => 0,
    };
    let owned = Cash::parse(value.str_field("owned")?)?.raw();
    let venue_total = Cash::parse(value.str_field("venue_total")?)?.raw();
    let stored_account = match value.get("account") {
        Some(value) => value
            .as_str()
            .ok_or(EconError::Unsupported("invalid inventory account"))?
            .to_owned(),
        None => String::new(),
    };
    if !stored_account.is_empty() && !account.is_empty() && stored_account != account {
        return Err(EconError::Unsupported("inventory risk account mismatch"));
    }
    // Legacy ACTIVE records without the account field still block; they cannot
    // be auto-resolved because they carry no fill evidence reference.
    let bound_account = if stored_account.is_empty() {
        account.to_owned()
    } else {
        stored_account
    };
    let mut own_fills = BTreeSet::new();
    if let Some(rows) = value.get("own_fills") {
        for item in rows
            .as_array()
            .ok_or(EconError::Unsupported("invalid inventory fill reference"))?
        {
            let text = item
                .as_str()
                .ok_or(EconError::Unsupported("invalid inventory fill reference"))?;
            if text.is_empty() || !own_fills.insert(text.to_owned()) {
                return Err(EconError::Unsupported("invalid inventory fill reference"));
            }
        }
    }
    let gap = Gap {
        domain: value.str_field("domain")?.to_owned(),
        asset: value.str_field("asset")?.to_owned(),
        account: bound_account,
        epoch,
        generation,
        sample,
        economic_sequence,
        asset_version,
        owned,
        venue_total,
        own_fills,
        origin,
    };
    // Reuse the policy's own validity checks; corrupt records are fatal, not
    // silently treated as an empty set.
    let one = InventoryGuard::restore(domain, epoch, &[gap.clone()]);
    if one.is_err() || gap.missing().is_none() {
        return Err(EconError::Unsupported("invalid inventory gap record"));
    }
    if active && gap.origin.is_some() && inventory_gap_value(&gap) != *value {
        return Err(EconError::Unsupported("inventory active evidence mismatch"));
    }
    if !active {
        validate_inventory_resolution(value, &gap, row)?;
    }
    Ok(Some((gap, active)))
}

fn validate_inventory_resolution(value: &Json, gap: &Gap, row: &Json) -> Result<()> {
    let resolution = value
        .get("resolution")
        .filter(|value| value.as_object().is_some())
        .ok_or(EconError::Unsupported("missing inventory resolution evidence"))?;
    let kind = resolution.str_field("kind")?;
    if resolution.str_field("schema")? != "myrmeon-inventory-resolution/1"
        || !matches!(kind, "LATE_OWN_FILLS" | INVENTORY_ATTRIBUTION_RESOLUTION)
    {
        return Err(EconError::Unsupported("invalid inventory resolution kind"));
    }
    let expected_digest = Digest::of_json(&inventory_gap_identity(gap));
    if resolution.str_field("gap_digest")? != expected_digest.hex() {
        return Err(EconError::Unsupported("inventory resolution gap mismatch"));
    }
    let expected = resolution.uint_field::<u64>("expected_sequence")?;
    let sequence = row.uint_field::<u64>("sequence")?;
    if expected == 0 || expected >= sequence {
        return Err(EconError::Unsupported("inventory resolution sequence mismatch"));
    }
    if kind == INVENTORY_ATTRIBUTION_RESOLUTION {
        let evidence = resolution
            .get("evidence")
            .filter(|value| value.as_object().is_some())
            .ok_or(EconError::Unsupported("missing inventory attribution evidence"))?;
        let evidence_digest = Digest::parse_hex(resolution.str_field("evidence_digest")?)?;
        if Digest::of_json(evidence) != evidence_digest {
            return Err(EconError::Unsupported(
                "inventory attribution digest mismatch",
            ));
        }
        inventory_attribution_origin(gap, evidence)?;
        let actor = resolution.str_field("actor")?;
        let request_id = resolution.str_field("request_id")?;
        if actor != "private-operator"
            || request_id.is_empty()
            || request_id.len() > 128
            || request_id.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(EconError::Unsupported(
                "inventory attribution identity mismatch",
            ));
        }
        if Cash::parse(resolution.str_field("owned_at_gap")?)?.raw() != gap.owned
            || Cash::parse(resolution.str_field("owned_now")?)?.raw() != gap.venue_total
            || inventory_attribution_value(
                gap, expected, evidence, evidence_digest, request_id, actor,
            ) != *value
        {
            return Err(EconError::Unsupported(
                "inventory attribution proof or quantity mismatch",
            ));
        }
        return Ok(());
    }
    let fills = resolution
        .get("fills")
        .and_then(Json::as_array)
        .ok_or(EconError::Unsupported("missing inventory resolution fills"))?;
    let mut seen = BTreeSet::new();
    for fill in fills {
        let text = fill
            .as_str()
            .ok_or(EconError::Unsupported("invalid inventory resolution fill"))?;
        if text.trim().is_empty() || gap.own_fills.contains(text) || !seen.insert(text.to_owned()) {
            return Err(EconError::Unsupported("invalid inventory resolution fill"));
        }
    }
    if seen.is_empty() {
        return Err(EconError::Unsupported("empty inventory resolution fills"));
    }
    if Cash::parse(resolution.str_field("owned_at_gap")?)?.raw() != gap.owned {
        return Err(EconError::Unsupported("inventory resolution owned mismatch"));
    }
    let owned_now = Cash::parse(resolution.str_field("owned_now")?)?;
    if owned_now.raw() != gap.venue_total
        || inventory_resolution_value(gap, expected, &seen, owned_now) != *value {
        return Err(EconError::Unsupported("inventory proof, actor or quantity mismatch"));
    }
    Ok(())
}

fn inventory_gap_from_risk(row: &Json, domain: &str) -> Result<Option<Gap>> {
    Ok(inventory_record_from_risk(row, domain, "")?
        .and_then(|(gap, active)| active.then_some(gap)))
}

/// Restore only from verified replay/checkpoint state. Returns an empty guard
/// when no active incident is recorded. Never called by local event refresh.
fn inventory_guard_from_records(rt: &Runtime) -> Result<InventoryGuard> {
    let domain = rt.config.risk_domain.clone();
    let account = rt.config.account.clone();
    let durable = rt.journal.durable_prefix();
    let scope_prefix = format!("{INVENTORY}{domain}/");
    let mut gaps = Vec::new();
    // An asset whose durable companion RESOLVED record follows its durable
    // ACTIVE incident restarts as "awaiting a fresh observation" (recheck),
    // never as unlocked.  An ACKed resolution is not itself a balance read.
    let mut resolved_durable = BTreeSet::new();
    // ACTIVE is retained as the independently addressable predecessor.
    // A checkpoint alone cannot attest chain receipts. Re-prove its companion
    // on a new read before applying the ACK barrier.
    for (scope, row) in rt.core().risk_states()
        .filter(|(scope, _)| scope.starts_with(INVENTORY_RESOLVED)) {
        let Some((gap, false)) = inventory_record_from_risk(&row, &domain, &account)? else {
            return Err(EconError::Unsupported("invalid inventory resolution state"));
        };
        let active = rt.core().risk_record(&inventory_scope(&gap))
            .ok_or(EconError::Unsupported("orphan inventory resolution"))?;
        let active_seq = active.uint_field::<u64>("sequence")?;
        let resolved_seq = row.uint_field::<u64>("sequence")?;
        if scope != resolution_scope(&gap).as_str()
            || active_seq == resolved_seq
            || (active_seq < resolved_seq && !resolution_predecessor(active, row, &gap)?) {
            return Err(EconError::Unsupported("inventory predecessor mismatch"));
        }
        if resolved_seq <= durable && resolved_seq > active_seq {
            resolved_durable.insert(gap.asset.clone());
        }
    }
    let records: Vec<(String, Json)> = rt
        .core()
        .risk_states()
        .filter(|(scope, _)| scope.starts_with(INVENTORY))
        .map(|(scope, row)| (scope.to_owned(), row.clone()))
        .collect();
    for (scope, row) in records {
        let scoped_asset = scope
            .strip_prefix(&scope_prefix)
            .ok_or(EconError::Unsupported("inventory risk scope mismatch"))?;
        if let Some((gap, active)) = inventory_record_from_risk(&row, &domain, &account)? {
            if gap.asset != scoped_asset {
                return Err(EconError::Unsupported("inventory risk asset mismatch"));
            }
            let sequence = row.uint_field::<u64>("sequence")?;
            if !active {
                if gap.origin.is_some() {
                    return Err(EconError::Unsupported("missing independent inventory predecessor"));
                }
                // Legacy single-row RESOLVED has no independently verifiable cut.
                // Retain its veto. Never rewrite it into a new eligible ACTIVE.
                if sequence <= durable {
                    gaps.push(gap);
                }
                continue;
            }
            // Only the verified durable prefix is evidence at startup.  A
            // record written before its Journal ACK cannot unlock the asset:
            // once replayed, a fresh observation must confirm the mismatch again.
            if sequence > durable {
                continue;
            }
            if resolved_durable.contains(&gap.asset) {
                continue;
            }
            gaps.push(gap);
        }
    }
    let recheck: Vec<String> = resolved_durable.into_iter().collect();
    InventoryGuard::restore_with_recheck(&domain, rt.restore.epoch, &gaps, &recheck)
        .map_err(|reason| EconError::Unsupported(reason))
}

fn resolution_predecessor(active: &Json, resolved: &Json, gap: &Gap) -> Result<bool> {
    let seq = active.uint_field::<u64>("sequence")?;
    let Some(evidence) = resolved.get("value").and_then(|v| v.get("resolution")) else {
        return Ok(false);
    };
    Ok(gap.origin.is_some() && seq > 0 && seq < resolved.uint_field::<u64>("sequence")?
        && active.get("value") == Some(&inventory_gap_value(gap))
        && evidence.uint_field::<u64>("expected_sequence")? == seq)
}

fn inventory_reason(block: Block) -> &'static str {
    match block {
        Block::Attribution => "ACCOUNT_INVENTORY_GAP",
        Block::Recheck => "ACCOUNT_INVENTORY_RECHECK",
        Block::DependenciesUnknown => "ACCOUNT_INVENTORY_DEPENDENCIES_UNKNOWN",
        Block::Scope => "ACCOUNT_INVENTORY_SCOPE",
    }
}

/// Persist newly confirmed gaps through the existing Core risk-event stream and
/// promote them only after the Journal's verified durable prefix covers the
/// exact event. No new ledger, event type or database is introduced.
fn inventory_sync(rt: &mut Runtime, fence: &mut Fence) -> Result<bool> {
    let gaps: Vec<Gap> = match fence.inventory.as_ref() {
        Some(guard) => guard.open_gaps().filter(|g| !guard.durable(&g.asset)).cloned().collect(),
        None => return Ok(false),
    };
    let durable = rt.journal.durable_prefix();
    let mut wrote = false;
    for gap in gaps {
        let scope = inventory_scope(&gap);
        let value = inventory_gap_value(&gap);
        let existing = rt.core().risk_record(&scope).cloned();
        let expected = if let Some(row) = existing.as_ref() {
            let sequence = row.uint_field::<u64>("sequence")?;
            let Some((prior, true)) =
                inventory_record_from_risk(row, &rt.config.risk_domain, &rt.config.account)?
            else { return Err(EconError::Unsupported("invalid inventory predecessor")); };
            if prior == gap {
                if sequence <= durable {
                    if let Some(guard) = fence.inventory.as_mut() {
                        guard.persisted(&gap);
                    }
                }
                continue;
            }
            // Only a genuinely new incident can replace a closed one.
            let resolved = rt.core().risk_record(&resolution_scope(&prior))
                .ok_or(EconError::Unsupported("cannot replace unresolved inventory gap"))?;
            if !resolution_predecessor(row, resolved, &prior)?
                || resolved.uint_field::<u64>("sequence")? > durable {
                return Err(EconError::Unsupported("inventory resolution not durable"));
            }
            sequence
        } else { 0 };
        rt.record_fenced_observation(&scope, expected, "confirmed inventory shortage", value)?;
        wrote = true;
    }
    Ok(wrote)
}

/// A candidate is built once per clean read. The companion record is committed
/// by CAS on its own scope while the original ACTIVE remains available to replay.
struct ResolutionCandidate {
    gap: Gap,
    source: Origin,
    active_sequence: u64,
    value: Json,
}

fn inventory_resolution_sync(rt: &mut Runtime, fence: &mut Fence, watch: Option<&mut Watch>) -> Result<bool> {
    let Some(watch) = watch else { return Ok(false); };
    let Some(guard) = fence.inventory.as_mut() else { return Ok(false); };
    let durable = rt.journal.durable_prefix();
    let mut wrote = false;
    for (asset, proof) in std::mem::take(&mut watch.inventory_proofs) {
        let gap = &proof.gap;
        if guard.gap(&asset) != Some(gap) || !guard.durable(&asset) {
            continue;
        }
        let scope = resolution_scope(gap);
        let Some(active) = rt.core().risk_record(&inventory_scope(gap)) else {
            return Err(EconError::Unsupported("lost inventory predecessor"));
        };
        if active.uint_field::<u64>("sequence")? != proof.active_sequence
            || active.get("value") != Some(&inventory_gap_value(gap)) {
            return Err(EconError::Unsupported("inventory predecessor changed"));
        }
        let mut expected = 0;
        if let Some(row) = rt.core().risk_record(&scope) {
            expected = row.uint_field::<u64>("sequence")?;
            if expected >= proof.active_sequence {
                if !resolution_predecessor(active, row, gap)? || row.get("value") != Some(&proof.value) {
                    return Err(EconError::Unsupported("inventory resolution mismatch"));
                }
                if expected <= durable {
                    let ack = rt.authority.now().ticks_ns.max(0) as u64;
                    if guard.resolution_replayed(gap, ack, &proof.source) {
                        // A read already in flight may predate this ACK.
                        watch.recheck.request();
                    }
                } else {
                    watch.inventory_proofs.insert(asset, proof);
                }
                continue;
            }
        }
        rt.record_fenced_observation(&scope, expected,
            "verified late own fills explain inventory gap", proof.value.clone())?;
        watch.inventory_proofs.insert(asset, proof);
        wrote = true;
    }
    Ok(wrote)
}

#[derive(Clone, Copy, PartialEq, Debug, Eq)]
struct Cut {
    epoch: u64,
    generation: u64,
    sequence: u64,
    registered: usize,
    start: i64,
    wall: i64,
}
impl Cut {
    fn here(rt: &Runtime) -> Self {
        Self {
            epoch: rt.restore.epoch,
            generation: rt.core().auth_generation(),
            sequence: rt.core().evidence_sequence(),
            #[cfg(feature="interval")]
            registered: rt.core().rolling_proofs().len() + rt.core().personal_markets().len(),
            #[cfg(not(feature="interval"))]
            registered: rt.core().personal_markets().len(),
            start: rt.authority.now().ticks_ns,
            wall: rt.authority.utc_now_ns(),
        }
    }
    fn matches(&self, end: Self, ttl: i64) -> bool {
        self.mismatch(end, ttl).is_none()
    }
    fn mismatch(&self, end: Self, ttl: i64) -> Option<&'static str> {
        if self.epoch != end.epoch {
            Some("EPOCH_CHANGED")
        } else if self.generation != end.generation {
            Some("AUTH_GENERATION_CHANGED")
        } else if !(0..ttl).contains(&end.start.saturating_sub(self.start))
            || !(0..ttl).contains(&end.wall.saturating_sub(self.wall))
        {
            Some("OUTSIDE_TIME_WINDOW")
        } else if self.registered != end.registered {
            Some("MARKETS_CHANGED")
        } else if self.sequence != end.sequence {
            Some("ECONOMIC_SEQUENCE_CHANGED")
        } else {
            None
        }
    }
    /// Whole-account constraints that stay strict even when asset-scoped
    /// evidence versions let unaffected resources update independently.
    fn mismatch_global(&self, end: Self, ttl: i64) -> Option<&'static str> {
        if self.epoch != end.epoch {
            Some("EPOCH_CHANGED")
        } else if self.generation != end.generation {
            Some("AUTH_GENERATION_CHANGED")
        } else if !(0..ttl).contains(&end.start.saturating_sub(self.start))
            || !(0..ttl).contains(&end.wall.saturating_sub(self.wall))
        {
            Some("OUTSIDE_TIME_WINDOW")
        } else if self.registered != end.registered {
            Some("MARKETS_CHANGED")
        } else {
            None
        }
    }
}
/// One observed account/evidence difference awaiting independent confirmation.
/// Bound to the exact difference fact and evidence scope: a different fact, a
/// newer per-asset evidence version or another whole-account cut starts a new
/// count instead of reusing an earlier one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Suspect {
    diff: String,
    digest: String,
    epoch: u64,
    generation: u64,
    /// Strict lanes bind the whole-account cut sequence.
    sequence: Option<u64>,
    /// Managed-personal lanes accept unrelated asset events and therefore bind
    /// the exact per-asset evidence versions captured at this read.
    versions: Option<BTreeMap<AssetId, u64>>,
    confirmations: u32,
    first_observed_ns: i64,
    last_observed_ns: i64,
}
impl Suspect {
    fn same_scope(
        &self,
        diff: &str,
        epoch: u64,
        generation: u64,
        sequence: Option<u64>,
        versions: Option<&BTreeMap<AssetId, u64>>,
    ) -> bool {
        self.diff == diff
            && self.epoch == epoch
            && self.generation == generation
            && self.sequence == sequence
            && self.versions.as_ref() == versions
    }
}
use crate::account_watch::archive;
struct Watch {
    cash_cut: Option<(Cash, Origin)>,
    delta: archive::Sender,
    archive: archive::Proofs,
    tx: mpsc::SyncSender<(Cut, BTreeMap<AssetId, u64>, crate::account_watch::WatchInput, Option<archive::Delta>)>,
    rx: mpsc::Receiver<(Cut, BTreeMap<AssetId, u64>, Result<Snapshot>, archive::Prepared)>,
    busy: bool,
    interval: i64,
    ttl: i64,
    next: i64,
    failures: u32,
    discarded: u64,
    last_reservation_overlap: Option<(u64, u64)>,
    last_discard: Option<(&'static str, Cut, Cut)>,
    outcome: &'static str,
    verified: Option<Cut>,
    binance: Option<crate::binance::retained::Proof>,
    reserved_only: bool,
    suspect: Option<Suspect>,
    coverage: Json,
    mark: Option<Cash>,
    position_marks: std::collections::BTreeMap<String,Cash>,
    public_mark_ns: Option<i64>,
    managed_personal: bool,
        observed_shortages: crate::account_watch::ObservedShortages,
        resource: Option<ResourceObservation>,
        /// Booked fill cost covered by a finalized receipt under a specific
        /// canonical balance cut.  Carried across a later omitted wallet row;
        /// never recomputed from cumulative quantity or balance equality.
        reflected_fills: BTreeMap<
            myrmeon_core::ids::LogicalOrderId,
            crate::account_watch::ReflectedFills,
        >,
        inventory_sample: u64,
    inventory_pending: BTreeMap<AssetId, FirstShortage>,
    inventory_proofs: BTreeMap<String, ResolutionCandidate>,
    /// Coalescing external-activity hint: only brings a matched read forward.
    hint: crate::account_watch::AccountHint,
    last_sent_ns: i64,
    recheck: crate::account_watch::inventory_refresh::Recheck,
    // Writer-scoped sequence. A read already in flight cannot satisfy a new click.
    requested_read: i64,
    dispatched_read: i64,
    finished_read: i64,
    matched_read: i64,
}
#[derive(Clone, Debug)]
struct ResourceObservation {
    archive: archive::Proofs,
    unconfirmed_clients: BTreeSet<String>,
    selection: Option<archive::Selection>,
    stamp: crate::account_watch::ResourceStamp,
    snapshot: std::sync::Arc<Snapshot>,
    baseline: BTreeMap<myrmeon_core::ids::LogicalOrderId, Cash>,
    shortages: BTreeMap<AssetId, Cash>,
}
impl Watch {
    fn spawn(read: Read, interval: i64, ttl: i64) -> Result<Self> {
        let (tx, input) = mpsc::sync_channel::<(
            Cut,
            BTreeMap<AssetId, u64>,
            crate::account_watch::WatchInput, Option<archive::Delta>,
        )>(1);
        let (out, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("account-observer".into())
            .spawn(move || {
                let mut index = archive::Index::default();
                while let Ok((cut, versions, mut watch_input, mut delta)) = input.recv() {
                    if let Some(d) = delta.as_mut() { index.update(d, &mut watch_input); }
                    let result = read(watch_input);
                    let prepared = match (delta, &result) {
                        (Some(d), Ok(snapshot)) => index.verify(d, snapshot),
                        _ => Default::default(),
                    };
                    if out.send((cut, versions, result, prepared)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| unavailable())?;
        Ok(Self {
            cash_cut: None,
            delta: Default::default(), archive: Default::default(),
            tx,
            rx,
            busy: false,
            interval,
            ttl,
            next: 0,
            failures: 0,
            discarded: 0,
            last_reservation_overlap: None,
            last_discard: None,
            outcome: "UNOBSERVED",
            verified: None,
            binance: None,
            reserved_only: false,
            suspect: None,
            coverage: Json::Null,
            mark: None,
            position_marks: Default::default(),
            public_mark_ns: None,
            managed_personal: false,
                observed_shortages: Default::default(),
                resource: None,
                reflected_fills: Default::default(),
                inventory_sample: 1,
            inventory_pending: Default::default(),
            inventory_proofs: Default::default(),
            hint: crate::account_watch::AccountHint::new(),
            last_sent_ns: 0,
            recheck: Default::default(),
            requested_read: 0, dispatched_read: 0, finished_read: 0, matched_read: 0,
        })
    }
    fn retry(&mut self, now: i64, reason: &'static str) {
        self.outcome = reason;
        self.failures = self.failures.saturating_add(1);
        self.next = now.saturating_add(
            (self
                .interval
                .saturating_mul(1 << self.failures.saturating_sub(1).min(4)))
            .min(self.ttl / 2),
        );
    }
    // A successful read overlapped a ledger change. Discard it just like
    // any inconsistent cut, but don't back off as if the endpoint failed.
    // Keep at least a second between probes and never extend the old TTL.
    fn changed_cut(&mut self, now: i64) {
        self.outcome = "CUT_CHANGED_OR_STALE";
        self.next = now.saturating_add((self.interval / 4).max(1_000_000_000));
    }
    /// Record one observed difference and return whether the exact same fact
    /// under the same evidence scope has now been seen twice.  Every differing
    /// fact or scope starts again at one confirmation: no sentinel value can
    /// make unrelated periods or assets confirm each other.
    fn record_suspect(
        &mut self,
        diff: &str,
        epoch: u64,
        generation: u64,
        sequence: Option<u64>,
        versions: Option<&BTreeMap<AssetId, u64>>,
        now_ns: i64,
    ) -> bool {
        let same = self.suspect.as_ref().is_some_and(|prior| {
            prior.same_scope(diff, epoch, generation, sequence, versions)
        });
        if same {
            let prior = self.suspect.as_mut().expect("checked above");
            prior.confirmations = prior.confirmations.saturating_add(1);
            prior.last_observed_ns = now_ns;
        } else {
            self.suspect = Some(Suspect {
                diff: diff.to_owned(),
                digest: Digest::of(diff.as_bytes()).hex(),
                epoch,
                generation,
                sequence,
                versions: versions.cloned(),
                confirmations: 1,
                first_observed_ns: now_ns,
                last_observed_ns: now_ns,
            });
        }
        self.suspect
            .as_ref()
            .is_some_and(|current| current.confirmations >= 2)
    }
    /// A coalesced external-activity hint may bring the next read forward, but
    /// only from a matched observation, only after the bounded hint gap since
    /// the last dispatch, and never later than the normal schedule. It cannot
    /// extend the observation lease, bypass a backoff or change evidence.
    fn accelerate_for_hint(&mut self, now: i64) {
        if self.busy || self.failures > 0 || self.outcome != "MATCHED" {
            return;
        }
        let gap = crate::account_watch::inventory_refresh::min_gap(self.interval);
        let earliest = self.last_sent_ns.saturating_add(gap);
        let target = now.max(earliest);
        if self.hint.take() && target < self.next {
            self.next = target;
        }
    }
    fn accelerate_resource_recheck(&mut self, now: i64) {
        let eligible = self.managed_personal && !self.busy
            && self.failures == 0 && self.outcome == "MATCHED";
        self.next = self.recheck.deadline(
            now, self.next, self.last_sent_ns, self.interval, eligible,
        );
    }
    fn discard_if_changed(&mut self, cut: Cut, now: Cut, read_ok: bool) -> bool {
        let mismatch = if self.managed_personal {
            cut.mismatch_global(now, self.ttl)
        } else {
            cut.mismatch(now, self.ttl)
        };
        if mismatch.is_some() || !read_ok {
            self.inventory_pending.clear();
        }
        let Some(reason) = mismatch else {
            return false;
        };
        self.discarded = self.discarded.saturating_add(1);
        self.last_discard = Some((reason, cut, now));
        if read_ok && matches!(reason, "MARKETS_CHANGED" | "ECONOMIC_SEQUENCE_CHANGED") {
            self.changed_cut(now.start);
        } else {
            self.retry(now.start, "CUT_CHANGED_OR_STALE");
        }
        true
    }
    fn verified_matches(&self, cut: Cut, end: Cut) -> bool {
        if self.managed_personal {
            cut.mismatch_global(end, self.ttl).is_none()
        } else {
            cut.matches(end, self.ttl)
        }
    }
    /// A confirmed inventory gap may only come from a coherent, complete
    /// observation with no local fill, settlement, redemption, installation or
    /// order-delivery ambiguity that could explain the apparent shortfall.
    fn inventory_observation_clean(
        rt: &Runtime,
        snapshot: &Snapshot,
        unbroadcast: Option<Digest>,
        asset: &AssetId,
    ) -> bool {
        let core = rt.core();
        // A durable gap must point at an identified canonical balance cut; a
        // balance-only snapshot without cut identity cannot confirm one.
        if snapshot.pm_cut.is_none() || !snapshot.pm_orders_observed {
            return false;
        }
        if core.has_unresolved_settlement()
            || core.pending_installations() > 0
            || !core.unsubmitted_orders().is_empty()
            || (core.has_pending_prediction_redemptions()
                && !unbroadcast.is_some_and(|id| core.only_pending_redemption(id)))
        {
            return false;
        }
        let quote = &core.config().quote;
        for order in core.active_orders() {
            if !order.is_open() {
                continue;
            }
            // Only an own order touching this asset can explain a difference:
            // a SELL or BUY of the outcome token (shares can leave on a sell or
            // be booked before an older balance cut reflects a buy), and any
            // order on the shared quote asset (buys spend it, sells receive it).
            // Unrelated orders never block this asset.
            let base = core.instrument_base(&order.instrument).cloned().or_else(|| {
                (order.product == Product::PredictionClaim)
                    .then(|| AssetId::new(order.instrument.as_str()).ok())
                    .flatten()
            });
            let touches = asset == quote || base.as_ref() == Some(asset);
            if !touches {
                continue;
            }
            if !Self::own_filled_matches_snapshot(
                snapshot,
                order.instrument.as_str(),
                order.venue_order_id.as_deref(),
                order.filled_qty,
            ) {
                return false;
            }
        }
        true
    }

    fn own_filled_matches_snapshot(
        snapshot: &Snapshot,
        instrument: &str,
        venue_id: Option<&str>,
        booked_filled_qty: Cash,
    ) -> bool {
        let Some(venue_id) = venue_id else {
            return false;
        };
        let key = (instrument.to_owned(), venue_id.to_owned());
        if !snapshot.orders.contains(&key) {
            // The wallet page may omit an already-filled own order; that could
            // explain the missing shares, so it is not confirmation.
            return false;
        }
        // Neither independent verification nor a wallet cumulative may
        // override a contradictory or missing result from the other source.
        matches!(snapshot.pm_filled.get(&key), Some(Some(qty)) if *qty == booked_filled_qty)
            && matches!(snapshot.pm_own_verified.get(&key), Some(Some(qty)) if *qty == booked_filled_qty)
            && snapshot.pm_row_active_valid(&key)
    }

    fn inventory_source(rt: &Runtime, snapshot: &Snapshot, asset: &AssetId) -> Option<Origin> {
        let cut = snapshot.pm_cut.as_ref()?;
        let mut claims = BTreeMap::new();
        for (name, claim) in &cut.claims {
            let instrument = InstrumentId::new(name).ok()?;
            if rt.core().instrument_base(&instrument) == Some(asset) {
                claims.insert(name.clone(), claim.clone());
            }
        }
        let mut sells = BTreeSet::new();
        for order in rt.core().active_orders() {
            if order.is_open() && order.product == Product::PredictionClaim && order.side == Side::Sell
                && rt.core().instrument_base(&order.instrument) == Some(asset) {
                sells.insert((order.instrument.as_str().to_owned(), order.venue_order_id.clone()?));
            }
        }
        let origin = Origin {
            wallet: cut.wallet.to_ascii_lowercase(), chain: cut.chain_id,
            height: cut.block_number, hash: cut.block_hash.to_ascii_lowercase(), claims, sells,
        };
        origin.valid().then_some(origin)
    }

    fn inventory_candidate(
        rt: &Runtime, snapshot: &Snapshot, asset: &AssetId, gap: &Gap, source: &Origin,
    ) -> Result<Option<ResolutionCandidate>> {
        let Some(first) = gap.origin.as_ref() else { return Ok(None); };
        if first.sells.is_empty() || !source.follows(first) || gap.account != rt.config.account
            || gap.domain != rt.config.risk_domain || asset == &rt.core().config().quote {
            return Ok(None);
        }
        let Some(active) = rt.core().risk_record(&inventory_scope(gap)) else { return Ok(None); };
        let active_sequence = active.uint_field::<u64>("sequence")?;
        let mut selected = None;
        if let Some(row) = rt.core().risk_record(&resolution_scope(gap)) {
            if row.uint_field::<u64>("sequence")? >= active_sequence {
                if !resolution_predecessor(active, row, gap)? {
                    return Err(EconError::Unsupported("invalid inventory predecessor"));
                }
                let ids = row.get("value").and_then(|v| v.get("resolution"))
                    .and_then(|v| v.get("fills")).and_then(Json::as_array)
                    .ok_or(EconError::Unsupported("missing inventory receipts"))?;
                selected = Some(ids.iter().filter_map(Json::as_str).map(str::to_owned).collect());
            }
        }
        let Some((qty, ids)) = crate::account_watch::late_own_sell_qty(
            rt.core(), asset, gap, snapshot, selected.as_ref(),
        ) else { return Ok(None); };
        let owned_now = if selected.is_some() {
            // Recheck the historical delta, not today's balance after intervening trades.
            Cash::from_raw(gap.venue_total)
        } else {
            let Ok(owned) = crate::account_watch::owned_claim_total(rt.core(), asset) else {
                return Ok(None);
            };
            owned
        };
        if !crate::account_watch::late_own_sells_explain(
            Cash::from_raw(gap.owned), Cash::from_raw(gap.venue_total), owned_now, qty,
        ) {
            return Ok(None);
        }
        Ok(Some(ResolutionCandidate {
            gap: gap.clone(), source: source.clone(), active_sequence,
            value: inventory_resolution_value(gap, active_sequence, &ids, owned_now),
        }))
    }

    /// Re-prove an already written EXTERNAL_ATTRIBUTION companion after a
    /// restart lost the transient proof.  A fresh clean observation supplies
    /// the post-resolution origin; the Journal ACK still decides when the
    /// guard moves from attribution to recheck.  The stored RESOLVED value is
    /// validated again instead of being rebuilt from the new snapshot, so a
    /// later balance cannot rewrite the original evidence.
    fn inventory_replayed_candidate(
        rt: &Runtime, _snapshot: &Snapshot, asset: &AssetId, gap: &Gap, source: &Origin,
    ) -> Result<Option<ResolutionCandidate>> {
        let Some(first) = gap.origin.as_ref() else { return Ok(None); };
        if !source.follows(first) || gap.account != rt.config.account
            || gap.domain != rt.config.risk_domain || asset.as_str() != gap.asset
        {
            return Ok(None);
        }
        let Some(active) = rt.core().risk_record(&inventory_scope(gap)) else { return Ok(None); };
        let active_sequence = active.uint_field::<u64>("sequence")?;
        let Some(row) = rt.core().risk_record(&resolution_scope(gap)) else { return Ok(None); };
        if row.uint_field::<u64>("sequence")? < active_sequence { return Ok(None); }
        if !resolution_predecessor(active, row, gap)? {
            return Err(EconError::Unsupported("invalid inventory predecessor"));
        }
        let Some(value) = row.get("value").cloned() else {
            return Err(EconError::Unsupported("missing inventory resolution value"));
        };
        if value.get("resolution").and_then(|r| r.str_field("kind").ok())
            != Some(INVENTORY_ATTRIBUTION_RESOLUTION)
        {
            return Ok(None);
        }
        let Some((parsed, false)) =
            inventory_record_from_risk(row, &rt.config.risk_domain, &rt.config.account)?
        else {
            return Err(EconError::Unsupported("invalid inventory resolution state"));
        };
        if parsed != *gap {
            return Err(EconError::Unsupported("inventory resolution gap mismatch"));
        }
        Ok(Some(ResolutionCandidate {
            gap: gap.clone(), source: source.clone(), active_sequence, value,
        }))
    }

    /// Feed one accepted managed-personal observation to the per-asset guard.
    /// Returns `Ok(false)` when local evidence is not yet safe to confirm a
    /// shortfall. No local event refresh path calls this: only a fresh adapter
    /// result with a new sample can advance the guard.
    fn observe_inventory(
        &mut self,
        prepared: &archive::Prepared,
        rt: &Runtime,
        fence: &mut Fence,
        stamp: &crate::account_watch::ResourceStamp,
        versions: &BTreeMap<AssetId, u64>,
        accepted: &BTreeSet<AssetId>,
        snapshot: &Snapshot,
        inputs: &crate::account_watch::ResourceInputs,
        view: &crate::account_watch::ResourceView,
        unbroadcast: Option<Digest>,
        now: &Cut,
    ) -> Result<bool> {
        if fence.inventory.is_none() {
            if !rt.economic_restore_complete && !rt.restore.personal_review_ready {
                return Ok(false);
            }
            let guard = inventory_guard_from_records(rt)?;
            self.inventory_sample = self.inventory_sample.max(guard.next_sample());
            fence.inventory = Some(guard);
        }
        let sample = self.inventory_sample.saturating_add(1);
        self.inventory_sample = sample;
        // Balance-only cuts cannot identify a transfer's beneficiary after
        // desk authorization. Let the normal inventory guard observe gaps.
        let follow_cash = rt.config.personal_wallet_cash && rt.core().manual_cash_owner_is_unique();
        // Only assets that actually need evidence this round trigger the
        // historical order/fill scans: a steady-state matched observation skips
        // them entirely and a gap on one asset never walks unrelated history.
        let targets: BTreeSet<AssetId> = view
            .assets
            .iter()
            .filter_map(|(asset, observed)| {
                if !accepted.contains(asset) || !versions.contains_key(asset) {
                    return None;
                }
                let mismatch = inputs.owned_claims.get(asset).copied().unwrap_or(Cash::ZERO)
                    > observed.total;
                let flagged = fence.inventory.as_ref().is_some_and(|guard| {
                    guard.gap(asset.as_str()).is_some()
                        || guard.rechecking().any(|key| key == asset.as_str())
                });
                let wallet = follow_cash && asset == &rt.core().config().quote
                    && inputs.owned_claims.get(asset).copied().unwrap_or_default() != observed.total;
                (mismatch || flagged || wallet).then(|| asset.clone())
            })
            .collect();
        let no_fills = BTreeSet::new();
        let unclean = if targets.is_empty() {
            BTreeSet::new()
        } else {
            crate::account_watch::pm_unclean_inventory_assets(prepared.selection.as_ref(), rt.core(), snapshot, &targets)
        };
        self.inventory_pending.retain(|asset, _| accepted.contains(asset) && view.assets.contains_key(asset));
        for (asset, observed) in &view.assets {
            // A component whose evidence version changed during the read was
            // not accepted; it must never advance or confirm inventory state.
            if !accepted.contains(asset) {
                continue;
            }
            let Some(asset_version) = versions.get(asset).copied() else {
                continue;
            };
            let owned = inputs.owned_claims.get(asset).copied().unwrap_or(Cash::ZERO);
            let venue_total = observed.total;
            let mismatch = owned > venue_total;
            let Some(guard) = fence.inventory.as_ref() else { return Ok(false); };
            let gap = guard.gap(asset.as_str());
            let had_gap = gap.is_some();
            let rechecking = guard.rechecking().any(|key| key == asset.as_str());
            let prior = self.inventory_pending.remove(asset);
            // Only the unbounded personal cash bucket follows a verified net
            // movement. Never assign token differences or strategy money.
            let wallet = follow_cash && asset == &rt.core().config().quote
                && owned != venue_total && !had_gap && !rt.core().is_stopped()
                && rt.economic_restore_complete && rt.core().pending_fill_count()==0
                && rt.core().ledger().total(asset)? == owned
                && rt.core().ledger().allocated_reserved(asset)? <= venue_total
                && view.stale.is_empty() && stamp.start_sequence == stamp.end_sequence
                && inputs.current.iter().all(|(id,e)| {
                    let Some(o)=rt.core().order(id) else {return false};
                    let hold=if o.side==Side::Buy {o.reserved_cash} else {o.reserved_qty};
                    inputs.baseline.get(id).copied().unwrap_or_default().checked_add(hold).ok()==Some(e.worst)
                });
            let evidence = (mismatch || had_gap || rechecking || wallet)
                && view.conflict.is_none() && view.inventory_liabilities_known(asset)
                && !unclean.contains(asset)
                && Self::inventory_observation_clean(rt, snapshot, unbroadcast, asset);
            let source = evidence.then(|| Self::inventory_source(rt, snapshot, asset)).flatten();
            let next = source.as_ref().map(|origin| FirstShortage {
                origin: origin.clone(), account: rt.config.account.clone(),
                epoch: stamp.epoch, generation: stamp.generation, version: asset_version,
                start: stamp.observed_ns, expires: stamp.valid_until_ns,
                owned: owned.raw(), total: venue_total.raw(),
            });
            let confirmed = next.as_ref().zip(prior.as_ref())
                .is_some_and(|(new, old)| new.confirms(old, now.start));
            if wallet && confirmed {
                self.cash_cut = Some((venue_total,source.clone().ok_or_else(unavailable)?));
            }
            let fact = if (mismatch && !had_gap && (!confirmed || wallet))
                || (rechecking && source.is_none()) {
                Inventory::Pending
            } else {
                Inventory::Reconciled { owned: owned.raw(), venue_total: venue_total.raw() }
            };
            // The incident starts at the first short balance, not the later
            // confirmation. A fill between those observations is too late.
            let origin = if confirmed && mismatch && !had_gap {
                prior.as_ref().map(|row| &row.origin)
            } else {
                source.as_ref()
            };
            // Only a newly confirmed gap stores historical fill IDs.
            let own_fills = if confirmed && mismatch && !had_gap {
                crate::account_watch::own_fill_ids_by_asset(rt.core(), &BTreeSet::from([asset.clone()]))
            } else { BTreeMap::new() };
            let cut = InventoryCut {
                domain: &rt.config.risk_domain,
                asset: asset.as_str(),
                epoch: stamp.epoch,
                generation: stamp.generation,
                sample,
                start_sequence: stamp.start_sequence,
                asset_version,
                account: rt.config.account.as_str(),
                origin,
                own_fills: own_fills.get(asset).unwrap_or(&no_fills),
                observed_ns: stamp.observed_ns.max(0) as u64,
                expires_ns: stamp.valid_until_ns.max(0) as u64,
            };
            let Some(guard) = fence.inventory.as_mut() else {
                return Ok(false);
            };
            let current = InventoryCurrent {
                generation: rt.core().auth_generation(),
                economic_sequence: stamp.end_sequence,
                asset_version: rt.core().asset_version(asset),
                now_ns: now.start.max(0) as u64,
            };
            let update = guard.observe(cut, current, fact);
            if matches!(update, InventoryUpdate::Discard) {
                continue;
            }
            if (mismatch || wallet) && !had_gap && !confirmed {
                if let Some(first) = next {
                    self.inventory_pending.insert(asset.clone(), first);
                }
            }
            if let (Some(gap), Some(source)) = (guard.gap(asset.as_str()), source.as_ref()) {
                if guard.durable(asset.as_str()) && !self.inventory_proofs.contains_key(asset.as_str()) {
                    if let Some(proof) = Self::inventory_candidate(rt, snapshot, asset, gap, source)? {
                        self.inventory_proofs.insert(asset.as_str().to_owned(), proof);
                    } else if let Some(proof) =
                        Self::inventory_replayed_candidate(rt, snapshot, asset, gap, source)?
                    {
                        self.inventory_proofs.insert(asset.as_str().to_owned(), proof);
                    }
                }
            }
        }
        Ok(true)
    }


    fn missing_clients(&self) -> impl Iterator<Item = &str> {
        self.binance.iter().filter(|_| self.reserved_only).flat_map(|p| p.missing_clients())
            .chain(self.resource.iter().flat_map(|r| r.unconfirmed_clients.iter().map(String::as_str)))
    }

    fn poll(
        &mut self,
        rt: &Runtime,
        fence: &mut Fence,
        unbroadcast: Option<Digest>,
    ) -> Option<Json> {
        let now = Cut::here(rt);
        if self.busy {
            let (cut, start_versions, result, mut prepared) = match self.rx.try_recv() {
                Ok(v) => v,
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(_) => {
                    self.outcome = "OBSERVER_OFFLINE";
                    return None;
                }
            };
            self.busy = false;
            self.finished_read = self.dispatched_read;
            if self.discard_if_changed(cut, now, result.is_ok()) {
                return None;
            }
            let Ok(snapshot) = result else {
                self.retry(now.start, "INCOMPLETE_EVIDENCE");
                return None;
            };
            let mut snapshot = snapshot;
            if self.managed_personal
                && rt.config.product != Product::Perpetual
                && snapshot.derive_spot_available().is_err()
            {
                self.resource = None;
                self.outcome = "RESOURCE_EVIDENCE_UNPROVEN";
                self.retry(now.start, "RESOURCE_EVIDENCE_UNPROVEN");
                fence.resources = None;
                fence.valid_until = Some(0);
                return None;
            }
            let snapshot = std::sync::Arc::new(snapshot);
            let diff = if self.managed_personal {
                let stamp = crate::account_watch::ResourceStamp {
                    epoch: cut.epoch,
                    generation: cut.generation,
                    start_sequence: cut.sequence,
                    end_sequence: now.sequence,
                    observed_ns: cut.start,
                    valid_until_ns: cut.start.saturating_add(self.ttl),
                    observed_wall_ns: cut.wall,
                };
                // Accept an asset component only when no event touching that
                // asset happened between cut start and poll completion. Whole
                // account start/end sequences remain as audit; they are never
                // rewritten to look equal.
                let current_versions =
                    crate::account_watch::current_asset_versions(rt.core(), &rt.config);
                let mut accepted: BTreeSet<AssetId> = BTreeSet::new();
                if now.sequence == cut.sequence {
                    for name in snapshot.balances.keys() {
                        if let Ok(asset) = AssetId::new(name) {
                            accepted.insert(asset);
                        }
                    }
                } else {
                    accepted.extend(
                        crate::account_watch::accepted_asset_versions(
                            &start_versions,
                            &current_versions,
                        ),
                    );
                }
                // An installation moves free funds to a local hold. It cannot
                // change the venue balance. Rebuild capacity from this read
                // and *all* current obligations, including every new hold.
                // Inventory confirmation still requires an unchanged version.
                let mut capacity = accepted.clone();
                if now.sequence != cut.sequence {
                    capacity.extend(start_versions.iter().filter_map(|(asset, &v)| {
                        (current_versions.contains_key(asset)
                            && snapshot.balances.contains_key(asset.as_str())
                            && rt.core().only_new_reservations_since(asset, v))
                            .then(|| asset.clone())
                    }));
                }
                let crossed_hold = capacity.len() != accepted.len();
                let stale: BTreeSet<AssetId> = snapshot
                    .balances
                    .keys()
                    .filter_map(|name| AssetId::new(name).ok())
                    .filter(|asset| !capacity.contains(asset))
                    .collect();
                if crossed_hold || !prepared.valid(rt.core(), &accepted) { prepared = Default::default(); }
                let inputs = match crate::account_watch::resource_inputs(
                    prepared.selection.as_ref(), &self.archive,
                    rt.core(),
                    &snapshot,
                    &stamp,
                    &self.reflected_fills,
                    Some(&capacity),
                ) {
                    Ok(inputs) => inputs,
                    Err(reason) => {
                        let code = match reason.as_str() {
                            "PM_OPEN_ORDER_PAGE_UNVERIFIED" => "PM_OPEN_ORDER_PAGE_UNVERIFIED",
                            "RESOURCE_ORDER_IDENTITY_CONFLICT" => "RESOURCE_ORDER_IDENTITY_CONFLICT",
                            _ => "RESOURCE_EVIDENCE_UNPROVEN",
                        };
                        self.resource = None;
                        self.outcome = code;
                        self.retry(now.start, code);
                        fence.resources = None;
                        fence.valid_until = Some(0);
                        return None;
                    }
                };
                // A localized, durable inventory incident replaces the old
                // global RESOURCE_SHORTAGE diff only when its guard is actually
                // available for this managed-personal lane. Strategy lanes and
                // an unavailable guard keep the strict old path.
                let localized = self.managed_personal
                    && (fence.inventory.is_some() || rt.economic_restore_complete
                        || rt.restore.personal_review_ready);
                let prior_shortages: BTreeMap<AssetId, Cash> = if localized {
                    fence
                        .inventory
                        .as_ref()
                        .map(|guard| {
                            guard
                                .open_gaps()
                                .filter_map(|gap| {
                                    AssetId::new(&gap.asset).ok().map(|asset| {
                                        (
                                            asset,
                                            Cash::from_raw(gap.missing().unwrap_or(0)),
                                        )
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    BTreeMap::new()
                };
                let mut view = if localized {
                    // Confirmed inventory gaps, not the old volatile latch,
                    // carry shortages across fresh observations. A temporary
                    // first-sample difference therefore does not latch after
                    // it disappears, while a confirmed gap survives top-ups.
                    let mut view = match crate::account_watch::ResourceView::from_observation(
                        stamp,
                        &snapshot,
                        inputs.owner_free.clone(),
                        &inputs.owned_claims,
                        &inputs.baseline,
                        &inputs.current,
                        &prior_shortages,
                    ) {
                        Ok(view) => view,
                        Err(_) => {
                            self.resource = None;
                            self.outcome = "RESOURCE_EVIDENCE_UNPROVEN";
                            self.retry(now.start, "RESOURCE_EVIDENCE_UNPROVEN");
                            fence.resources = None;
                            fence.valid_until = Some(0);
                            return None;
                        }
                    };
                    view.external = inputs.external.clone();
                    view
                } else {
                    match self.observed_shortages.observe(
                        stamp,
                        &snapshot,
                        &inputs,
                        now.start,
                        rt.core().auth_generation(),
                    ) {
                        Ok(view) => view,
                        Err(_) => {
                            self.resource = None;
                            self.outcome = "RESOURCE_EVIDENCE_UNPROVEN";
                            self.retry(now.start, "RESOURCE_EVIDENCE_UNPROVEN");
                            fence.resources = None;
                            fence.valid_until = Some(0);
                            return None;
                        }
                    }
                };
                view.versions = start_versions.clone();
                view.stale = stale;
                if crossed_hold {
                    // A crossed component cannot clear an earlier deficit.
                    if let Some(prior) = fence.resources.as_ref() {
                        for asset in capacity.difference(&accepted) {
                            if let Some(&amount) = prior.shortages.get(asset) {
                                let missing = view.shortages.entry(asset.clone()).or_default();
                                *missing = (*missing).max(amount);
                            }
                        }
                    }
                }
                if localized {
                    match self.observe_inventory(
                        &prepared,
                        rt,
                        fence,
                        &stamp,
                        &start_versions,
                        &accepted,
                        &snapshot,
                        &inputs,
                        &view,
                        unbroadcast,
                        &now,
                    ) {
                        Ok(true) => {}
                        Ok(false) => {
                            self.resource = None;
                            fence.resources = None;
                            fence.valid_until = Some(0);
                            self.retry(now.start, "INVENTORY_EVIDENCE_PENDING");
                            return None;
                        }
                        Err(_) => {
                            self.resource = None;
                            fence.resources = None;
                            fence.valid_until = Some(0);
                            self.retry(now.start, "INVENTORY_EVIDENCE_UNPROVEN");
                            return None;
                        }
                    }
                    // The guard may have restored a durable gap after the
                    // prior map was built (e.g. lazy restore). Reflect every
                    // open incident in the current capacity projection too.
                    if let Some(guard) = fence.inventory.as_ref() {
                        for gap in guard.open_gaps() {
                            if let Ok(asset) = AssetId::new(&gap.asset) {
                                let missing = Cash::from_raw(gap.missing().unwrap_or(0));
                                view.shortages
                                    .entry(asset)
                                    .and_modify(|current| {
                                        if *current < missing {
                                            *current = missing;
                                        }
                                    })
                                    .or_insert(missing);
                            }
                        }
                    }
                }
                let diff = view.conflict.clone().or_else(|| {
                    if localized {
                        return None;
                    }
                    view.shortages.iter().find_map(|(asset, amount)| {
                        amount.is_positive().then(|| {
                            format!("RESOURCE_SHORTAGE:{}:{}", asset.as_str(), amount.to_canonical())
                        })
                    })
                });
                // Every check above passed: the single writer commits the view
                // together with the exact fill-reflection evidence it proved.
                // Failed/expired/conflicting/unaccepted parts commit nothing;
                // retained proofs are only those still valid for this cut.
                prepared.proofs.bind(snapshot.clone(), stamp, rt.core());
                if diff.is_none() {
                    // Keep all stale components unavailable. A coherent read,
                    // never a timestamp rewrite, can make them usable again.
                    if crossed_hold {
                        self.last_reservation_overlap = Some((cut.sequence, now.sequence));
                    }
                    if !view.stale.is_empty() || crossed_hold {
                        self.recheck.request();
                    }
                    self.archive = prepared.proofs.clone();
                    self.reflected_fills = inputs.retained_reflected;
                    self.reflected_fills.extend(inputs.newly_reflected);
                }
                self.resource = view.conflict.is_none().then(|| ResourceObservation {
                    archive: prepared.proofs,
                    unconfirmed_clients: inputs.unconfirmed_clients,
                    selection: prepared.selection,
                    stamp,
                    snapshot: snapshot.clone(),
                    baseline: inputs.baseline,
                    shortages: view.shortages.clone(),
                });
                fence.resources = Some(view);
                diff
            } else {
                self.binance = None;
                let personal = (rt.config.has_manual_book() || rt.config.fixed_margin_books()) && rt.config.binance.is_some()
                    && rt.config.polymarket.is_none() && unbroadcast.is_none();
                let strict = snapshot.compare(rt.core(), unbroadcast);
                self.reserved_only = false;
                let comparison = if personal {
                    match snapshot.compare_binance_holds(rt.core()) {
                        Ok(None) if super::order_isolation::range_verified(rt) || strict == Ok(None) => {
                            self.reserved_only = strict != Ok(None);
                            self.binance = Some(crate::binance::retained::Proof::capture(&snapshot, rt.core()));
                            Ok(None)
                        }
                        _ if !rt.restore.personal_review_ready => strict,
                        other => other,
                    }
                } else { strict };
                match comparison {
                    Ok(diff) => diff,
                    Err(_) => {
                        self.retry(now.start, "INCOMPLETE_EVIDENCE");
                        return None;
                    }
                }
            };
            // Publish the missing-order cut and its funding view together.
            // tick temporarily owns Protection, so read this watch directly.
            let mut missing = rt.restore.held_orders.clone();
            missing.extend(self.missing_clients().map(str::to_owned));
            fence.predecessors = rt.core().placement_predecessors(&missing).collect();
            self.coverage = snapshot.summary();
            self.next = now.start.saturating_add(self.interval);
            self.failures = 0;
            if let Some(diff) = diff {
                // Managed-personal reads may overlap unrelated asset events, so
                // they bind the exact per-asset evidence versions instead of the
                // whole-account cut sequence (and never a max-value sentinel).
                let confirmed = if self.managed_personal {
                    self.record_suspect(&diff, cut.epoch, cut.generation, None, Some(&start_versions), now.start)
                } else {
                    self.record_suspect(&diff, cut.epoch, cut.generation, Some(cut.sequence), None, now.start)
                };
                self.outcome = if confirmed {
                    "CONFLICT"
                } else {
                    "VERIFYING_DIFFERENCE"
                };
                if confirmed && !fence.conflict {
                    fence.conflict = true;
                    return Some(
                        Json::object()
                            .set("latched", Json::Bool(true))
                            .set("difference", Json::str(diff))
                            .set("cut", Json::int(cut.sequence as i64))
                            .set("observed_ns", Json::int(cut.wall))
                            .set("coverage", self.coverage.clone()),
                    );
                }
            } else {
                self.verified = Some(cut);
                self.suspect = None;
                self.outcome = "MATCHED";
                self.matched_read = self.finished_read;
                self.mark = snapshot.mark;
                self.position_marks = snapshot.position_marks.clone();
                self.public_mark_ns = snapshot.public_mark_ns;
                fence.valid_until = Some(cut.start.saturating_add(self.ttl));
                fence.proof_generation = Some(cut.generation);
            }
        }
        if self.requested_read > self.dispatched_read && !self.busy && self.failures == 0 {
            let gap = crate::account_watch::inventory_refresh::min_gap(self.interval);
            self.next = self.next.min(self.last_sent_ns.saturating_add(gap));
        }
        self.accelerate_for_hint(now.start);
        self.accelerate_resource_recheck(now.start);
        if !rt.shutdown.active() && !self.busy && now.start >= self.next {
            #[cfg(feature="interval")]
            let exclusions=crate::account_watch::expired_flat(rt.core(),now.wall);
            #[cfg(not(feature="interval"))]
            let exclusions=BTreeSet::new();
            let versions =
                crate::account_watch::current_asset_versions(rt.core(), &rt.config);
            let indexed = self.managed_personal && rt.config.product == Product::PredictionClaim;
            let (watch_input, delta) = if indexed {
                let mut delta = self.delta.prepare(rt.core());
                delta.retire = self.archive.clone();
                (crate::account_watch::WatchInput { retired: exclusions, ..Default::default() }, Some(delta))
            } else { (crate::account_watch::watch_input(rt.core(), exclusions), None) };
            if self.tx.try_send((now, versions, watch_input, delta)).is_ok() {
                if indexed { self.delta.sent(rt.core()); }
                self.busy = true;
                self.last_sent_ns = now.start;
                self.dispatched_read = self.requested_read;
                self.recheck.sent();
            } else {
                self.retry(now.start, "OBSERVER_UNAVAILABLE");
            }
        }
        None
    }
}
/// G06 evidence-bound external-gap disposition on the existing authenticated
/// personal-order control entry.  This is deliberately not reachable from a
/// local event, a balance refresh, a top-up, a timeout or a bare operator
/// confirmation: the request must name the exact active gap identity and
/// its current risk sequence, carry evidence bound to a later finalized cut,
/// and be admitted by the personal owner principal.  On success it appends
/// one RESOLVED companion through the existing risk stream.  Only the
/// Journal ACK followed by a fresh clean observation removes the asset
/// restriction; no fill, PnL or ledger balance is fabricated.
pub(super) fn inventory_gap_disposition(
    rt: &mut Runtime,
    msg: &Json,
) -> Result<Json> {
    let denied = |reason: &'static str| EconError::Unsupported(reason);
    if !rt.config.has_manual_book()
        || msg.str_field("principal")? != "private-operator"
    {
        return Err(denied("INVENTORY_DISPOSITION_AUTHORITY_REQUIRED"));
    }
    if !rt.economic_restore_complete {
        return Err(denied("INVENTORY_DISPOSITION_RESTORE_INCOMPLETE"));
    }
    let req = msg
        .get("request")
        .filter(|value| value.as_object().is_some())
        .ok_or_else(|| denied("INVENTORY_DISPOSITION_REQUEST_REQUIRED"))?;
    let operation = req.str_field("operation")?;
    if !matches!(operation, RESOLVE_INVENTORY_GAP | "DISPOSE_INVENTORY_GAP") {
        return Err(denied("INVENTORY_DISPOSITION_OPERATION_REQUIRED"));
    }
    let command_id = msg.str_field("command_id")?;
    if command_id.is_empty() || command_id.len() > 128 {
        return Err(EconError::InvalidInput(
            "INVENTORY_DISPOSITION_COMMAND_ID_INVALID".into(),
        ));
    }
    let request_id = req.str_field("request_id")?.to_owned();
    if request_id.is_empty()
        || request_id.len() > 128
        || request_id
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(EconError::InvalidInput(
            "INVENTORY_DISPOSITION_REQUEST_ID_INVALID".into(),
        ));
    }
    // The semantic request id is the idempotency key.  Retrying the same
    // request with a fresh control command id is a replay; changing any
    // bound field under the same request id is a conflict.
    let digest = Digest::of_json(
        &Json::object()
            .set("actor", Json::str("private-operator"))
            .set("request", req.clone()),
    );
    let receipt_key = format!("inventory-gap-disposition-{request_id}");
    if let Some(prior) = rt.core().risk_receipt(&receipt_key) {
        if prior.str_field("request")? != digest.hex() {
            return Err(denied("INVENTORY_DISPOSITION_CONFLICT"));
        }
        let sequence = prior.uint_field::<u64>("sequence")?;
        let value = prior.get("after").cloned().unwrap_or(Json::Null);
        let evidence_digest = value
            .get("resolution")
            .and_then(|resolution| resolution.str_field("evidence_digest").ok())
            .map(Json::str)
            .unwrap_or(Json::Null);
        return Ok(Json::object()
            .set("status", Json::str("OK"))
            .set("request_id", Json::str(&request_id))
            .set("operation", Json::str(operation))
            .set("state", Json::str("RESOLVED"))
            .set("replayed", Json::Bool(true))
            .set("disposition_sequence", Json::int(sequence as i64))
            .set(
                "durable",
                Json::Bool(sequence <= rt.journal.durable_prefix()),
            )
            .set("evidence_digest", evidence_digest));
    }
    let domain = req.str_field("domain")?;
    let account = req.str_field("account")?;
    let asset_text = req.str_field("asset")?;
    let asset = AssetId::new(asset_text)
        .map_err(|_| denied("INVENTORY_DISPOSITION_ASSET_INVALID"))?;
    if domain != rt.config.risk_domain {
        return Err(denied("INVENTORY_DISPOSITION_DOMAIN_MISMATCH"));
    }
    if account != rt.config.account {
        return Err(denied("INVENTORY_DISPOSITION_ACCOUNT_MISMATCH"));
    }
    let expected_sequence = req
        .uint_field::<u64>("expected_risk_sequence")
        .map_err(|_| denied("INVENTORY_DISPOSITION_RISK_SEQUENCE_REQUIRED"))?;
    let expected_gap = Digest::parse_hex(req.str_field("gap_digest")?)
        .map_err(|_| denied("INVENTORY_DISPOSITION_GAP_DIGEST_INVALID"))?;
    let evidence = req
        .get("evidence")
        .filter(|value| value.as_object().is_some())
        .ok_or_else(|| denied("INVENTORY_DISPOSITION_EVIDENCE_REQUIRED"))?;
    let evidence_digest = Digest::of_json(evidence);
    if let Some(given) = req.get("evidence_digest") {
        let given = given
            .as_str()
            .ok_or_else(|| denied("INVENTORY_DISPOSITION_EVIDENCE_DIGEST_INVALID"))?;
        if Digest::parse_hex(given)
            .map_err(|_| denied("INVENTORY_DISPOSITION_EVIDENCE_DIGEST_INVALID"))?
            != evidence_digest
        {
            return Err(denied("INVENTORY_DISPOSITION_EVIDENCE_MISMATCH"));
        }
    }
    if journal_admission_blocked(rt) || rt.protection.blocked {
        return Err(denied("INVENTORY_DISPOSITION_AWAITING_JOURNAL"));
    }
    let snapshot = {
        let watch = rt
            .protection
            .watch
            .as_ref()
            .ok_or_else(|| denied("INVENTORY_DISPOSITION_OBSERVER_UNAVAILABLE"))?;
        if watch.outcome != "MATCHED" {
            return Err(denied("INVENTORY_DISPOSITION_AWAITING_ACCOUNT_SYNC"));
        }
        let cut = Cut::here(rt);
        if !watch
            .verified
            .is_some_and(|verified| watch.verified_matches(verified, cut))
        {
            return Err(denied("INVENTORY_DISPOSITION_AWAITING_ACCOUNT_SYNC"));
        }
        watch
            .resource
            .as_ref()
            .map(|resource| resource.snapshot.clone())
            .ok_or_else(|| denied("INVENTORY_DISPOSITION_FRESH_OBSERVATION_REQUIRED"))?
    };
    let gap = {
        let guard = rt
            .protection
            .fence
            .inventory
            .as_ref()
            .ok_or_else(|| denied("INVENTORY_DISPOSITION_GUARD_UNAVAILABLE"))?;
        let gap = guard
            .gap(asset.as_str())
            .cloned()
            .ok_or_else(|| denied("INVENTORY_GAP_NOT_ACTIVE"))?;
        if !guard.durable(asset.as_str()) {
            return Err(denied("INVENTORY_GAP_NOT_DURABLE"));
        }
        gap
    };
    if gap.domain != domain || gap.account != account || gap.asset != asset.as_str() {
        return Err(denied("INVENTORY_DISPOSITION_GAP_MISMATCH"));
    }
    let active_scope = inventory_scope(&gap);
    let active = rt
        .core()
        .risk_record(&active_scope)
        .cloned()
        .ok_or_else(|| denied("INVENTORY_DISPOSITION_GAP_UNPROVEN"))?;
    let active_sequence = active.uint_field::<u64>("sequence")?;
    if active.get("value") != Some(&inventory_gap_value(&gap)) {
        return Err(denied("INVENTORY_DISPOSITION_GAP_CHANGED"));
    }
    if active_sequence != expected_sequence {
        return Err(denied("INVENTORY_DISPOSITION_STALE_RISK_SEQUENCE"));
    }
    if active_sequence > rt.journal.durable_prefix() {
        return Err(denied("INVENTORY_GAP_NOT_DURABLE"));
    }
    if Digest::of_json(&inventory_gap_identity(&gap)) != expected_gap {
        return Err(denied("INVENTORY_DISPOSITION_GAP_MISMATCH"));
    }
    let first = gap
        .origin
        .clone()
        .ok_or_else(|| denied("INVENTORY_DISPOSITION_ORIGIN_UNAVAILABLE"))?;
    if let Some(row) = rt.core().risk_record(&resolution_scope(&gap)) {
        if row.uint_field::<u64>("sequence")? >= active_sequence {
            return Err(denied("INVENTORY_GAP_ALREADY_RESOLVED"));
        }
    }
    let cut = snapshot
        .pm_cut
        .as_ref()
        .ok_or_else(|| denied("INVENTORY_DISPOSITION_FRESH_OBSERVATION_REQUIRED"))?;
    let live_owned = crate::account_watch::owned_claim_total(rt.core(), &asset)
        .map_err(|_| denied("INVENTORY_DISPOSITION_STATE_UNPROVEN"))?;
    let live_total = snapshot
        .balances
        .get(asset.as_str())
        .copied()
        .ok_or_else(|| denied("INVENTORY_DISPOSITION_FRESH_OBSERVATION_REQUIRED"))?;
    if live_owned.raw() != gap.owned || live_total.raw() != gap.venue_total {
        return Err(denied("INVENTORY_DISPOSITION_STATE_CHANGED"));
    }
        if !Watch::inventory_observation_clean(
            rt,
            &snapshot,
            rt.protection.unbroadcast,
            &asset,
        ) {
            return Err(denied("INVENTORY_DISPOSITION_OWN_FILL_AMBIGUOUS"));
        }
        let source = Watch::inventory_source(rt, &snapshot, &asset)
            .ok_or_else(|| denied("INVENTORY_DISPOSITION_ORIGIN_UNAVAILABLE"))?;
    if !source.follows(&first) {
        return Err(denied("INVENTORY_DISPOSITION_FRESH_OBSERVATION_REQUIRED"));
    }
        let attribution = inventory_attribution_origin(&gap, evidence)?;
        if attribution.chain != cut.chain_id
            || attribution.wallet != cut.wallet.to_ascii_lowercase()
            || attribution.height > cut.block_number
            || attribution.height < first.height
            || attribution.height == cut.block_number
                && attribution.hash != cut.block_hash.to_ascii_lowercase()
            || attribution.height == first.height && attribution.hash != first.hash
        {
            return Err(denied("INVENTORY_DISPOSITION_EVIDENCE_MISMATCH"));
        }
    let value = inventory_attribution_value(
        &gap,
        active_sequence,
        evidence,
        evidence_digest,
        &request_id,
        "private-operator",
    );
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let expected_resolved = rt
        .core()
        .risk_record(&resolution_scope(&gap))
        .map(|row| row.uint_field::<u64>("sequence"))
        .transpose()?
        .unwrap_or(0);
    let sequence = rt.core_mut().change_risk(
        &resolution_scope(&gap),
        expected_resolved,
        "private-operator",
        "authorized external attribution disposition",
        Some((&receipt_key, digest)),
        value.clone(),
        &logical,
        &mono,
    )?;
    flush_core_events(rt);
    if let Some(watch) = rt.protection.watch.as_mut() {
        // The existing resolution sync owns the ACK barrier: until the
        // RESOLVED record is covered by the durable prefix the guard keeps
        // the ACTIVE attribution veto.  After the ACK it moves to recheck
        // and still needs a later clean observation.
        watch.inventory_proofs.insert(
            gap.asset.clone(),
            ResolutionCandidate {
                gap: gap.clone(),
                source,
                active_sequence,
                value,
            },
        );
        watch.recheck.request();
    }
    Ok(Json::object()
        .set("status", Json::str("OK"))
        .set("request_id", Json::str(&request_id))
        .set("operation", Json::str(operation))
        .set("state", Json::str("RESOLVED"))
        .set("replayed", Json::Bool(false))
        .set(
            "gap_digest",
            Json::str(Digest::of_json(&inventory_gap_identity(&gap)).hex()),
        )
        .set("risk_sequence", Json::int(active_sequence as i64))
        .set("evidence_digest", Json::str(evidence_digest.hex()))
        .set("disposition_sequence", Json::int(sequence as i64))
        .set(
            "durable",
            Json::Bool(sequence <= rt.journal.durable_prefix()),
        )
        .set(
            "attributed_quantity",
            Json::str(Cash::from_raw(gap.missing().unwrap_or(0)).to_canonical()),
        ))
}
#[derive(Default)]
pub(super) struct Protection {
    cash_ack: Option<u64>,
    pub(super) guards: exit_guard::Guards,
    pub(super) pending_exits: Vec<operator::PendingExit>,
    pub(super) unbroadcast: Option<Digest>,
    limits: loss::Limits,
    fence: Fence,
    watch: Option<Watch>,
    /// Coalescing external-activity hint shared with the observer.
    hint: crate::account_watch::AccountHint,
    blocked: bool,
    release: Option<u64>,
}
pub(super) fn watching(config: &ServiceConfig) -> Result<bool> {
    let Some(v) = &config.execution_risk else {
        return Ok(false);
    };
    v.config_fields(
        "execution_risk",
        &[
            "account_watch",
            "manual_operator",
            "manual_exit",
            "protection_link",
            "refresh_ms",
            "valid_ms",
            "statistics",
            "max_quote_age_ms",
            "policies",
        ],
    )?;
    if !matches!(v.config_str("protection_link")?, None | Some("OUO" | "OCO")) {
        return Err(EconError::InvalidInput("protection_link must be OUO or OCO".into()));
    }
    Ok(v.config_bool("account_watch")?.unwrap_or(false))
}
pub(super) fn init(rt: &mut Runtime, read: Option<Read>) -> Result<()> {
    let mut p = Protection::default();
    p.hint = crate::account_watch::account_hint_for(&rt.config.account);
    if let Some(row) = rt.core().risk_record(ACCOUNT) {
        p.fence.conflict = row
            .get("value")
            .ok_or_else(unavailable)?
            .bool_field("latched")?;
    }
    if watching(&rt.config)? {
        let v = rt.config.execution_risk.as_ref().unwrap();
        let period = v
            .config_integer_in("refresh_ms", 5000, 300_000)?
            .unwrap_or(30_000);
        let ttl = v
            .config_integer_in("valid_ms", period * 2, 1_800_000)?
            .unwrap_or(period * 4);
                p.watch = Some(Watch::spawn(
                    read.ok_or(EconError::Unsupported(
                        "account watch requires native venue",
            ))?,
            period * 1_000_000,
                    ttl * 1_000_000,
                )?);
                if let Some(watch) = p.watch.as_mut() {
                    watch.managed_personal = rt.config.managed_personal_resource_scope();
                    watch.hint = p.hint.clone();
                }
                p.fence.valid_until = Some(0);
            }
    if rt.config.managed_personal_resource_scope() {
        (p.fence.inventory_quote, p.fence.inventory_bases) = inventory_dependencies(rt);
        // The scoped replay already has a verified local prefix. Install the
        // same durable inventory guard before the first observation. Waiting
        // for personal_review_ready here would require a globally matched
        // balance before the guard can attribute a shortage to its asset.
        // This neither resumes the gateway nor confirms a missing liability.
        if rt.economic_restore_complete || rt.restore.personal_review_ready
            || super::order_isolation::candidate(&rt.config, &rt.restore)
        {
            let guard = inventory_guard_from_records(rt)?;
            if let Some(watch) = p.watch.as_mut() {
                watch.inventory_sample = guard.next_sample();
            }
            p.fence.inventory = Some(guard);
        }
    }
    loss::init(rt, &mut p)?;
    p.fence.manual_reducing = super::operator::restore(&rt.config, rt.core())?;
    for contract in rt.core().capital().contracts() {
        let key = super::operator::book_key(rt.core(), &contract.strategy, "manual-reducing");
        if let Some(record) = rt.core().risk_record(&key) {
            let v=record.get("value").ok_or(EconError::Unsupported("invalid book retirement"))?;
            if !rt.config.personal_books() || v.str_field("contract")? != contract.contract_id
                || v.str_field("strategy")? != contract.strategy.as_str()
                || v.get("generation").is_some() && v.uint_field::<u64>("generation")? != contract.generation
                || v.str_field("instrument")? != contract.definition.str_field("instrument")?
                || v.str_field("product")? != rt.config.product.as_str()
                || v.str_field("venue")? != rt.config.venue_name
                || !matches!(v.str_field("state")?, "REDUCING"|"DRAINING")
                || v.str_field("state")?=="DRAINING" && contract.definition.get("manual_exit").is_none() {
                return Err(EconError::Unsupported("book retirement scope mismatch"));
            }
            p.fence.reducing_books.insert(contract.strategy.clone());
        }
    }
    if p.fence != Fence::default() {
        rt.gateway.set_risk_fence(p.fence.clone());
    }
    rt.protection = p;
    if rt.core().pending_event_count() > 0 {
        flush_core_events(rt);
    }
    Ok(())
}
/// Current instrument -> base asset map for the localized personal guard.
/// Rebuilt when a dynamic market is registered so a newly added instrument is
/// checked against its real base instead of an unknown dependency.
fn inventory_dependencies(
    rt: &Runtime,
) -> (Option<AssetId>, BTreeMap<InstrumentId, AssetId>) {
    let mut bases = BTreeMap::new();
    if let (Ok(instrument), Ok(base)) = (
        InstrumentId::new(&rt.config.instrument),
        AssetId::new(&rt.config.base),
    ) {
        bases.insert(instrument, base);
    }
    for (instrument, (base, _)) in &rt.config.spot_instruments {
        if let (Ok(instrument), Ok(base)) = (InstrumentId::new(instrument), AssetId::new(base)) {
            bases.insert(instrument, base);
        }
    }
    for instrument in rt.core().personal_markets().keys() {
        if let Some(base) = rt.core().instrument_base(instrument) {
            bases.insert(instrument.clone(), base.clone());
        }
    }
    for (_, order) in rt.core().orders() {
        if let Some(base) = rt.core().instrument_base(&order.instrument) {
            bases.insert(order.instrument.clone(), base.clone());
        }
    }
    (AssetId::new(&rt.config.quote).ok(), bases)
}
pub(super) fn registered_pair(rt:&mut Runtime){
    if rt.config.managed_personal_resource_scope() {
        let (quote, bases) = inventory_dependencies(rt);
        rt.protection.fence.inventory_quote = quote;
        rt.protection.fence.inventory_bases = bases;
    }
    if let Some(w)=rt.protection.watch.as_mut(){
        w.verified=None;
        w.next=0;
        rt.protection.fence.valid_until=Some(0);
        rt.gateway.set_risk_fence(rt.protection.fence.clone());
    }
}
pub(super) fn drain_pending(rt: &Runtime) -> bool {
    rt.protection.watch.as_ref().is_some_and(|watch| watch.busy)
        || !rt.protection.pending_exits.is_empty() || rt.protection.cash_ack.is_some()
}

/// Install the replayed inventory veto before opening the personal lane.
/// This grants no authority and performs no journal or account operation.
pub(super) fn prepare_personal_review(rt: &mut Runtime) -> Result<()> {
    if rt.config.managed_personal_resource_scope() {
        if rt.protection.fence.inventory.is_none() {
            let guard = inventory_guard_from_records(rt)?;
            let watch = rt.protection.watch.as_mut().filter(|w| w.managed_personal)
                .ok_or(EconError::Unsupported("personal account watch missing"))?;
            watch.inventory_sample = watch.inventory_sample.max(guard.next_sample());
            rt.protection.fence.inventory = Some(guard);
            rt.gateway.set_risk_fence(rt.protection.fence.clone());
        }
        Ok(())
    } else if rt.protection.binance_liabilities_matched(rt) {
        Ok(())
    } else {
        Err(EconError::Unsupported("personal current account evidence missing"))
    }
}

pub(super) fn tick(rt: &mut Runtime) {
    if rt.restore.personal_review_ready && rt.config.managed_personal_resource_scope()
        && rt.protection.fence.inventory.is_none() && prepare_personal_review(rt).is_err()
    {
        rt.protection.blocked = true;
        rt.protection.fence.valid_until = Some(0);
        rt.gateway.set_risk_fence(rt.protection.fence.clone());
        return;
    }
    if rt.protection.watch.is_none() {
        return loss::maintain(rt, false);
    }
    let mut p = std::mem::take(&mut rt.protection);
    let old = p.fence.clone();
    if p.release
        .is_some_and(|seq| seq <= rt.journal.durable_prefix())
    {
        p.fence.conflict = false;
        p.release = None;
        // A temporary failure during the ACK window never grants a fresh lease.
        if p.watch.as_ref().is_none_or(|w| {
            w.outcome != "MATCHED"
                || !w
                    .verified
                    .is_some_and(|c| w.verified_matches(c, Cut::here(rt)))
        }) {
            p.fence.valid_until = Some(0);
        }
    }
    let change = p
        .watch
        .as_mut()
        .unwrap()
        .poll(rt, &mut p.fence, p.unbroadcast);
    // Invalidate the existing gateway lease immediately on a failed read.
    // The account poll never renews it using incomplete order information.
    if rt.restore.personal_review_ready && rt.config.binance.is_some()
        && !p.watch.as_ref().is_some_and(|w| w.binance.is_some() && w.outcome == "MATCHED"
            && w.verified.is_some_and(|cut| cut.mismatch_global(Cut::here(rt), w.ttl).is_none()))
    {
        p.fence.valid_until = Some(0);
    }
    if let Some(seq) = p.cash_ack {
        if rt.journal.durable_prefix() < seq {
            p.fence.valid_until = Some(0);
        } else {
            p.cash_ack = None;
        }
    }
    let new_proof = old.valid_until != p.fence.valid_until;
    if let Some((amount, origin)) = p.watch.as_mut().and_then(|watch| watch.cash_cut.take()) {
        if change.is_none() && !p.blocked && !p.fence.conflict && p.release.is_none() && p.cash_ack.is_none()
            && p.watch.as_ref().is_some_and(|w| w.outcome == "MATCHED")
            && p.fence.resources.as_ref().is_some_and(|view| view.conflict.is_none()
                && view.stamp.fresh(rt.core().auth_generation(),rt.authority.now().ticks_ns))
        {
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono,None);
            match rt.core_mut().observe_personal_cash(amount,&origin.wallet,origin.chain,
                origin.height,&origin.hash,&logical,&mono) {
                Ok(true) => {
                    // Reobserve after the posting and its existing durable fence.
                    p.cash_ack = Some(rt.core().seq());
                    p.fence.valid_until = Some(0);
                    if let Some(w) = p.watch.as_mut() { w.recheck.request(); }
                    rt.protection = p;
                    rt.gateway.set_risk_fence(rt.protection.fence.clone());
                    flush_core_events(rt);
                    return;
                }
                Ok(false) => {}
                Err(_) => p.blocked = true,
            }
        }
    }
    if p.fence != old {
        rt.gateway.set_risk_fence(p.fence.clone());
    }
    if let Some(after) = change {
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let seq = rt
            .core()
            .risk_record(ACCOUNT)
            .and_then(|v| v.uint_field("sequence").ok())
            .unwrap_or(0);
        if rt
            .core_mut()
            .change_risk(
                ACCOUNT,
                seq,
                "account-observer",
                "confirmed difference",
                None,
                after,
                &logical,
                &mono,
            )
            .is_err()
        {
            p.blocked = true;
        } else {
            flush_core_events(rt);
        }
    }
    let inventory_wrote = match inventory_sync(rt, &mut p.fence) {
        Ok(wrote) => wrote,
        Err(_) => {
            p.blocked = true;
            false
        }
    };
    let resolution_wrote = match inventory_resolution_sync(rt, &mut p.fence, p.watch.as_mut()) {
        Ok(wrote) => wrote,
        Err(_) => {
            p.blocked = true;
            false
        }
    };
    rt.protection = p;
    capital::refresh_risk_fence(rt);
    if inventory_wrote || resolution_wrote {
        flush_core_events(rt);
    }
    loss::maintain(rt, new_proof);
}

/// Re-evaluate the volatile resource view after a Core event batch.  This is
/// intentionally not a Journal event and never posts a balance.  It updates the
/// already-shared Fence so the actual writer excludes only its own reservation
/// and still deducts every other unreflected obligation.
pub(super) fn refresh_resource(rt: &mut Runtime) {
    refresh_resource_after(rt, &[]);
}

pub(super) fn refresh_resource_after(rt: &mut Runtime, events: &[myrmeon_core::event::DomainEvent]) {
    // A first lost response can invalidate the previous matched observation
    // before the watch has entered reservation-only mode. Request the existing
    // bounded read now. No new account fence and no renewal of the old proof.
    if !rt.restore.personal_review_ready && !rt.protection.reservations_only()
        && rt.config.binance.is_some() && rt.core().capital_domain_uncertain()
    {
        if let Some(watch) = rt.protection.watch.as_ref() {
            if watch.binance.as_ref().is_some_and(|proof| !proof.still_funded(rt.core())) {
                watch.hint.notify();
            }
        }
    }
    if (rt.restore.personal_review_ready || rt.protection.reservations_only()) && rt.config.binance.is_some() {
        // The same shared Fence is read at the gateway's first write. Local
        // events can only narrow a live lease, never extend its observation.
        if !rt.protection.binance_funded(rt) {
            if let Some(w) = rt.protection.watch.as_mut() {
                w.binance = None;
                w.next = 0;
            }
            rt.protection.fence.valid_until = Some(0);
            rt.gateway.set_risk_fence(rt.protection.fence.clone());
        }
        return;
    }
    let Some(observed) = rt
        .protection
        .watch
        .as_ref()
        .filter(|w| w.managed_personal)
        .and_then(|w| w.resource.as_ref())
    else {
        return;
    };
    let missing = super::order_isolation::missing_clients(rt);
    let predecessors: std::sync::Arc<[_]> = rt.core().placement_predecessors(&missing).collect();
    let stamp = observed.stamp;
    let subset = observed.selection.as_ref().and_then(|s| s.updated(rt.core()));
    let inputs = match crate::account_watch::resource_current(subset.as_ref(), rt.core()) {
        Ok(inputs) => inputs,
        Err(reason) => {
            if let Some(watch) = rt.protection.watch.as_mut() {
                watch.resource = None;
            }
            let mut invalid = crate::account_watch::ResourceView::default();
            invalid.stamp = stamp;
            invalid.conflict = Some(reason);
            rt.protection.fence.resources = Some(invalid);
            rt.protection.fence.valid_until = Some(0);
            rt.gateway.set_risk_fence(rt.protection.fence.clone());
            return;
        }
    };
    let expanded = observed.archive.restore_debits(&inputs, &observed.baseline);
    let view = match crate::account_watch::ResourceView::project_local(
        observed.stamp,
        &observed.snapshot,
        inputs,
        expanded.as_ref().unwrap_or(&observed.baseline),
        &observed.shortages,
        rt.protection.fence.resources.as_ref(),
    ).and_then(|mut view| {
        view.posted_since_cut(rt.core(), events, &observed.shortages)?;
        Ok(view)
    }) {
        Ok(view) => view,
        Err(_) => {
            if let Some(watch) = rt.protection.watch.as_mut() {
                watch.resource = None;
            }
            let mut invalid = crate::account_watch::ResourceView::default();
            invalid.stamp = stamp;
            invalid.conflict = Some("RESOURCE_EVIDENCE_INVALID".into());
            rt.protection.fence.resources = Some(invalid);
            rt.protection.fence.valid_until = Some(0);
            rt.gateway.set_risk_fence(rt.protection.fence.clone());
            return;
        }
    };
    // A local event may be newer than the last venue snapshot. Keep its
    // provisional block on the Fence only, never in the next watch sample.
    let resource_changed = rt.protection.fence.resources.as_ref() != Some(&view);
    if resource_changed || rt.protection.fence.predecessors != predecessors {
        rt.protection.fence.predecessors = predecessors;
        // A booked buy may make the owner's shares exceed the old wallet
        // total even if no read straddled the fill. Only a newly larger
        // provisional deficit should request another observation.
        if resource_changed && view.conflict.is_none() {
            if let Some(watch) = rt.protection.watch.as_mut().filter(|w| w.managed_personal) {
                watch.recheck.request();
            }
        }
        rt.protection.fence.resources = Some(view);
        rt.gateway.set_risk_fence(rt.protection.fence.clone());
    }
}

/// Per-asset dependency check shared by PREVIEW, step and the final Gateway
/// write. Sells depend on their outcome token; buys also depend on the token
/// whose target they restore (and on shared pUSD).  A successful whole-account
/// sync is not the same thing as one action being ready: a stale or missing
/// dependency asset blocks the action at all three gates with the same reason.
pub(super) fn inventory_terms_deny(rt: &Runtime, terms: &Json) -> Option<&'static str> {
    let order = terms.get("order")?;
    let product = Product::parse(order.str_field("product").ok()?).ok()?;
    if product == Product::Perpetual {
        return None;
    }
    let instrument = InstrumentId::new(order.str_field("instrument").ok()?).ok()?;
    let side = Side::parse(order.str_field("side").ok()?).ok()?;
    let mut assets = Vec::new();
    let Some(base) = rt.core().instrument_base(&instrument) else {
        return rt
            .protection
            .fence
            .inventory
            .as_ref()
            .map(|_| "ACCOUNT_INVENTORY_DEPENDENCIES_UNKNOWN");
    };
    assets.push(base.clone());
    if side == Side::Buy {
        let Ok(quote) = AssetId::new(&rt.config.quote) else {
            return Some("ACCOUNT_INVENTORY_DEPENDENCIES_UNKNOWN");
        };
        assets.push(quote);
    }
    // PREVIEW calls this function directly, so the account-level lease and
    // conflict checks admission already performs must be part of its verdict.
    if rt.config.has_manual_book() {
        let owner = StrategyId::new("desk-tickets").ok()?;
        let reduction = rt.core().personal_reduction_available(&owner, terms, None).unwrap_or(false);
        if let Some(reason) = rt.protection.personal_restriction(rt, &owner, reduction) {
            return Some(reason);
        }
    }
    if let Some(reason) = rt
        .protection
        .fence
        .inventory_asset_block(&assets)
        .map(inventory_reason)
    {
        return Some(reason);
    }
    resource_dependencies_deny(rt, &assets)
}

/// Readiness of the assets one action depends on, without the owner's budget
/// ceiling.  Missing target evidence is scoped to the action, not a global
/// account block: an independent action whose own assets are observed remains
/// ready.
fn resource_dependencies_deny(rt: &Runtime, assets: &[AssetId]) -> Option<&'static str> {
    let Some(resource) = rt.protection.fence.resources.as_ref() else {
        return rt
            .protection
            .watch
            .as_ref()
            .filter(|watch| watch.managed_personal)
            .map(|_| "ACCOUNT_RESOURCE_UNOBSERVED");
    };
    resource.dependency_reason(assets, rt.core().auth_generation(), rt.authority.now().ticks_ns)
}

/// Read-only observation identity for PREVIEW responses. None means no
/// current-resource observation exists (for example before the first watch).
pub(super) fn resource_observation_stamp(rt: &Runtime) -> Option<(u64, u64, u64)> {
    rt.protection.fence.resources.as_ref().map(|resource| {
        (
            resource.stamp.generation,
            resource.stamp.epoch,
            resource.stamp.start_sequence,
        )
    })
}

fn observation_readiness(rt: &Runtime, fence: &Fence) -> (Json, Vec<Json>) {
    let resource = fence.resources.as_ref();
    let generation = rt.core().auth_generation();
    let now = rt.authority.now().ticks_ns;
    // Tracked assets stay visible even when this read omitted them: an absent
    // target is reported as "not observed", not silently dropped from readiness.
    let tracked = crate::account_watch::resource_asset_set(rt.core(), &rt.config);
    let assets = tracked
        .iter()
        .map(|asset| {
            let observed = resource.is_some_and(|view| view.assets.contains_key(asset));
            let reason = match resource {
                Some(view) => view.dependency_reason(std::slice::from_ref(asset), generation, now),
                None => Some("ACCOUNT_RESOURCE_UNOBSERVED"),
            };
            Json::object()
                .set("asset", Json::str(asset.as_str()))
                .set("observed", Json::Bool(observed))
                .set("ready", Json::Bool(reason.is_none()))
                .set("reason", reason.map(Json::str).unwrap_or(Json::Null))
                .set(
                    "version",
                    resource
                        .and_then(|view| view.versions.get(asset))
                        .map(|v| Json::int(*v as i64))
                        .unwrap_or(Json::Null),
                )
                .set(
                    "stale",
                    Json::Bool(resource.is_some_and(|view| view.stale.contains(asset))),
                )
                .set(
                    "shortage",
                    resource
                        .and_then(|view| view.shortages.get(asset))
                        .filter(|v| v.is_positive())
                        .map(|v| Json::str(v.to_canonical()))
                        .unwrap_or(Json::Null),
                )
        })
        .collect();
    let observation = resource
        .map(|view| {
            Json::object()
                .set("generation", Json::int(view.stamp.generation as i64))
                .set("epoch", Json::int(view.stamp.epoch as i64))
                .set("start_sequence", Json::int(view.stamp.start_sequence as i64))
                .set("end_sequence", Json::int(view.stamp.end_sequence as i64))
                .set("observed_ns", Json::int(view.stamp.observed_ns))
                .set("valid_until_ns", Json::int(view.stamp.valid_until_ns))
                .set("stale", Json::Bool(!view.stamp.fresh(generation, now)))
                .set("conflict", view.conflict.clone().map(Json::str).unwrap_or(Json::Null))
        })
        .unwrap_or(Json::Null);
    (observation, assets)
}

/// Read-only readiness for one proposed action: separates whole-account sync
/// success from per-action asset readiness and names the versions and cut that
/// produced the verdict.  It never creates authority, reserves funds or writes.
pub(super) fn action_readiness(rt: &Runtime, terms: &Json) -> Json {
    let order = terms.get("order");
    let product = order
        .and_then(|o| o.str_field("product").ok())
        .and_then(|text| Product::parse(text).ok());
    let instrument = order
        .and_then(|o| o.str_field("instrument").ok())
        .and_then(|text| InstrumentId::new(text).ok());
    let side = order
        .and_then(|o| o.str_field("side").ok())
        .and_then(|text| Side::parse(text).ok());
    let resource = rt.protection.fence.resources.as_ref();
    let generation = rt.core().auth_generation();
    let now = rt.authority.now().ticks_ns;
    let mut roles: Vec<(AssetId, &'static str)> = Vec::new();
    if let (Some(product), Some(instrument)) = (product, instrument.as_ref()) {
        if product != Product::Perpetual {
            if let Some(base) = rt.core().instrument_base(instrument) {
                roles.push((base.clone(), "base"));
                if side == Some(Side::Buy) {
                    if let Ok(quote) = AssetId::new(&rt.config.quote) {
                        roles.push((quote, "quote"));
                    }
                }
            }
        }
    }
    let assets: Vec<Json> = roles
        .iter()
        .map(|(asset, role)| {
            let reason = match resource {
                Some(view) => view.dependency_reason(std::slice::from_ref(asset), generation, now),
                None => Some("ACCOUNT_RESOURCE_UNOBSERVED"),
            };
            Json::object()
                .set("asset", Json::str(asset.as_str()))
                .set("role", Json::str(*role))
                .set("observed", Json::Bool(resource.is_some_and(|v| v.assets.contains_key(asset))))
                .set(
                    "stale",
                    Json::Bool(resource.is_some_and(|v| v.stale.contains(asset))),
                )
                .set(
                    "shortage",
                    resource
                        .and_then(|v| v.shortages.get(asset))
                        .filter(|v| v.is_positive())
                        .map(|v| Json::str(v.to_canonical()))
                        .unwrap_or(Json::Null),
                )
                .set(
                    "version",
                    resource
                        .and_then(|v| v.versions.get(asset))
                        .map(|v| Json::int(*v as i64))
                        .unwrap_or(Json::Null),
                )
                .set("ready", Json::Bool(reason.is_none()))
                .set("reason", reason.map(Json::str).unwrap_or(Json::Null))
        })
        .collect();
    let sync_reason = rt.protection.account_sync_reason(rt);
    let action_reason = inventory_terms_deny(rt, terms);
    let (observation, _) = observation_readiness(rt, &rt.protection.fence);
    Json::object()
        .set("sync_ready", Json::Bool(sync_reason.is_none()))
        .set(
            "sync_reason",
            sync_reason.map(Json::str).unwrap_or(Json::Null),
        )
        .set("action_ready", Json::Bool(action_reason.is_none()))
        .set(
            "action_reason",
            action_reason.map(Json::str).unwrap_or(Json::Null),
        )
        .set(
            "action",
            Json::object()
                .set(
                    "product",
                    product.map(|p| Json::str(p.as_str())).unwrap_or(Json::Null),
                )
                .set(
                    "instrument",
                    instrument
                        .map(|i| Json::str(i.as_str()))
                        .unwrap_or(Json::Null),
                )
                .set(
                    "side",
                    side.map(|s| Json::str(s.as_str())).unwrap_or(Json::Null),
                ),
        )
        .set("assets", Json::array(assets))
        .set("observation", observation)
}

/// Read-only probe of the exact final write fence the Gateway applies before a
/// send.  Used by gate-consistency checks; it never creates authority.
pub(super) fn final_write_ready(rt: &Runtime, order: &myrmeon_core::event::ApprovedOrderRef, now: i64) -> bool {
    !rt.protection.fence.order(order, now)
}

/// Shared exact check for a proposed new personal order.  Neither PREVIEW nor
/// admission creates authority or reserves funds here; Core remains the only
/// place that atomically moves free -> reserved.  The actual writer re-checks
/// the same resource view through `Fence::order`.
pub(super) fn resource_requirement_deny(
    rt: &Runtime,
    owner: &StrategyId,
    asset: &AssetId,
    worst: Cash,
) -> Option<&'static str> {
    let Some(resource) = rt.protection.fence.resources.as_ref() else {
        return rt.protection.watch.as_ref()
            .filter(|watch| watch.managed_personal)
            .map(|_| "ACCOUNT_RESOURCE_UNOBSERVED");
    };
    if resource.conflict.is_some() {
        return Some("ACCOUNT_RESOURCE_CONFLICT");
    }
    if !resource
        .stamp
        .fresh(rt.core().auth_generation(), rt.authority.now().ticks_ns)
    {
        return Some("ACCOUNT_RESOURCE_STALE");
    }
    if resource.stale.contains(asset) {
        return Some("ACCOUNT_RESOURCE_STALE");
    }
    if let Some(block) = rt
        .protection
        .fence
        .inventory_asset_block(std::slice::from_ref(asset))
    {
        return Some(inventory_reason(block));
    }
    if resource
        .shortages
        .get(asset)
        .is_some_and(|value| value.is_positive())
    {
        return Some("ACCOUNT_RESOURCE_SHORTAGE");
    }
    match resource.ceiling_for_new(owner, asset) {
        Some(ceiling) if worst <= ceiling => None,
        Some(_) => Some("RESOURCE_BUDGET_INSUFFICIENT"),
        None => Some("ACCOUNT_RESOURCE_UNOBSERVED"),
    }
}

/// An explicit ceiling limits eligibility. It never reprices a registration.
pub(super) fn personal_fee_ceiling(
    rt: &Runtime,
    instrument: &InstrumentId,
    declared: myrmeon_core::fixed::Bps,
) -> std::result::Result<myrmeon_core::fixed::Bps, &'static str> {
    let fee = rt.core().instrument_fee_bps(instrument).map_err(|_| "RESOURCE_TERMS_INVALID")?;
    if declared.0 < fee.0 {
        return Err("ORDER_FEE_LIMIT");
    }
    Ok(fee)
}

/// Personal terms-level entry point for `personal::step` (before
/// `core.admit_personal_request`) and for an explicitly non-reserving PREVIEW.
/// `reference` is the same quote used by Core for a marketable personal order.
/// It handles Spot/PredictionClaim; a perpetual personal order remains on the
/// old strict resource lane and returns fail-closed here.
pub(super) fn personal_terms_resource_deny(
    rt: &Runtime,
    owner: &StrategyId,
    terms: &Json,
    reference: myrmeon_core::fixed::Price,
) -> Option<&'static str> {
    if let Some(reason) = inventory_terms_deny(rt, terms) {
        return Some(reason);
    }
    if rt.protection.fence.resources.is_none() {
        return rt.protection.watch.as_ref()
            .filter(|watch| watch.managed_personal)
            .map(|_| "ACCOUNT_RESOURCE_UNOBSERVED");
    }
    let order = match terms.get("order") {
        Some(value) => value,
        None => return Some("RESOURCE_TERMS_INVALID"),
    };
    let product_text = match order.str_field("product") {
        Ok(value) => value,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    let product = match Product::parse(product_text) {
        Ok(product) => product,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    if product == Product::Perpetual {
        return Some("ACCOUNT_RESOURCE_UNOBSERVED");
    }
    let side_text = match order.str_field("side") {
        Ok(value) => value,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    let side = match Side::parse(side_text) {
        Ok(side) => side,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    let instrument_text = match order.str_field("instrument") {
        Ok(value) => value,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    let instrument = match InstrumentId::new(instrument_text) {
        Ok(instrument) => instrument,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    let quantity_text = match order.str_field("quantity") {
        Ok(value) => value,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    let quantity = match myrmeon_core::fixed::Qty::parse(quantity_text) {
        Ok(quantity) => quantity,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    if !quantity.is_positive() {
        return Some("RESOURCE_TERMS_INVALID");
    }
    let price = match order.config_str("price") {
        Ok(Some(text)) => match myrmeon_core::fixed::Price::parse(text) {
            Ok(price) => price,
            Err(_) => return Some("RESOURCE_TERMS_INVALID"),
        },
        Ok(None) => reference,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    let declared = match order.int_field("fee_upper_bps") {
        Ok(value) => match myrmeon_core::fixed::Bps::new(value) {
            Ok(bps) => bps,
            Err(_) => return Some("RESOURCE_TERMS_INVALID"),
        },
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    // Reserve at the venue's current fee rule (per minimum unit, rounded up by
    // `fee_ceil`), not at whatever lower ceiling the caller claimed.
    let fee_bps = match personal_fee_ceiling(rt, &instrument, declared) {
        Ok(fee) => fee,
        Err(reason) => return Some(reason),
    };
    let kind = order.str_field("order_type").unwrap_or("");
    let quantity_kind = order.str_field("quantity_kind").unwrap_or("");
    let quote = match AssetId::new(&rt.config.quote) {
        Ok(quote) => quote,
        Err(_) => return Some("RESOURCE_TERMS_INVALID"),
    };
    let (asset, worst) = if side == Side::Buy {
        if product == Product::Spot && kind == "MARKET" {
            // A BASE market buy holds the entire approved cap, not the current
            // mark times quantity. PREVIEW may have no reference price yet.
            let Ok(Some((_, _, total))) = rt.core().personal_spot_buy_reserve(terms) else {
                return Some("PERSONAL_PAYMENT_CAP_REQUIRED");
            };
            (quote, total)
        } else if product == Product::PredictionClaim
            && quantity_kind == "TOTAL_PUSD"
            && matches!(kind, "FAK" | "FOK")
        {
            let total = match Cash::parse(order.str_field("quantity").unwrap_or("")) {
                Ok(total) => total,
                Err(_) => return Some("RESOURCE_TERMS_INVALID"),
            };
            let budget = match myrmeon_core::event::BuyBudget::fund(total, fee_bps) {
                Ok(budget) => budget,
                Err(_) => return Some("RESOURCE_TERMS_INVALID"),
            };
            (quote, budget.total)
        } else {
            if !price.is_positive() {
                return Some("RESOURCE_TERMS_INVALID");
            }
            let principal = match price.mul_qty_ceil(quantity) {
                Ok(principal) => principal,
                Err(_) => return Some("RESOURCE_TERMS_INVALID"),
            };
            let fee = if product == Product::PredictionClaim
                || matches!(rt.config.spot_fees, myrmeon_core::event::SpotFeePolicy::Quote)
            {
                match principal.fee_ceil(fee_bps) {
                    Ok(fee) => fee,
                    Err(_) => return Some("RESOURCE_TERMS_INVALID"),
                }
            } else {
                Cash::ZERO
            };
            let worst = match principal.checked_add(fee) {
                Ok(worst) => worst,
                Err(_) => return Some("RESOURCE_TERMS_INVALID"),
            };
            (quote, worst)
        }
    } else {
        let asset = match rt.core().instrument_base(&instrument) {
            Some(asset) => asset.clone(),
            None => return Some("RESOURCE_TERMS_INVALID"),
        };
        let quantity = Cash::from(quantity);
        let fee = if matches!(rt.config.spot_fees, myrmeon_core::event::SpotFeePolicy::Base)
            && product != Product::PredictionClaim
        {
            match quantity.fee_ceil(fee_bps) {
                Ok(fee) => fee,
                Err(_) => return Some("RESOURCE_TERMS_INVALID"),
            }
        } else {
            Cash::ZERO
        };
        let worst = match quantity.checked_add(fee) {
            Ok(worst) => worst,
            Err(_) => return Some("RESOURCE_TERMS_INVALID"),
        };
        (asset, worst)
    };
    resource_requirement_deny(rt, owner, &asset, worst)
}
impl Protection {
    pub(super) fn restrict_to_reductions(&mut self, gateway: &gateway::GatewayWriter, owner: StrategyId) {
        self.fence.reducing_books.insert(owner);
        gateway.set_risk_fence(self.fence.clone());
    }
    pub(super) fn retire_reduction(&mut self, gateway: &gateway::GatewayWriter, owner: &StrategyId) {
        if self.fence.reducing_books.remove(owner) {
            gateway.set_risk_fence(self.fence.clone());
        }
    }
    pub(super) fn reducing(&self, owner: &StrategyId) -> bool {
        self.fence.manual_reducing.as_ref() == Some(owner) || self.fence.reducing_books.contains(owner)
    }
    pub(super) fn reducing_books(&self) -> impl Iterator<Item=&StrategyId> {
        self.fence.reducing_books.iter()
    }
    pub(super) fn observation_expiry(&self) -> Option<i64> {
        self.fence.valid_until
    }
    pub(super) fn deny(
        &self,
        core: &EconomicCore,
        proposal: &DecisionProposal,
        mono: &MonoTime,
    ) -> bool {
        self.fence != Fence::default()
            && self.fence.proposal(
                core,
                &proposal.strategy_instance,
                &proposal.actions,
                mono.ticks_ns,
                proposal.auth_generation,
            )
    }
    pub(super) fn restriction(&self, proposal: &DecisionProposal, mono: &MonoTime) -> &'static str {
        self.fence.restriction(&proposal.strategy_instance, false, mono.ticks_ns, proposal.auth_generation)
            .unwrap_or("ACCOUNT_PROTECTION")
    }
    // Isolation needs full authority even when a sale reduces exposure.
    pub(super) fn independent_spot_ready(&self, rt: &Runtime, strategy: &StrategyId) -> bool {
        self.account_sync_reason(rt).is_none()
            && self.fence.restriction(strategy, false, rt.authority.now().ticks_ns,
                rt.core().auth_generation()).is_none()
    }

    pub(super) fn worker_lease_ready(&self, rt: &Runtime, strategy: &StrategyId) -> bool {
        self.account_sync_reason(rt).is_none()
            && self.fence.worker_lease_restriction(
                strategy, super::operator::exit_requested(rt, strategy),
                rt.authority.now().ticks_ns, rt.core().auth_generation(),
            ).is_none()
    }

    pub(super) fn account_sync_reason(&self, rt: &Runtime) -> Option<&'static str> {
        if self.fence.conflict {
            Some("ACCOUNT_CONFLICT")
        } else if self.blocked {
            Some("ACCOUNT_PROTECTION_BLOCKED")
        } else if self.watch.is_none() {
            Some("ACCOUNT_WATCH_DISABLED")
        } else if self.release.is_some() || self.uncertain(rt) {
            Some(self.wait_reason(rt))
        } else {
            None
        }
    }
    // This never grants authority. The caller must prove reduction against
    // the actual open position and reserved amount before passing true.
    pub(super) fn personal_restriction(
        &self, rt: &Runtime, owner: &StrategyId, reduction: bool,
    ) -> Option<&'static str> {
        if !rt.config.has_manual_book() || owner.as_str() != "desk-tickets" {
            return Some("PERSONAL_OWNER_REQUIRED");
        }
        if let Some(reason) = self.account_sync_reason(rt) {
            return Some(reason);
        }
        // Match the scoped dispatch requirement before installing an order.
        // Until-deadline requests can wait here without consuming a new ID or
        // being sealed as not sent at the Journal barrier.
        if super::recovery_review::shared_conflict(rt) {
            return Some("RECOVERY_SHARED_CONFLICT");
        }
        if super::order_isolation::required(rt) {
            if let Err(reason) = rt.core().checked_order_scope(&super::order_isolation::missing_clients(rt)) {
                return Some(reason);
            }
            if !super::order_isolation::range_verified(rt) {
                return Some("CLIENT_RANGE_UNAVAILABLE");
            }
            if !self.holds_verified(rt, None) {
                return Some(match rt.config.product {
                    Product::PredictionClaim => "PREDICTION_RESERVATION_UNVERIFIED",
                    Product::Spot => "SPOT_RESERVATION_UNVERIFIED",
                    Product::Perpetual => "MARGIN_RESERVATION_UNVERIFIED",
                });
            }
            if rt.restore.personal_review_ready && rt.config.managed_personal_resource_scope()
                && self.fence.inventory.is_none() {
                return Some("AWAITING_ACCOUNT_RECHECK");
            }
        }
        if reduction && self.reducing(owner) && !super::operator::durable_reduction_only(rt, owner) {
            return Some("REDUCTION_NOT_RELEASED");
        }
        self.fence.restriction(owner, reduction, rt.authority.now().ticks_ns,
                               rt.core().auth_generation())
    }
    pub(super) fn pending_account_proof(&self, rt: &Runtime) -> bool {
        self.watch.is_some() && !self.fence.conflict && !self.blocked
            && (self.uncertain(rt) || self.release.is_some())
    }
    pub(super) fn wait_reason(&self, rt: &Runtime) -> &'static str {
        if self.fence.conflict { "ACCOUNT_CONFLICT" }
        else if self.blocked { "ACCOUNT_PROTECTION_BLOCKED" }
        else if self
            .fence
            .resources
            .as_ref()
            .is_some_and(|resource| resource.conflict.is_some())
        { "ACCOUNT_RESOURCE_CONFLICT" }
        else if self
            .fence
            .resources
            .as_ref()
            .is_some_and(|resource| {
                self.fence.inventory.is_none()
                    && resource.shortages.values().any(|v| v.is_positive())
            })
        { "ACCOUNT_RESOURCE_SHORTAGE" }
        else if self.watch.as_ref().is_some_and(|w| w.verified.is_none()) { "AWAITING_ACCOUNT_SYNC" }
        else if self.fence.stale(rt.core().auth_generation(),rt.authority.now().ticks_ns) { "ACCOUNT_EVIDENCE_EXPIRED" }
        else { "AWAITING_ACCOUNT_RECHECK" }
    }
    /// A matched watch can still have an asset-local gap or a wallet
    /// surplus. Neither is evidence of cash owned by the personal book.
    pub(super) fn desk_draw_limit(&self, rt: &Runtime, owner: &StrategyId) -> Option<Cash> {
        let core = rt.core();
        let quote = &core.config().quote;
        let free = core.ledger().strategy(owner)?.assets.balance(quote).free;
        if rt.config.product != Product::PredictionClaim {
            return Some(free);
        }
        let watch = self.watch.as_ref()?;
        let view = self.fence.resources.as_ref()?;
        if !watch.managed_personal || view.stamp.epoch != rt.restore.epoch
            || view.stamp.observed_wall_ns != watch.verified?.wall
            || view.assets.get(quote)?.total != core.ledger().total(quote).ok()?
            || self.cash_ack.is_some() || watch.cash_cut.is_some()
            || resource_dependencies_deny(rt, std::slice::from_ref(quote)).is_some()
        {
            return None;
        }
        view.desk_draw_limit(owner, quote, free)
    }

    pub(super) fn missing_clients(&self) -> impl Iterator<Item = &str> {
        self.watch.iter().flat_map(|w| w.missing_clients())
    }

    pub(super) fn reservations_only(&self) -> bool {
        self.watch.as_ref().is_some_and(|w| w.reserved_only)
    }

    // Normalize product-specific measurements here. Admission and risk scope
    // have no knowledge of the remote API or its error vocabulary.
    pub(super) fn holds_verified(&self, rt: &Runtime, client: Option<&str>) -> bool {
        if self.uncertain(rt) || self.release.is_some() { return false; }
        match rt.config.product {
            Product::PredictionClaim => self.fence.resources.is_some()
                && rt.core().prediction_recovery_holds().is_some_and(|holds|
                    client.is_none_or(|id| holds.iter().any(|h| h.client_order_id == id))),
            Product::Spot | Product::Perpetual => self.binance_funded(rt),
        }
    }

    pub(super) fn binance_funded(&self, rt: &Runtime) -> bool {
        !self.uncertain(rt) && self.release.is_none() && (rt.config.manual_orders_authorized() || rt.config.fixed_margin_books()) && rt.config.binance.is_some()
            && rt.config.polymarket.is_none() && !rt.config.perp_hedge_mode
            && self.watch.as_ref().is_some_and(|w| w.outcome == "MATCHED"
                && w.verified.is_some_and(|cut| cut.mismatch_global(Cut::here(rt), w.ttl).is_none())
                && w.binance.as_ref().is_some_and(|proof| proof.still_funded(rt.core())))
    }

    /// A current-account proof for the personal scope. Never a history,
    /// restart, authority or permission to resubmit the retained order.
    pub(super) fn reverse_open(&self, rt: &Runtime, order: &myrmeon_core::oms::OrderEntry) -> bool {
        self.watch.as_ref().is_some_and(|w| w.outcome == "MATCHED"
            && w.verified.is_some_and(|cut| w.verified_matches(cut, Cut::here(rt)))
            && w.binance.as_ref().is_some_and(|proof| proof.confirms_open(order)))
    }

    pub(super) fn binance_liabilities_matched(&self, rt: &Runtime) -> bool {
        self.restart_matched(rt) && self.binance_funded(rt)
    }
    pub(super) fn restart_matched(&self, rt:&Runtime)->bool {
        !self.uncertain(rt) && self.release.is_none() && self.watch.as_ref().is_some_and(|w|
            w.outcome=="MATCHED" && w.verified.is_some_and(|cut|w.verified_matches(cut,Cut::here(rt))))
    }
    #[cfg(any(feature="interval", test))]
    pub(super) fn refresh_after_restart(&mut self) {
        if let Some(w)=&mut self.watch { w.next=0; }
    }
    #[cfg(test)]
    pub(super) fn observed_fence(&self) -> Fence {
        self.fence.clone()
    }
    pub(super) fn uncertain(&self, rt: &Runtime) -> bool {
        self.blocked
            || self.watch.as_ref().is_some_and(|w| w.suspect.is_some())
            || self.fence.conflict
            || self.fence.resources.as_ref().is_some_and(|resource| {
                resource.conflict.is_some()
                    || (self.fence.inventory.is_none()
                        && resource.shortages.values().any(|v| v.is_positive()))
                    || !resource
                        .stamp
                        .fresh(rt.core().auth_generation(), rt.authority.now().ticks_ns)
            })
            || self
                .fence
                .stale(rt.core().auth_generation(), rt.authority.now().ticks_ns)
    }
    pub(super) fn request_account_read(&mut self) -> Option<i64> {
        let watch = self.watch.as_mut()?;
        if watch.requested_read == watch.dispatched_read {
            watch.requested_read = watch.requested_read.checked_add(1)?;
        }
        Some(watch.requested_read)
    }

    fn cash_status(&self, rt: &Runtime) -> Option<Json> {
        let core = rt.core();
        let quote = &core.config().quote;
        let owner = StrategyId::new("desk-tickets").ok()?;
        let reserved = core.ledger().strategies().try_fold(Cash::ZERO, |v, (_, book)|
            v.checked_add(book.assets.balance(quote).reserved)).ok()?;
        let free = core.spendable_cash(&owner).ok()?;
        let desk = core.ledger().strategy(&owner).map(|book| book.assets.balance(quote).free)
            .unwrap_or(Cash::ZERO).min(free);
        let shared = free.checked_sub(desk).ok()?;
        let (available, venue, (external_hold, external_fee_bound)) = match self.fence.resources.as_ref() {
            Some(view) if view.stamp.fresh(core.auth_generation(), rt.authority.now().ticks_ns)
                && self.fence.inventory_asset_block(std::slice::from_ref(quote)).is_none() =>
                (view.ceiling_for_new(&owner, quote)?, Some(view.assets.get(quote)?.available),
                    view.external_reserves(quote)),
            None if !self.watch.as_ref()?.managed_personal || rt.config.product == Product::Perpetual =>
                (free, None, (None, None)),
            _ => return None,
        };
        let amount = |value: Option<Cash>| value.map(|v| Json::str(v.to_canonical())).unwrap_or(Json::Null);
        Some(Json::object().set("asset", Json::str(quote.as_str()))
            .set("financial_revision", Json::int(core.financial_revision() as i64))
            .set("reserved", Json::str(reserved.to_canonical()))
            .set("desk_free", Json::str(desk.to_canonical()))
            .set("shared_free", Json::str(shared.to_canonical()))
            .set("ledger_free", Json::str(free.to_canonical()))
            .set("venue_free", amount(venue))
            .set("external_hold", amount(external_hold))
            .set("external_fee_bound", amount(external_fee_bound))
            .set("available", Json::str(available.min(free).to_canonical())))
    }

    pub(super) fn status(&self, rt: &Runtime) -> Json {
        let now = rt.authority.now().ticks_ns;
        let valid =
            self.fence.valid_until.is_some() && !self.fence.stale(rt.core().auth_generation(), now);
        let watch = self
            .watch
            .as_ref()
            .map(|w| {
                Json::object()
                    .set("state", Json::str(w.outcome))
                    .set("read_finished", Json::int(w.finished_read))
                    .set("read_matched", Json::int(w.matched_read))
                    .set("cash", if valid && w.outcome == "MATCHED" && rt.config.has_manual_book() {
                        self.cash_status(rt).unwrap_or(Json::Null)
                    } else { Json::Null })
                    .set("discarded_cuts", Json::int(w.discarded.min(i64::MAX as u64) as i64))
                    .set("last_reservation_overlap", w.last_reservation_overlap.map_or(Json::Null, |(from, to)| {
                        Json::object().set("start_sequence", Json::int(from as i64))
                            .set("end_sequence", Json::int(to as i64))
                    }))
                    .set("last_discard", w.last_discard.map(|(reason, from, to)| {
                        Json::object()
                            .set("reason", Json::str(reason))
                            .set("started_ns", Json::int(from.wall))
                            .set("observed_ns", Json::int(to.wall))
                            .set("start_sequence", Json::int(from.sequence as i64))
                            .set("end_sequence", Json::int(to.sequence as i64))
                            .set("start_registered", Json::int(from.registered as i64))
                            .set("end_registered", Json::int(to.registered as i64))
                    }).unwrap_or(Json::Null))
                    .set("coverage", w.coverage.clone())
                    .set("hints", w.hint.summary())
                    .set(
                        "suspect",
                        w.suspect
                            .as_ref()
                            .map(|suspect| {
                                Json::object()
                                    .set("difference", Json::str(suspect.diff.clone()))
                                    .set("digest", Json::str(suspect.digest.clone()))
                                    .set("confirmations", Json::int(suspect.confirmations as i64))
                                    .set("epoch", Json::int(suspect.epoch as i64))
                                    .set("generation", Json::int(suspect.generation as i64))
                                    .set(
                                        "sequence",
                                        suspect
                                            .sequence
                                            .map(|n| Json::int(n as i64))
                                            .unwrap_or(Json::Null),
                                    )
                                    .set(
                                        "versions",
                                        suspect
                                            .versions
                                            .as_ref()
                                            .map(|rows| {
                                                Json::Object(rows.iter().map(|(asset, version)| {
                                                    (
                                                        asset.as_str().to_owned(),
                                                        Json::int(*version as i64),
                                                    )
                                                }).collect())
                                            })
                                            .unwrap_or(Json::Null),
                                    )
                                    .set(
                                        "first_observed_ns",
                                        Json::int(suspect.first_observed_ns),
                                    )
                                    .set(
                                        "last_observed_ns",
                                        Json::int(suspect.last_observed_ns),
                                    )
                            })
                            .unwrap_or(Json::Null),
                    )
                    .set(
                        "last_match_ns",
                        w.verified.map(|v| Json::int(v.wall)).unwrap_or(Json::Null),
                    )
                    .set(
                        "cut",
                        w.verified
                            .map(|v| Json::int(v.sequence as i64))
                            .unwrap_or(Json::Null),
                    )
                    .set("account", Json::str(&rt.config.account))
                    .set("epoch", Json::int(rt.restore.epoch as i64))
                    .set("trusted", Json::Bool(valid))
                    .set(
                        "remaining_ns",
                        Json::int(
                            self.fence
                                .valid_until
                                .unwrap_or(0)
                                .saturating_sub(now)
                                .max(0),
                        ),
                    )
            })
            .unwrap_or(Json::Null);
        let sync = self.account_sync_reason(rt);
        let (observation, asset_readiness) = observation_readiness(rt, &self.fence);
        let rechecks = self.watch.as_ref().filter(|w| w.managed_personal)
            .map(|w| {
                let (pending, requested, dispatched) = w.recheck.counters();
                Json::object()
                    .set("pending", Json::Bool(pending))
                    .set("requested", Json::int(requested))
                    .set("dispatched", Json::int(dispatched))
            }).unwrap_or(Json::Null);
        let readiness = Json::object()
            .set("resource_rechecks", rechecks)
            .set("sync_ready", Json::Bool(sync.is_none()))
            .set("sync_reason", sync.map(Json::str).unwrap_or(Json::Null))
            .set("assets", Json::array(asset_readiness))
            .set("observation", observation);
        let limits = &rt.config.limits;
        let policy = Json::object()
            .set("source", Json::str("SERVICE_CONFIG"))
            .set("risk_contract_version", Json::str(&rt.config.risk_contract_version))
            .set("approved_configuration", rt.config.live_config_digest
                .map(|d| Json::str(d.hex())).unwrap_or(Json::Null))
            .set("min_order_notional", Json::str(limits.min_order_notional.to_canonical()))
            .set("max_order_notional", Json::str(limits.max_order_notional.to_canonical()))
            .set("max_in_flight_notional", Json::str(limits.max_in_flight_notional.to_canonical()))
            .set("max_open_orders", Json::int(limits.max_open_orders as i64))
            .set("max_position_notional", Json::str(limits.max_position_notional.to_canonical()))
            .set("max_account_position_notional", Json::str(limits.max_account_position_notional.to_canonical()))
            .set("price_band_bps", limits.price_band_bps.map_or(Json::Null, |b| Json::int(b.0)));
        let account = Json::object()
            .set("account", Json::str(&rt.config.account))
            .set("risk_domain", Json::str(&rt.config.risk_domain))
            .set("epoch", Json::int(rt.restore.epoch as i64))
            .set("auth_generation", Json::int(rt.core().auth_generation() as i64))
            .set("personal_order_owner", Json::Bool(rt.config.has_manual_book()))
            .set("sync_ready", Json::Bool(sync.is_none()))
            .set("sync_reason", sync.map(Json::str).unwrap_or(Json::Null))
            .set("policy", policy);
        let inventory = self
            .fence
            .inventory
            .as_ref()
            .map(|guard| {
                Json::object()
                    .set(
                        "gaps",
                        Json::array(guard.open_gaps().map(|gap| {
                            let reason = match &gap.origin {
                                None => "HISTORICAL_EVIDENCE_UNAVAILABLE",
                                Some(o) if o.sells.is_empty() => "NO_ORIGINAL_SELL",
                                Some(_) => "AWAITING_ORIGINAL_FILL_RECEIPTS",
                            };
                            let sequence = rt
                                .core()
                                .risk_record(&inventory_scope(gap))
                                .and_then(|row| row.uint_field::<u64>("sequence").ok());
                            let durable = guard.durable(gap.asset.as_str());
                            let missing = if gap.origin.is_none() {
                                vec!["ORIGINAL_CUT_ORIGIN"]
                            } else if gap.origin.as_ref().is_some_and(|o| o.sells.is_empty()) {
                                vec!["EXTERNAL_ATTRIBUTION_EVIDENCE"]
                            } else {
                                vec![
                                    "ORIGINAL_FILL_RECEIPTS",
                                    "EXTERNAL_ATTRIBUTION_EVIDENCE",
                                ]
                            };
                            inventory_gap_value(gap)
                                .set(
                                    "gap_digest",
                                    Json::str(Digest::of_json(&inventory_gap_identity(gap)).hex()),
                                )
                                .set(
                                    "risk_sequence",
                                    sequence
                                        .map(|value| Json::int(value as i64))
                                        .unwrap_or(Json::Null),
                                )
                                .set("durable", Json::Bool(durable))
                                .set("blocked_by", Json::str(reason))
                                .set("next_step", Json::str("VERIFY_ORIGINAL_FILLS_OR_AUTHORIZED_ATTRIBUTION_REVIEW"))
                                .set(
                                    "missing_evidence",
                                    Json::array(missing.into_iter().map(Json::str).collect()),
                                )
                                .set(
                                    "disposition",
                                    Json::object()
                                        .set("operation", Json::str(RESOLVE_INVENTORY_GAP))
                                        .set("available", Json::Bool(durable && gap.origin.is_some()))
                                        .set(
                                            "required_fields",
                                            Json::array(
                                                [
                                                    "domain",
                                                    "account",
                                                    "asset",
                                                    "gap_digest",
                                                    "expected_risk_sequence",
                                                    "evidence",
                                                    "evidence_digest",
                                                ]
                                                .into_iter()
                                                .map(Json::str)
                                                .collect(),
                                            ),
                                        ),
                                )
                        }).collect()),
                    )
                    .set(
                        "rechecking",
                        Json::array(guard.rechecking().map(Json::str).collect()),
                    )
                    .set("sample", Json::int(guard.next_sample().saturating_sub(1) as i64))
            })
            .unwrap_or(Json::Null);
        let observed_cut = self
            .watch
            .as_ref()
            .and_then(|watch| watch.resource.as_ref())
            .and_then(|resource| resource.snapshot.pm_cut.as_ref())
            .map(|cut| {
                Json::object()
                    .set("wallet", Json::str(&cut.wallet))
                    .set("chain", Json::int(cut.chain_id as i64))
                    .set("block_number", Json::int(cut.block_number as i64))
                    .set("block_hash", Json::str(&cut.block_hash))
            });
        Json::object()
            .set("account_runtime", account)
            .set("account_watch", watch)
            .set(
                "resource",
                self.fence
                    .resources
                    .as_ref()
                    .map(crate::account_watch::ResourceView::summary)
                    .unwrap_or(Json::Null),
            )
            .set("inventory", inventory)
            .set(
                "observed_cut",
                observed_cut.unwrap_or(Json::Null),
            )
            .set("readiness", readiness)
            .set("loss_limits", self.limits.view(rt))
            .set("conflict", Json::Bool(self.fence.conflict))
            .set("risk_event_error", Json::Bool(self.blocked))
            .set(
                "conflict_record",
                rt.core()
                    .risk_record(ACCOUNT)
                    .cloned()
                    .unwrap_or(Json::Null),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observer_reads_are_bound_to_cut_and_time_and_failure_never_extends_expiry() {
        let start = Cut {
            epoch: 3,
            generation: 5,
            sequence: 8,
            registered: 0,
            start: 10,
            wall: 12,
        };
        let end = Cut {
            start: 19,
            wall: 21,
            ..start
        };
        assert!(start.matches(end, 10));
        for stale in [
            Cut { registered: 1, ..end },
            Cut { epoch: 4, ..end },
            Cut {
                generation: 6,
                ..end
            },
            Cut { sequence: 9, ..end },
            Cut { start: 20, ..end },
            Cut { wall: 11, ..end },
        ] {
            assert!(!start.matches(stale, 10));
        }
        let mut w = Watch::spawn(Box::new(|_| Err(unavailable())), 5, 30).unwrap();
        w.verified = Some(start);
        for i in 0..100 {
            w.retry(100 + i, "TIMEOUT");
            assert!(w.next <= 100 + i + 15);
        }
        assert_eq!(w.verified, Some(start));
        w.interval = 5_000_000_000;
        let expanded = Cut { registered: 1, sequence: 9, ..end };
        let mut observer = Watch::spawn(Box::new(|_| Err(unavailable())), 5_000_000_000, 20_000_000_000).unwrap();
        for n in 1..=100 {
            assert!(observer.discard_if_changed(start, expanded, true));
            assert_eq!(observer.discarded, n);
            assert_eq!(observer.last_discard, Some(("MARKETS_CHANGED", start, expanded)));
            assert_eq!(observer.failures, 0);
            assert_eq!(observer.next, expanded.start + 1_250_000_000);
        }
        assert!(!observer.discard_if_changed(expanded, expanded, true));
        for (changed, ok) in [
            (expanded, false),
            (Cut { generation: 6, ..expanded }, true),
            (Cut { epoch: 4, ..expanded }, true),
            (Cut { wall: 11, ..expanded }, true),
            (Cut { start: start.start + observer.ttl, ..expanded }, true),
        ] {
            assert!(observer.discard_if_changed(start, changed, ok));
            assert!(observer.next >= changed.start + observer.interval);
        }
        assert_eq!(observer.failures, 5);
        w.changed_cut(123);
        assert_eq!(w.next, 1_250_000_123);
        assert_eq!(w.verified, Some(start));
    }
    #[test]
    fn suspect_is_bound_to_diff_digest_versions_and_real_scope() {
        let mut w = Watch::spawn(Box::new(|_| Err(unavailable())), 5, 30).unwrap();
        let yes = AssetId::new("YES").unwrap();
        let no = AssetId::new("NO").unwrap();
        let v1 = BTreeMap::from([(yes.clone(), 4u64), (no.clone(), 7u64)]);
        let v2 = BTreeMap::from([(yes.clone(), 4u64), (no.clone(), 8u64)]);
        // Managed-personal scope: the same fact under the same asset versions
        // needs two independent reads, never a max-value sentinel.
        assert!(!w.record_suspect(
            "RESOURCE_BALANCE_SEMANTICS:YES", 1, 1, None, Some(&v1), 10
        ));
        assert_eq!(w.suspect.as_ref().unwrap().confirmations, 1);
        assert!(w.record_suspect(
            "RESOURCE_BALANCE_SEMANTICS:YES", 1, 1, None, Some(&v1), 20
        ));
        assert_eq!(w.suspect.as_ref().unwrap().confirmations, 2);
        assert_eq!(
            w.suspect.as_ref().unwrap().digest,
            Digest::of(b"RESOURCE_BALANCE_SEMANTICS:YES").hex()
        );
        // The same reason text for another asset is a different fact.
        assert!(!w.record_suspect(
            "RESOURCE_BALANCE_SEMANTICS:NO", 1, 1, None, Some(&v1), 30
        ));
        assert_eq!(w.suspect.as_ref().unwrap().confirmations, 1);
        // A newer per-asset evidence version starts again; the previous count
        // is never carried across a changed evidence version.
        assert!(w.record_suspect(
            "RESOURCE_BALANCE_SEMANTICS:NO", 1, 1, None, Some(&v1), 40
        ));
        assert!(!w.record_suspect(
            "RESOURCE_BALANCE_SEMANTICS:NO", 1, 1, None, Some(&v2), 50
        ));
        assert_eq!(w.suspect.as_ref().unwrap().confirmations, 1);
        // Strict lanes bind the whole-account cut sequence instead.
        assert!(!w.record_suspect("BALANCE:pUSD:1:2", 1, 1, Some(8), None, 60));
        assert!(w.record_suspect("BALANCE:pUSD:1:2", 1, 1, Some(8), None, 70));
        assert!(!w.record_suspect("BALANCE:pUSD:1:2", 1, 1, Some(9), None, 80));
        assert_eq!(w.suspect.as_ref().unwrap().confirmations, 1);
        // A changed generation or epoch never reuses an earlier confirmation.
        assert!(w.record_suspect("BALANCE:pUSD:1:2", 1, 1, Some(9), None, 90));
        assert!(!w.record_suspect("BALANCE:pUSD:1:2", 1, 2, Some(9), None, 100));
        assert!(!w.record_suspect("BALANCE:pUSD:1:2", 2, 2, Some(9), None, 110));
    }
    #[test]
    fn r2_watch_crossing_retries_once_without_expanding_authority() {
        let mut w = Watch::spawn(Box::new(|_| Err(unavailable())), 5_000_000_000, 20_000_000_000).unwrap();
        w.managed_personal = true;
        w.outcome = "MATCHED";
        w.last_sent_ns = 1_000_000_000;
        w.next = 6_000_000_000;
        w.recheck.request();
        w.busy = true;
        w.accelerate_resource_recheck(1_001_000_000);
        assert_eq!(w.next, 6_000_000_000);
        w.busy = false;
        w.failures = 1;
        w.accelerate_resource_recheck(1_001_000_000);
        assert_eq!(w.next, 6_000_000_000);
        w.failures = 0;
        w.outcome = "CONFLICT";
        w.accelerate_resource_recheck(1_001_000_000);
        assert_eq!(w.next, 6_000_000_000);
        w.outcome = "MATCHED";
        w.managed_personal = false;
        w.accelerate_resource_recheck(1_001_000_000);
        assert_eq!(w.next, 6_000_000_000);
        w.managed_personal = true;
        w.accelerate_resource_recheck(1_001_000_000);
        assert_eq!(w.next, 2_250_000_000);
        assert!(w.resource.is_none() && w.verified.is_none());
        assert_eq!(w.recheck.counters(), (true, 1, 0));
        assert!(!w.hint.pending());
    }

    #[test]
    fn r2_legacy_identity_missing_origin_cannot_be_auto_resolved() {
        let value = Json::object()
            .set("schema", Json::str("myrmeon-inventory-gap/1"))
            .set("state", Json::str("ACTIVE")).set("domain", Json::str("dom"))
            .set("epoch", Json::int(1)).set("generation", Json::int(1))
            .set("sample", Json::int(3)).set("economic_sequence", Json::int(5))
            .set("asset", Json::str("YES")).set("owned", Json::str("6"))
            .set("venue_total", Json::str("4"));
        let row = Json::object().set("sequence", Json::int(8)).set("value", value.clone());
        let (gap, active) = inventory_record_from_risk(&row, "dom", "acct").unwrap().unwrap();
        assert!(active && gap.origin.is_none());
        assert_eq!(gap.account, "acct");
        let mut guard = InventoryGuard::restore("dom", 2, &[gap.clone()]).unwrap();
        let later = Origin {
            wallet: "wallet".into(), chain: 137, height: 101, hash: format!("0x{:064x}", 101),
            claims: BTreeMap::from([("YES".into(), "123".into())]), sells: BTreeSet::new(),
        };
        assert!(!guard.resolution_replayed(&gap, 9, &later));
        assert_eq!(guard.gap("YES"), Some(&gap));
        let duplicate = value.set("own_fills", Json::array(vec![Json::str("f"), Json::str("f")]));
        assert!(inventory_record_from_risk(&row.set("value", duplicate), "dom", "acct").is_err());
    }

    #[test]
    fn account_hint_coalesces_and_only_brings_a_matched_read_forward() {
        let hint = crate::account_watch::AccountHint::new();
        let mut w = Watch::spawn(Box::new(|_| Err(unavailable())), 5_000_000_000, 20_000_000_000).unwrap();
        w.hint = hint.clone();
        w.outcome = "MATCHED";
        w.last_sent_ns = 1_000_000_000;
        w.next = 6_000_000_000;
        for _ in 0..100 {
            hint.notify();
        }
        w.accelerate_for_hint(1_000_100_000);
        // 100 notifications collapse into one pending bit and one earlier read
        // at last dispatch + interval/4 (never a per-hint read or a hot loop).
        assert_eq!(w.next, 2_250_000_000);
        assert!(!hint.pending());
        let summary = hint.summary();
        assert_eq!(summary.int_field("notifications"), Ok(100));
        assert_eq!(summary.int_field("coalesced"), Ok(99));
        assert_eq!(summary.int_field("consumed"), Ok(1));
        // A hint right after that read cannot run it faster than the hint gap.
        hint.notify();
        w.accelerate_for_hint(1_500_000_000);
        assert_eq!(w.next, 2_250_000_000);
        // A hint is not authority: after an incomplete read it cannot override
        // the backoff or move the next attempt earlier.
        w.outcome = "INCOMPLETE_EVIDENCE";
        w.failures = 1;
        w.next = 9_000_000_000;
        hint.notify();
        w.accelerate_for_hint(2_000_000_000);
        assert_eq!(w.next, 9_000_000_000);
        assert!(hint.pending());
        // A matched read consumes the pending batch and never moves later than
        // the scheduled time it already had.
        w.outcome = "MATCHED";
        w.failures = 0;
        w.accelerate_for_hint(2_000_000_000);
        assert_eq!(w.next, 2_250_000_000);
        w.next = 9_000_000_000;
        w.accelerate_for_hint(2_000_000_000);
        assert_eq!(w.next, 9_000_000_000);
    }
    #[test]
    fn inventory_gap_risk_record_roundtrips_and_rejects_corruption() {
        let mut own_fills = BTreeSet::new();
        own_fills.insert("137:0xabc:0".to_owned());
        let gap = Gap {
            domain: "dom".into(),
            asset: "YES".into(),
            account: "acct".into(),
            epoch: 7,
            generation: 3,
            sample: 11,
            economic_sequence: 9,
            asset_version: 5,
            owned: Cash::parse("6").unwrap().raw(),
            venue_total: Cash::parse("4").unwrap().raw(),
            own_fills: own_fills.clone(),
            origin: Some(Origin {
                wallet: "wallet".into(), chain: 137, height: 100, hash: format!("0x{:064x}", 100),
                claims: BTreeMap::from([("YES".into(), "token".into())]),
                sells: BTreeSet::from([("YES".into(), "original".into())]),
            }),
        };
        let row = Json::object()
            .set("sequence", Json::int(3))
            .set("value", inventory_gap_value(&gap));
        assert_eq!(
            inventory_record_from_risk(&row, "dom", "acct").unwrap(),
            Some((gap.clone(), true))
        );
        assert_eq!(
            inventory_gap_from_risk(&row, "dom").unwrap(),
            Some(gap.clone())
        );
        assert!(inventory_scope(&gap).starts_with(INVENTORY));
        // A RESOLVED record without exact resolution evidence must not unlock.
        let unproven = Json::object()
            .set("sequence", Json::int(4))
            .set(
                "value",
                inventory_gap_value(&gap).set("state", Json::str("RESOLVED")),
            );
        assert!(inventory_record_from_risk(&unproven, "dom", "acct").is_err());
        let mut late = BTreeSet::new();
        late.insert("137:0xdef:1".to_owned());
        let resolved = Json::object()
            .set("sequence", Json::int(4))
            .set(
                "value",
                inventory_resolution_value(
                    &gap,
                    3,
                    &late,
                    Cash::parse("4").unwrap(),
                ),
            );
        assert_eq!(
            inventory_record_from_risk(&resolved, "dom", "acct").unwrap(),
            Some((gap.clone(), false))
        );
        assert_eq!(inventory_gap_from_risk(&resolved, "dom").unwrap(), None);
        let value = resolved.get("value").unwrap();
        let evidence = value.get("resolution").unwrap();
        for (field, replacement) in [
            ("proof_digest", Json::str("bad")),
            ("actor", Json::str("untrusted")),
            ("owned_now", Json::str("1000")),
            ("expected_sequence", Json::int(1)),
            ("fills", Json::array(vec![Json::str("137:0xabc:0")])),
        ] {
            let bad = value.clone().set("resolution", evidence.clone().set(field, replacement));
            let changed = resolved.clone().set("value", bad);
            assert!(inventory_record_from_risk(&changed, "dom", "acct").is_err());
        }
        assert!(resolution_predecessor(&row, &resolved, &gap).unwrap());
        let forged = resolved.clone().set("value",
            inventory_resolution_value(&gap, 1, &late, Cash::parse("4").unwrap()));
        assert!(!resolution_predecessor(&row, &forged, &gap).unwrap());
        let zero = row.clone().set("sequence", Json::int(0));
        assert!(inventory_record_from_risk(&zero, "dom", "acct").is_err());
        // Wrong domain, account, sequence or gap digest never unlocks.
        assert!(inventory_record_from_risk(&resolved, "other", "acct").is_err());
        assert!(inventory_record_from_risk(&resolved, "dom", "other-acct").is_err());
        let bad_sequence = Json::object()
            .set("sequence", Json::int(3))
            .set("value", resolved.get("value").unwrap().clone());
        assert!(inventory_record_from_risk(&bad_sequence, "dom", "acct").is_err());
        let bad_value = resolved
            .get("value")
            .unwrap()
            .clone()
            .set(
                "resolution",
                resolved
                    .get("value")
                    .unwrap()
                    .get("resolution")
                    .unwrap()
                    .clone()
                    .set("gap_digest", Json::str("00".repeat(32))),
            );
        let bad_digest = Json::object()
            .set("sequence", Json::int(4))
            .set("value", bad_value);
        assert!(inventory_record_from_risk(&bad_digest, "dom", "acct").is_err());
        assert!(inventory_record_from_risk(
            &Json::object().set("value", Json::str("bad")),
            "dom",
            "acct"
        )
        .is_err());
        assert!(inventory_record_from_risk(&row, "other-domain", "acct").is_err());
    }

    #[test]
    fn delayed_own_fill_cannot_confirm_a_gap_until_venue_and_oms_agree() {
        // The own order still appears in the wallet list, but the venue has
        // already matched 2 shares while Core has not booked that fill yet.
        // The apparent owned 6 vs venue 4 shortfall is therefore not evidence
        // of an external sale and must not confirm a durable gap.
        let row = Json::object()
            .set("id", Json::str("venue-own-sell"))
            .set("side", Json::str("SELL"))
            .set("order_type", Json::str("GTC"))
            .set("status", Json::str("LIVE"))
            .set("original_size", Json::str("6"))
            .set("size_matched", Json::str("2"))
            .set("price", Json::str("0.5"));
        let mut snapshot = Snapshot::default();
        snapshot.pm_open_order("YES", "venue-own-sell", &row).unwrap();
        assert!(!Watch::own_filled_matches_snapshot(
            &snapshot, "YES", Some("venue-own-sell"), Cash::ZERO));
        let key = ("YES".to_owned(), "venue-own-sell".to_owned());
        snapshot.pm_own_verified.insert(key.clone(), Some(Cash::ZERO));
        assert!(!Watch::own_filled_matches_snapshot(
            &snapshot, "YES", Some("venue-own-sell"), Cash::ZERO));
        snapshot.pm_own_verified.insert(key, Some(Cash::parse("2").unwrap()));
        assert!(Watch::own_filled_matches_snapshot(
            &snapshot,
            "YES",
            Some("venue-own-sell"),
            Cash::parse("2").unwrap(),
        ));
        // A persistently stale wallet cumulative 0 with nothing booked (OMS 0)
        // is NOT clean evidence: the same sell may already have settled and
        // removed the shares from the wallet.  Without independent order/trade
        // verification it cannot confirm a durable gap.
        let stale = Json::object()
            .set("id", Json::str("venue-own-sell"))
            .set("side", Json::str("SELL"))
            .set("order_type", Json::str("GTC"))
            .set("status", Json::str("LIVE"))
            .set("original_size", Json::str("6"))
            .set("size_matched", Json::str("0"))
            .set("price", Json::str("0.5"));
        let mut stale_snapshot = Snapshot::default();
        stale_snapshot.pm_open_order("YES", "venue-own-sell", &stale).unwrap();
        assert!(!Watch::own_filled_matches_snapshot(
            &stale_snapshot, "YES", Some("venue-own-sell"), Cash::ZERO));
        // Independent original-order/trade verification can prove the order
        // really has no fills; then a true external gap is confirmable.
        let mut verified = stale_snapshot.clone();
        verified.pm_own_verified.insert(
            ("YES".to_owned(), "venue-own-sell".to_owned()),
            Some(Cash::ZERO),
        );
        assert!(Watch::own_filled_matches_snapshot(
            &verified, "YES", Some("venue-own-sell"), Cash::ZERO));
        // A checked-but-unverified order or a mismatch never counts as clean.
        let mut partial = stale_snapshot.clone();
        partial.pm_own_verified.insert(
            ("YES".to_owned(), "venue-own-sell".to_owned()),
            None,
        );
        assert!(!Watch::own_filled_matches_snapshot(
            &partial, "YES", Some("venue-own-sell"), Cash::ZERO));
        let mut mismatch = stale_snapshot.clone();
        mismatch.pm_own_verified.insert(
            ("YES".to_owned(), "venue-own-sell".to_owned()),
            Some(Cash::parse("2").unwrap()),
        );
        assert!(!Watch::own_filled_matches_snapshot(
            &mismatch, "YES", Some("venue-own-sell"), Cash::ZERO));
        // A row without a valid cumulative quantity is unknown, never zero.
        let missing = Json::object()
            .set("id", Json::str("venue-own-sell"))
            .set("side", Json::str("SELL"))
            .set("order_type", Json::str("GTC"))
            .set("status", Json::str("LIVE"))
            .set("original_size", Json::str("6"))
            .set("price", Json::str("0.5"));
        let mut missing_snapshot = Snapshot::default();
        missing_snapshot.pm_open_order("YES", "venue-own-sell", &missing).unwrap();
        assert!(!Watch::own_filled_matches_snapshot(
            &missing_snapshot, "YES", Some("venue-own-sell"), Cash::ZERO));
    }

    #[test]
    fn g06_external_attribution_resolution_roundtrips_and_rejects_tampering() {
        let first = Origin {
            wallet: "wallet".into(),
            chain: 137,
            height: 100,
            hash: format!("0x{:064x}", 100),
            claims: BTreeMap::new(),
            sells: BTreeSet::new(),
        };
        let gap = Gap {
            domain: "dom".into(),
            asset: "YES".into(),
            account: "acct".into(),
            epoch: 7,
            generation: 3,
            sample: 11,
            economic_sequence: 9,
            asset_version: 5,
            owned: Cash::parse("6").unwrap().raw(),
            venue_total: Cash::parse("4").unwrap().raw(),
            own_fills: BTreeSet::new(),
            origin: Some(first.clone()),
        };
        let gap_digest = Digest::of_json(&inventory_gap_identity(&gap)).hex();
        let evidence = Json::object()
            .set("schema", Json::str(INVENTORY_ATTRIBUTION_SCHEMA))
            .set("kind", Json::str("EXTERNAL_SALE"))
            .set("reference", Json::str("tx-1"))
            .set("asset", Json::str("YES"))
            .set("quantity", Json::str("2"))
            .set("wallet", Json::str("wallet"))
            .set("chain", Json::int(137))
            .set("block_number", Json::int(101))
            .set("block_hash", Json::str(format!("0x{:064x}", 101)))
            .set("gap_digest", Json::str(&gap_digest));
        let evidence_digest = Digest::of_json(&evidence);
        let value = inventory_attribution_value(
            &gap, 3, &evidence, evidence_digest, "request-1", "private-operator",
        );
        let row = Json::object()
            .set("sequence", Json::int(4))
            .set("value", value.clone());
        assert_eq!(
            inventory_record_from_risk(&row, "dom", "acct").unwrap(),
            Some((gap.clone(), false))
        );
        let active = Json::object()
            .set("sequence", Json::int(3))
            .set("value", inventory_gap_value(&gap));
        assert!(resolution_predecessor(&active, &row, &gap).unwrap());
        // Wrong domain/account, gap quantity, expected sequence, actor or
        // evidence digest cannot decode into a release.
        assert!(inventory_record_from_risk(&row, "other", "acct").is_err());
        assert!(inventory_record_from_risk(&row, "dom", "other-acct").is_err());
        let resolution = value.get("resolution").unwrap().clone();
        for (field, replacement) in [
            ("expected_sequence", Json::int(2)),
            ("owned_now", Json::str("5")),
            ("owned_at_gap", Json::str("5")),
            ("evidence_digest", Json::str("00".repeat(32))),
            ("actor", Json::str("untrusted")),
            ("kind", Json::str("LATE_OWN_FILLS")),
        ] {
            let changed = value
                .clone()
                .set("resolution", resolution.clone().set(field, replacement));
            let changed_row = Json::object()
                .set("sequence", Json::int(4))
                .set("value", changed);
            assert!(
                inventory_record_from_risk(&changed_row, "dom", "acct").is_err(),
                "tampered {field} must not decode"
            );
        }
        let wrong_quantity = evidence
            .clone()
            .set("quantity", Json::str("1"));
        let wrong_quantity_digest = Digest::of_json(&wrong_quantity);
        let wrong_quantity_value = inventory_attribution_value(
            &gap, 3, &wrong_quantity, wrong_quantity_digest,
            "request-1", "private-operator",
        );
        assert!(inventory_record_from_risk(
            &Json::object()
                .set("sequence", Json::int(4))
                .set("value", wrong_quantity_value),
            "dom",
            "acct"
        )
        .is_err());
        let wrong_gap = value.clone().set("sample", Json::int(99));
        assert!(inventory_record_from_risk(
            &Json::object()
                .set("sequence", Json::int(4))
                .set("value", wrong_gap),
            "dom",
            "acct"
        )
        .is_err());
    }
}
