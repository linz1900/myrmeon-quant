//! Evaluate one operator-approved schedule. The caller authenticates the saved
//! rule, confirmed receipt chain, owner clock and fresh owner review (including STOP).
use super::*;
use myrmeon_core::error::EconError;

fn invalid() -> EconError {
    error("INVALID_GRANT_RENEWAL_RULE")
}

fn stale() -> EconError {
    error("GRANT_RENEWAL_AUTHORITY_CHANGED_OR_INACTIVE")
}

fn lower_hex(value: &str, width: usize) -> bool {
    value.len() == width
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn review_digest(row: &Json) -> Result<Digest> {
    let value = row.str_field("reviewed_grant_digest")?;
    if !lower_hex(value, 64) {
        return Err(invalid());
    }
    let digest = Digest::parse_hex(value)?;
    if digest == Digest::ZERO {
        return Err(invalid());
    }
    Ok(digest)
}

struct Schedule {
    initial: u64,
    lead: u64,
    duration: u64,
    end: Option<u64>,
    auth_generation: u64,
    initial_review: Digest,
}

impl Schedule {
    fn read(rule: &Json, original: &CapitalGrant) -> Result<Self> {
        fields(
            rule,
            &[
                "rule_id",
                "grant_id",
                "grant_generation",
                "auth_generation",
                "grant_sha256",
                "previous_expires_at_ms",
                "lead_ms",
                "duration_ms",
                "end_ms",
                "reviewed_grant_digest",
            ],
        )?;
        let schedule = Self {
            initial: rule.uint_field("previous_expires_at_ms")?,
            lead: rule.uint_field("lead_ms")?,
            duration: rule.uint_field("duration_ms")?,
            end: match rule.get("end_ms") {
                Some(Json::Null) => None,
                _ => Some(rule.uint_field("end_ms")?),
            },
            auth_generation: rule.uint_field("auth_generation")?,
            initial_review: review_digest(rule)?,
        };
        if !lower_hex(rule.str_field("rule_id")?, 32)
            || schedule.lead == 0
            || schedule.lead >= schedule.duration
            || schedule.auth_generation == 0
            || schedule.end.is_some_and(|end| end <= schedule.initial)
        {
            return Err(invalid());
        }
        schedule.next_deadline(schedule.initial)?;
        let terms = original.to_json();
        if original.revoked
            || original.expires_at_ms != Some(schedule.initial)
            || original.grant_id != rule.str_field("grant_id")?
            || original.generation != rule.uint_field::<u64>("grant_generation")?
            || Digest::of_json(&terms).hex() != rule.str_field("grant_sha256")?
            || CapitalGrant::read(&terms)? != *original
        {
            return Err(stale());
        }
        Ok(schedule)
    }

    fn next_deadline(&self, prior: u64) -> Result<u64> {
        prior
            .checked_add(self.duration)
            .filter(|next| *next <= i64::MAX as u64)
            .ok_or_else(invalid)
    }
}

/// Structural check for a stored rule. Its initial deadline may have passed.
/// The initial review digest is opaque and must have been checked at opt-in.
pub(super) fn verify_initial(rule: &Json, original: &CapitalGrant) -> Result<()> {
    Schedule::read(rule, original).map(|_| ())
}

pub(super) fn validate(rule: &Json, grant: &CapitalGrant, proof: &Json, now_ms: u64) -> Result<()> {
    let initial = grant.expires_at_ms.ok_or_else(stale)?;
    due(rule, grant, grant, proof, initial, now_ms).map(|_| ())
}

pub(super) fn occurrence_id(rule: &Json, prior_expiry: u64) -> Result<String> {
    let prior = i64::try_from(prior_expiry).map_err(|_| invalid())?;
    let key = Json::object()
        .set("rule", rule.clone())
        .set("prior_expiry", Json::int(prior));
    Ok(format!("ar-{}", Digest::of_json(&key).hex()))
}

pub(super) fn due(
    rule: &Json,
    original: &CapitalGrant,
    current: &CapitalGrant,
    proof: &Json,
    prior_expiry: u64,
    now_ms: u64,
) -> Result<Option<GrantExtension>> {
    let schedule = Schedule::read(rule, original)?;
    let elapsed = prior_expiry
        .checked_sub(schedule.initial)
        .ok_or_else(stale)?;
    let mut expected = original.clone();
    expected.expires_at_ms = Some(prior_expiry);
    if !elapsed.is_multiple_of(schedule.duration)
        || prior_expiry > i64::MAX as u64
        || schedule.end.is_some_and(|end| prior_expiry > end)
        || expected != *current
        || !current.contains_time(now_ms)
    {
        return Err(stale());
    }

    // The owner digest includes the prior deadline. Later occurrences must use
    // the new digest, while every other authority term stays exactly pinned.
    let reviewed = review_digest(proof)?;
    let expected_proof = Json::object()
        .set("grant_id", Json::str(&current.grant_id))
        .set("grant_generation", Json::int(current.generation as i64))
        .set(
            "auth_generation",
            Json::int(schedule.auth_generation as i64),
        )
        .set(
            "grant_sha256",
            Json::str(Digest::of_json(&current.to_json()).hex()),
        )
        .set("previous_expires_at_ms", Json::int(prior_expiry as i64))
        .set("reviewed_grant_digest", Json::str(reviewed.hex()));
    if expected_proof != *proof || (elapsed == 0) != (reviewed == schedule.initial_review) {
        return Err(stale());
    }
    if prior_expiry - now_ms > schedule.lead
        || schedule
            .end
            .is_some_and(|end| end - prior_expiry < schedule.duration)
    {
        return Ok(None);
    }
    Ok(Some(GrantExtension {
        command_id: occurrence_id(rule, prior_expiry)?,
        grant: current.grant.clone(),
        auth_generation: schedule.auth_generation,
        reviewed_grant_digest: reviewed,
        previous_expires_at_ms: prior_expiry,
        expires_at_ms: schedule.next_deadline(prior_expiry)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proof(grant: &CapitalGrant) -> Json {
        let hash = Digest::of_json(&grant.to_json());
        Json::object()
            .set("grant_id", Json::str(&grant.grant_id))
            .set("grant_generation", Json::int(grant.generation as i64))
            .set("auth_generation", Json::int(7))
            .set(
                "previous_expires_at_ms",
                Json::int(grant.expires_at_ms.unwrap() as i64),
            )
            .set("grant_sha256", Json::str(hash.hex()))
            .set(
                "reviewed_grant_digest",
                Json::str(Digest::of(hash.as_bytes()).hex()),
            )
    }

    fn rule_for(grant: &CapitalGrant) -> Json {
        proof(grant)
            .set("rule_id", Json::str("0123456789abcdef0123456789abcdef"))
            .set("lead_ms", Json::int(20))
            .set("duration_ms", Json::int(100))
            .set("end_ms", Json::Null)
    }

    fn fixture() -> (Json, CapitalGrant) {
        let row = Json::parse(
            r#"{
            "grant_id":"owner", "grant_generation":3, "principal":"private-operator",
            "principal_limit":"50", "expires_at_ms":1000, "instruments":["BTCUSDT"],
            "task_limits":{"desktop":{"max_principal":"50","allow_additional_principal":false}}
        }"#,
        )
        .unwrap()
        .set("credential_binding", Json::str(Digest::of(b"desk").hex()));
        let grant = CapitalGrant::read(&row).unwrap();
        (rule_for(&grant), grant)
    }

    #[test]
    fn exact_lead_window_uses_the_prior_deadline_and_a_stable_command() {
        let (rule, grant) = fixture();
        let review = proof(&grant);
        validate(&rule, &grant, &review, 800).unwrap();
        let evaluate = |rule: &Json, now| due(rule, &grant, &grant, &review, 1000, now);
        assert_eq!(evaluate(&rule, 979).unwrap(), None);
        let first = evaluate(&rule, 980).unwrap().unwrap();
        assert_eq!(evaluate(&rule, 999).unwrap().unwrap(), first);
        assert_eq!(first.grant, grant.grant);
        assert_eq!(first.previous_expires_at_ms, 1000);
        assert_eq!(first.expires_at_ms, 1100);
        assert!(first.command_id.starts_with("ar-"));
        assert_eq!(GrantExtension::from_json(&first.to_json()).unwrap(), first);
        assert!(evaluate(&rule, 1000).is_err());
        assert!(evaluate(&rule, 1090).is_err());
        assert!(validate(&rule, &grant, &review, 1000).is_err());
        for duration in [86_400_000, 172_800_000, 123_456] {
            let other = rule.clone().set("duration_ms", Json::int(duration));
            let cmd = evaluate(&other, 990).unwrap().unwrap();
            assert_eq!(cmd.expires_at_ms, 1000 + duration as u64);
            assert_ne!(cmd.command_id, first.command_id);
        }
    }

    #[test]
    fn later_window_requires_new_owner_review_and_a_whole_term_before_end() {
        let (rule, original) = fixture();
        let mut current = original.clone();
        current.expires_at_ms = Some(1100);
        let fresh = proof(&current);
        let evaluate = |end, review: &Json| {
            let bounded = rule.clone().set("end_ms", Json::int(end));
            due(&bounded, &original, &current, review, 1100, 1080)
        };
        verify_initial(&rule, &original).unwrap();
        let next = evaluate(1200, &fresh).unwrap().unwrap();
        assert_eq!(next.expires_at_ms, 1200);
        let bounded = rule.clone().set("end_ms", Json::int(1200));
        assert_eq!(next.command_id, occurrence_id(&bounded, 1100).unwrap());
        assert_ne!(next.command_id, occurrence_id(&bounded, 1000).unwrap());
        assert_eq!(next.reviewed_grant_digest, review_digest(&fresh).unwrap());
        assert_eq!(evaluate(1199, &fresh).unwrap(), None);
        assert_eq!(evaluate(1100, &fresh).unwrap(), None);
        assert!(evaluate(1099, &fresh).is_err());
        assert!(evaluate(1200, &proof(&original)).is_err());
        let reused = fresh.clone().set(
            "reviewed_grant_digest",
            rule.get("reviewed_grant_digest").unwrap().clone(),
        );
        assert!(evaluate(1200, &reused).is_err());
        assert!(evaluate(1200, &fresh.clone().set("auth_generation", Json::int(8))).is_err());
        assert!(evaluate(1200, &fresh.clone().set("extra", Json::Null)).is_err());
        assert!(due(&rule, &original, &current, &fresh, 1000, 990).is_err());
        for prior in [900, 1099, 1101] {
            current.expires_at_ms = Some(prior);
            assert!(due(
                &rule,
                &original,
                &current,
                &proof(&current),
                prior,
                prior - 1
            )
            .is_err());
        }
    }

    #[test]
    fn no_change_to_approved_terms_even_with_a_refreshed_proof() {
        let (rule, original) = fixture();
        let mut current = original.clone();
        current.expires_at_ms = Some(1100);
        let rejected = |grant: &CapitalGrant| {
            assert!(due(&rule, &original, grant, &proof(grant), 1100, 1090).is_err());
        };
        let mut changed = current.clone();
        changed.credential_binding = Digest::of(b"rotated");
        rejected(&changed);
        changed = current.clone();
        changed.grant.generation += 1;
        rejected(&changed);
        changed = current.clone();
        changed.revoked = true;
        rejected(&changed);
        changed = current.clone();
        changed.principal_limit = Some(Cash::parse("51").unwrap());
        rejected(&changed);
        changed = current.clone();
        changed
            .task_limits
            .get_mut("desktop")
            .unwrap()
            .allow_additional_principal = true;
        rejected(&changed);
        current.expires_at_ms = None;
        assert!(validate(&rule, &current, &proof(&original), 900).is_err());
    }

    #[test]
    fn rejects_unbound_or_noncanonical_input_and_unrepresentable_deadlines() {
        let (rule, mut grant) = fixture();
        let review = proof(&grant);
        for (key, value) in [
            ("extra", Json::Null),
            ("rule_id", Json::str("AB".repeat(16))),
            ("rule_id", Json::str("0123456789abcdef")),
            ("lead_ms", Json::int(0)),
            ("lead_ms", Json::int(100)),
            ("duration_ms", Json::int(-1)),
            ("duration_ms", Json::int(i64::MAX)),
            ("end_ms", Json::int(1000)),
            ("end_ms", Json::str("1200")),
            ("grant_sha256", Json::str(Digest::of(b"unbound").hex())),
            (
                "reviewed_grant_digest",
                Json::str(Digest::of(b"unbound").hex()),
            ),
            (
                "reviewed_grant_digest",
                Json::str(format!("0{}0", "x".repeat(62))),
            ),
            ("auth_generation", Json::int(0)),
            ("grant_id", Json::str("other")),
            ("grant_generation", Json::int(4)),
            ("previous_expires_at_ms", Json::int(1001)),
        ] {
            assert!(
                validate(&rule.clone().set(key, value), &grant, &review, 990).is_err(),
                "{key}"
            );
        }
        assert!(occurrence_id(&rule, u64::MAX).is_err());
        let max = i64::MAX as u64;
        grant.expires_at_ms = Some(max - 200);
        let rule = rule_for(&grant);
        let mut current = grant.clone();
        current.expires_at_ms = Some(max - 100);
        let next = due(
            &rule,
            &grant,
            &current,
            &proof(&current),
            max - 100,
            max - 101,
        )
        .unwrap()
        .unwrap();
        assert_eq!(next.expires_at_ms, max);
        current.expires_at_ms = Some(max);
        assert!(due(&rule, &grant, &current, &proof(&current), max, max - 1).is_err());
    }
}
