//! Preserve the current generation and all individual contract deadlines.
//! A private operator approval is distinct from a scoped capital command.
use super::*;
use myrmeon_core::capital::GrantExtension;

pub(in crate::service) struct Verified {
    session: u64,
    command: GrantExtension,
    binding: Result<Digest>,
}

pub(super) fn bound(rt: &Runtime) -> bool {
    let Some(grant) = rt.core().capital().grant() else {
        return false;
    };
    grant.expires_at_ms.is_some()
        && rt.config.accepts_principal_grant(grant)
        && rt.capital_owner.as_ref().and_then(|o| o.credential_binding)
            == Some(grant.credential_binding)
        && (rt.config.mode != Mode::Live || live_desk_binding(rt) == Some(grant.credential_binding))
}

pub(super) fn ready(rt: &Runtime) -> bool {
    bound(rt)
        && !journal_admission_blocked(rt)
        && rt.send_control == "AUTHORIZED"
        && rt.capital_owner.as_ref().is_some_and(|o| {
            !o.risk_blocked
                && o.pending_session.is_none()
                && o.pending_activation.is_none()
                && o.deferred_revoke.is_none()
        })
        && rt
            .core()
            .capital()
            .confirmed_grant()
            .is_some_and(|grant| desk_posting_ready(rt, &CapitalAction::Authorize(grant.clone())))
}

pub(super) fn dispatch(rt: &mut Runtime, session: u64, raw: &Json) -> Result<()> {
    let command = GrantExtension::from_json(raw)?;
    if !bound(rt) {
        return Err(invalid("DESK_CAPITAL_NOT_ENABLED"));
    }
    let owner = rt.capital_owner.as_mut().expect("bound owner");
    if owner.verification_busy() {
        return Err(invalid("CAPITAL_VERIFICATION_BUSY"));
    }
    owner.verifying = true;
    let tx = owner.tx.clone();
    let config = rt.config.clone();
    thread::spawn(move || {
        let binding = crate::credentials::verify_capital_operator(
            &config,
            "EXTEND_GRANT",
            &command.command_id,
            &command.to_json(),
        );
        let _ = tx.send(Event::CapitalExtensionVerified(Verified {
            session,
            command,
            binding,
        }));
    });
    Ok(())
}

pub(in crate::service) fn verified(rt: &mut Runtime, v: Verified) {
    let Some(owner) = rt.capital_owner.as_mut() else {
        return;
    };
    owner.verifying = false;
    let sid = v.session;
    match v
        .binding
        .and_then(|binding| apply(rt, sid, &v.command, binding))
    {
        Ok(Some(reply)) => {
            send_to_id(&rt.sessions, sid, &reply);
        }
        Ok(None) => {}
        Err(error) => send_error(rt, sid, error),
    }
}

fn apply(
    rt: &mut Runtime,
    session: u64,
    command: &GrantExtension,
    binding: Digest,
) -> Result<Option<Json>> {
    if !bound(rt) || rt.capital_owner.as_ref().and_then(|o| o.credential_binding) != Some(binding) {
        return Err(invalid("CAPITAL_CREDENTIAL_OR_PRINCIPAL_MISMATCH"));
    }
    // Do not steal the original caller's pending reply or re-open a stopped desk.
    if let Some(receipt) = rt.core().grant_extension_receipt(command)? {
        return Ok(Some(submission_json(&receipt)));
    }
    let now = observe_extension_deadline(rt)?;
    if !ready(rt) {
        return Err(invalid("CAPITAL_OWNER_NOT_READY"));
    }
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let submission = rt.core_mut().propose_grant_extension(
        command,
        "private-operator",
        binding,
        now,
        &logical,
        &mono,
    )?;
    if matches!(submission, CapitalSubmission::Pending(_)) {
        rt.capital_owner
            .as_mut()
            .expect("bound owner")
            .pending_session = Some(session);
        flush_core_events(rt);
        return Ok(None);
    }
    Ok(Some(submission_json(&submission)))
}

#[cfg(test)]
pub(in crate::service) fn simulate(
    rt: &mut Runtime,
    row: &Json,
    binding: Digest,
) -> Result<Option<Json>> {
    apply(rt, 23, &GrantExtension::from_json(row)?, binding)
}
