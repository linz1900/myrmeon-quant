//! Native private operator reviews control grants and revocations. The lane's
//! separate Paper approval store pins exact postings and one first-generation
//! execution per allocation, including both strategy artifacts.
use super::*;

pub(in crate::service) fn eligible(c: &ServiceConfig) -> bool {
    let local = |s: &str| {
        s.parse::<std::net::SocketAddr>()
            .is_ok_and(|a| a.ip().is_loopback())
    };
    c.mode == Mode::Paper
        && c.product == Product::Spot
        && c.spot_fees == myrmeon_core::event::SpotFeePolicy::Quote
        && c.binance.is_none()
        && c.polymarket.is_none()
        && c.spot_instruments.is_empty()
        && c.execution_risk.is_none()
        && c.allocations.is_empty()
        && c.inventory.is_empty()
        && !c.logical_run.is_empty()
        && c.logical_run == c.timeline
        && c.balances
            .iter()
            .all(|(asset, amount)| asset == &c.quote || amount.is_zero())
        && c.execution_authorizations.is_empty()
        && c.single_contract.is_none()
        && local(&c.bind)
        && local(&c.journal_addr)
        && local(&c.venue_addr)
        && !c.token.is_empty()
        && !c.control_token.is_empty()
        && c.token != c.control_token
        && c.venue_token == c.token
        && c.journal_token == c.token
        && c.recovery.as_ref().is_some_and(|r| {
            r.bool_field("ordinary_paper_restart") == Ok(true)
                && r.str_field("venue_tape").is_ok_and(|v| !v.is_empty())
                && r.get("account_witness").is_none()
                && r.get("account_witness_sha256").is_none()
                && r.get("account_authority")
                    .is_none_or(|a| a.as_str() == Some("CLOSED_LOCAL_SIMULATOR"))
                && r.get("pg").is_some_and(|pg| {
                    pg.str_field("host").is_ok_and(|host| {
                        host.parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| ip.is_loopback())
                    })
                })
        })
        && c.strategy_management.as_ref().is_some_and(|m| {
            m.str_field("principal")
                .is_ok_and(|p| !p.is_empty() && p.len() <= 128)
                && m.str_field("approvals_file")
                    .is_ok_and(|path| Path::new(path).is_absolute())
                && m.get("managed_strategies")
                    .and_then(Json::as_array)
                    .is_some_and(|a| a.is_empty())
        })
}

#[derive(Clone, Copy)]
pub(super) struct Approval {
    pub(super) digest: Digest,
    pub(super) expires_at_ns: i64,
}

fn matches_request(row: &Json, request: &CapitalCommand, raw: &Json, instrument: &str) -> bool {
    let (scope, action) = match &request.action {
        CapitalAction::Allocate { allocation, .. }
            if allocation.pending_symbol.is_none()
                && !allocation.allow_additional_principal
                && allocation.strategy.as_str() != "desk-tickets" =>
        {
            ("capital_manage", "capital_allocate")
        }
        CapitalAction::ActivateContract { contract, grant } => {
            let action = match contract.kind {
                CapitalContractKind::Continuous => "capital_activate_contract",
                CapitalContractKind::SingleExecution => "submit_single_contract",
            };
            return row.str_field("scope") == Ok("capital_use")
                && row.str_field("action") == Ok(action)
                && contract.generation == 1
                && contract.contract_id == request.command_id
                && contract
                    .execution_id
                    .as_ref()
                    .is_none_or(|id| id == &request.command_id)
                && contract.definition.str_field("instrument") == Ok(instrument)
                && row.str_field("grant_id") == Ok(grant.grant_id.as_str())
                && row.uint_field("grant_generation") == Ok(grant.generation)
                && row.str_field("allocation_id") == Ok(contract.allocation_id.as_str())
                && row.str_field("strategy_id") == Ok(contract.strategy.as_str())
                && row.str_field("manifest_digest") == Ok(contract.manifest_digest.hex().as_str())
                && row.str_field("program_digest") == Ok(contract.program_digest.hex().as_str())
                && row.get("manifest") == contract.definition.get("manifest")
                && row.get("program") == contract.definition.get("program")
                && row
                    .uint_field::<u64>("expires_at_ns")
                    .is_ok_and(|ns| ns / 1_000_000 >= contract.expires_at_ms);
        }
        _ => return false,
    };
    row.str_field("scope") == Ok(scope)
        && row.str_field("action") == Ok(action)
        && row.get("command") == Some(raw)
}

pub(super) fn verify(
    c: &ServiceConfig,
    principal: &str,
    request: &CapitalCommand,
    raw: &Json,
) -> Result<(Digest, Approval)> {
    let denied = || invalid("PAPER_CAPITAL_APPROVAL_REQUIRED");
    let binding = c
        .paper_service_digest
        .filter(|_| eligible(c))
        .ok_or_else(denied)?;
    let policy = c.strategy_management.as_ref().ok_or_else(denied)?;
    if policy.str_field("principal")? != principal || request.to_json() != *raw {
        return Err(denied());
    }
    let store =
        jsonutil::load(Path::new(policy.str_field("approvals_file")?)).map_err(|_| denied())?;
    if store.str_field("schema")? != "myrmeon-mcp-approvals/1" {
        return Err(denied());
    }
    let rows = store
        .get("approvals")
        .and_then(Json::as_array)
        .ok_or_else(denied)?;
    let mut references = BTreeSet::new();
    let mut matched = None;
    let service = binding.hex();
    let now = jsonutil::now_ns();
    for row in rows {
        let reference = row.str_field("approval_ref")?;
        if !references.insert(reference) {
            return Err(denied());
        }
        if row.str_field("mode") != Ok("PAPER")
            || row.str_field("principal") != Ok(principal)
            || row.str_field("service_sha256") != Ok(service.as_str())
            || row.bool_field("used") != Ok(false)
            || !matches_request(row, request, raw, &c.instrument)
        {
            continue;
        }
        let expiry = row.int_field("expires_at_ns")?;
        if expiry <= now {
            continue;
        }
        let reviewer = row.str_field("approved_by")?.trim();
        if matched.is_some()
            || reviewer.is_empty()
            || ["self", "mcp", principal].contains(&reviewer)
            || reference.is_empty()
            || reference.len() > 128
            || !reference.as_bytes()[0].is_ascii_alphanumeric()
            || !reference
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || b"._:-".contains(&v))
        {
            return Err(denied());
        }
        matched = Some(Approval {
            digest: Digest::of_json(row),
            expires_at_ns: expiry,
        });
    }
    Ok((binding, matched.ok_or_else(denied)?))
}
