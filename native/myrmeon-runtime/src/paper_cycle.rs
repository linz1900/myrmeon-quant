//! The last completed resume is evidence for the next pause. A launch receipt
//! alone can never become an active owner or a new deployment authorization.
use super::*;

fn changed() -> EconError {
    invalid("PAPER_RESUME_SOURCE_CHANGED")
}

/// A new cycle requires an accepted input in this writer. The authorization
/// generation must be recoverable from the Journal before the next handoff.
pub(super) fn retire(rt: &Runtime, mut row: Json, sid: u64) -> Result<(Json, Option<Json>)> {
    let Some(attempt) = row.get("resume_attempt") else {
        if row.get("worker_resume_epoch").is_some() {
            return Err(changed());
        }
        return Ok((row, None));
    };
    let m = rt.lifecycle.as_ref().ok_or_else(changed)?;
    let request = object(attempt, "request")?;
    let verified = object(&row, "resume_verified")?;
    let pause = object(&row, "pause")?;
    let timeline = object(&row, "order_timeline")?;
    if field(&row, "stage") != Some("ACTIVE")
        || !resume::current_timeline(rt, &row, timeline)
        || m.opening.is_some()
        || verified.uint_field::<u64>("worker_session")? != sid
        || verified.uint_field::<u64>("prefix")? >= rt.core().seq()
        || attempt.uint_field::<u64>("epoch")? != rt.restore.epoch
        || field(attempt, "writer") != rt.restore.current_writer.as_deref()
        || request.get("pause_seal") != pause.get("seal")
        || request.get("target_auth_generation") != row.get("generation")
        || request.get("service_epoch") != timeline.get("resume_epoch")
        || request.get("writer_instance_id") != timeline.get("resume_writer")
        || !pause::pinned(request, &row)
        || attempt.get("approval_digest") != row.get("approval_content_digest")
        || attempt.get("deadline_authorization") != row.get("deadline_authorization")
        || attempt.get("expires_at_ns") != row.get("expires_at_ns")
    {
        return Err(invalid("PAUSE_VERIFIED_RESUME_REQUIRED"));
    }
    // Keep the original deployment and the immediate predecessor. Older
    // commands and one-use references remain in the durable registry.
    let deployment = match pause.get("previous_resume") {
        Some(previous) => previous.str_field("deployment_digest")?,
        None => pause.str_field("original_approval_digest")?,
    };
    let mut previous = Json::object()
        .set("deployment_digest", Json::str(deployment))
        .set("schema", object(pause, "schema")?.clone())
        .set("request", request.clone())
        .set("verified_prefix", object(verified, "prefix")?.clone())
        .set("verified_digest", Json::str(Digest::of_json(verified).hex()));
    if let Some(approval) = attempt.get("gateway_approval_digest") {
        previous = previous.set("gateway_approval_digest", approval.clone());
    }
    if let Json::Object(fields) = &mut row {
        fields.remove("resume_attempt");
        fields.remove("resume_verified");
        fields.remove("pause");
    }
    Ok((row, Some(previous)))
}

/// The paused Worker may itself be a previous candidate. Use only its sealed
/// writer epoch, even after the registry switches to a newer candidate.
pub(super) fn source_root(m: &Manager, row: &Json, pause: &Json) -> Result<PathBuf> {
    let root = m.installation_root(row).ok_or_else(changed)?;
    source_path(root, row, pause)
}

fn source_path(root: PathBuf, row: &Json, pause: &Json) -> Result<PathBuf> {
    let book = object(pause, "book")?;
    match (book.get("resume_epoch"), pause.get("previous_resume")) {
        (None, None) => Ok(root),
        (Some(epoch), Some(previous)) => {
            let request = object(previous, "request")?;
            if request.get("service_epoch") != Some(epoch)
                || pause.get("service_epoch") != Some(epoch)
                || request.get("writer_instance_id") != book.get("resume_writer")
                || request.get("target_auth_generation") != pause.get("expected_auth_generation")
                || !pause::pinned(request, row)
            {
                return Err(changed());
            }
            Ok(root.join(format!("resume-{}", book.uint_field::<u64>("resume_epoch")?)))
        }
        _ => Err(changed()),
    }
}

fn original_deployment<'a>(doc: &'a Json, digest: &str) -> Result<&'a str> {
    let mut rows = object(doc, "approvals")?.as_array().ok_or_else(changed)?.iter()
        .filter(|row| field(row, "scope") == Some("deploy") && Digest::of_json(row).hex() == digest);
    let reference = rows.next().ok_or_else(changed)?.str_field("approval_ref")?;
    if rows.next().is_some() { return Err(changed()); }
    Ok(reference)
}

fn deployment_bound(store: &Json, row: &Json, grant: &Json, reference: &str) -> Result<()> {
    let command = object(store, "used")?
        .get(&hash(reference))
        .and_then(Json::as_str)
        .ok_or_else(changed)?;
    if row.str_field("install_id")? != format!("paper-{}", hash(command))
        || grant.str_field("digest")? != row.str_field("validation_digest")?
        || grant.str_field("lane_scope")? != store.str_field("scope")?
        || grant.str_field("risk_domain")? != store.str_field("domain")?
    {
        return Err(changed());
    }
    Ok(())
}

/// A completed resume cannot replace the original deployment. Recheck both
/// grants and their separate consumption records on each later release.
pub(super) fn authority(m: &Manager, doc: &Json, row: &Json, reference: &str) -> Result<Json> {
    let pause = object(row, "pause")?;
    let Some(previous) = pause.get("previous_resume") else {
        let grant = m.approved_from(doc, reference, "deploy", "submit_strategy_plan")?;
        deployment_bound(&m.store, row, &grant, reference)?;
        return Ok(grant);
    };
    let req = object(previous, "request")?;
    let original = original_deployment(doc, previous.str_field("deployment_digest")?)?;
    let deployment = m.approved_from(doc, original, "deploy", "submit_strategy_plan")?;
    deployment_bound(&m.store, row, &deployment, original)?;
    let prior = m.approved_from(doc, reference, "resume", "resume_paused_strategy")?;
    let mut grant = ExecutionAuthorization::from_json(object(&deployment, "deadline_authorization")?)?;
    grant.auth_generation = row.uint_field("generation")?;
    grant.authorization_ref = reference.to_owned();
    let used = object(&m.store, "used")?;
    let command = object(req, "lifecycle_command_id")?;
    let gateway = shared::gateway_reference(previous, req, reference)?;
    let gateway_digest = gateway.map(|key| shared::gateway_approval(m, doc, key, &prior)).transpose()?;
    if prior.get("lane_scope") != deployment.get("lane_scope")
        || prior.get("risk_domain") != deployment.get("risk_domain")
        || deployment.int_field("expires_at_ns")? < prior.int_field("expires_at_ns")?
        || prior.get("expires_at_ns") != row.get("expires_at_ns")
        || prior.get("deadline_authorization") != Some(&grant.to_json())
        || prior.str_field("digest")? != Digest::of_json(req).hex()
        || req.get("target_auth_generation") != row.get("generation")
        || used.get(&hash(reference)) != Some(command)
        || gateway.is_some_and(|key| used.get(&hash(key)) != Some(command))
        || previous.get("gateway_approval_digest") != gateway_digest.map(|d| Json::str(d.hex())).as_ref()
    {
        return Err(changed());
    }
    Ok(prior)
}

#[test]
fn paper_cycle_pins_the_previous_writer_and_never_selects_the_new_candidate() {
    let root = PathBuf::from("fixture");
    let mut identity = Json::object();
    for key in ["strategy_id", "install_id", "manifest_digest", "program_digest", "validation_digest"] {
        identity = identity.set(key, Json::str(key));
    }
    let row = identity.clone().set("worker_resume_epoch", Json::int(5));
    let first = Json::object().set("book", Json::object().set("epoch", Json::int(1)));
    assert_eq!(source_path(root.clone(), &row, &first).unwrap(), root);
    let book = Json::object().set("epoch", Json::int(1))
        .set("resume_epoch", Json::int(3)).set("resume_writer", Json::str("previous"));
    let paused = Json::object().set("book", book.clone())
        .set("service_epoch", Json::int(3)).set("expected_auth_generation", Json::int(2));
    assert!(source_path(root.clone(), &row, &paused).is_err());
    let request = identity.set("service_epoch", Json::int(3)).set("writer_instance_id", Json::str("previous"))
        .set("target_auth_generation", Json::int(2));
    let sealed = paused.set("previous_resume", Json::object().set("request", request));
    assert_eq!(source_path(root.clone(), &row, &sealed).unwrap(), root.join("resume-3"));
    for stale in [
        sealed.clone().set("service_epoch", Json::int(5)),
        sealed.clone().set("expected_auth_generation", Json::int(1)),
        sealed.set("book", book.set("resume_writer", Json::str("replacement"))),
    ] {
        assert!(source_path(root.clone(), &row, &stale).is_err());
    }
}

#[test]
fn paper_cycle_original_grant_requires_the_same_installation_and_lane() {
    let row = Json::object()
        .set("install_id", Json::str(format!("paper-{}", hash("deploy-command"))))
        .set("validation_digest", Json::str("validated"));
    let grant = Json::object()
        .set("digest", Json::str("validated"))
        .set("lane_scope", Json::str("paper"))
        .set("risk_domain", Json::str("domain"));
    let base = Json::object().set("scope", Json::str("paper")).set("domain", Json::str("domain"));
    let used = |cmd: &str| Json::object().set(&hash("deploy-ref"), Json::str(cmd));
    let valid = base.clone().set("used", used("deploy-command"));
    assert!(deployment_bound(&valid, &row, &grant, "deploy-ref").is_ok());
    for stale in [
        valid.clone().set("used", Json::object()),
        valid.clone().set("used", used("different-command")),
        valid.clone().set("scope", Json::str("elsewhere")),
        valid.set("domain", Json::str("other")),
    ] {
        assert!(deployment_bound(&stale, &row, &grant, "deploy-ref").is_err());
    }
}
