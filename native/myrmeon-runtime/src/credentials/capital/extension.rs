//! A deadline-only command is reviewed outside the general grant parser.
use super::*;
use myrmeon_core::capital::GrantExtension;

pub(super) fn validate_command(lane: &ServiceConfig, request: &Json) -> Result<()> {
    if !(lane.live_desk_owner() || lane.mode == Mode::LiveControlled)
        || !lane.has_manual_book()
        || lane.manual_operator() != Some("private-operator")
        || lane.live_credential_ref().is_none()
        || GrantExtension::from_json(request)?.to_json() != *request
    {
        return Err(error("DESK_CAPITAL_EXTENSION_REVIEW_REQUIRED"));
    }
    Ok(())
}

// Never hold the catalogue lock over IPC. The locked pass reopens both lane
// files and requires the same credential-bound command or an exact old review.
pub(super) fn inspect(store: &Store, document: &Json) -> Result<Vec<Json>> {
    let (entry, lane) = member_and_lane(store, document, "EXTEND_GRANT")?;
    let request = &entry.request;
    let id = request.str_field("command_id")?;
    if exact_review(&reviews(store)?, &entry.identity, id, request) {
        // Only the owner may return a receipt or admit a still-unposted command.
        return Ok(Vec::new());
    }
    let status = owner_status(&entry, request.int_field("grant_generation")?)?;
    Ok(vec![validate_status(&entry, &lane, &status)?])
}

fn validate_status(entry: &Member, lane: &ServiceConfig, status: &Json) -> Result<Json> {
    let stale = || error("CAPITAL_EXTENSION_REVIEW_STALE");
    let command = GrantExtension::from_json(&entry.request)?;
    let capital = status.get("capital").ok_or_else(stale)?;
    let current = capital.get("grant").ok_or_else(stale)?;
    let prior = CapitalGrant::read(current)?;
    check_switched_projection(capital, &prior)?;
    // The owner supplies this evidence only while the grant is eligible at
    // owner time. Neither a client clock nor a financial revision proves it.
    let expected = Json::object()
        .set("grant_id", Json::str(&command.grant.grant_id))
        .set("grant_generation", Json::int(command.grant.generation as i64))
        .set(
            "previous_expires_at_ms",
            Json::int(command.previous_expires_at_ms as i64),
        )
        .set("auth_generation", Json::int(command.auth_generation as i64))
        .set(
            "reviewed_grant_digest",
            Json::str(command.reviewed_grant_digest.hex()),
        )
        .set("grant_sha256", Json::str(Digest::of_json(current).hex()));
    if status.str_field("status")? != "OK"
        || capital.str_field("projection")? != "DURABLE"
        || capital.get("pending") != Some(&Json::Null)
        || capital.bool_field("grant_expired")?
        || current.bool_field("revoked")?
        || prior.to_json() != *current
        || !lane.accepts_principal_grant(&prior)
        || prior.principal != entry.principal
        || prior.credential_binding != entry.identity.binding
        || (lane.mode == Mode::Live || status.get("desk_binding").is_some())
            && status.str_field("desk_binding")? != entry.identity.binding.hex()
        || prior.grant != command.grant
        || prior.expires_at_ms != Some(command.previous_expires_at_ms)
        || status.get("grant_extension_review") != Some(&expected)
    {
        return Err(stale());
    }
    Ok(proof(entry.identity.binding, &entry.request))
}

#[cfg(all(test, feature = "capital-controlled-fixtures"))]
mod controlled_reviews {
    use super::super::controlled_reviews::fixture;
    use super::*;

    fn extension_fixture(label: &str) -> (Store, Json, Json) {
        let (store, _, entry) = fixture(label);
        let first = entry
            .get("request")
            .unwrap()
            .clone()
            .set("expires_at_ms", Json::int(i64::MAX - 2));
        let opening = member(&store, &entry.clone().set("request", first), "AUTHORIZE").unwrap();
        let CapitalAction::Authorize(grant) = CapitalCommand::from_json(&opening.request).unwrap().action
        else {
            panic!("expected desk grant")
        };
        let prior = grant.to_json();
        let review = Json::object()
            .set("grant_id", Json::str("owner"))
            .set("grant_generation", Json::int(1))
            .set("previous_expires_at_ms", Json::int(i64::MAX - 2))
            .set("auth_generation", Json::int(7))
            .set(
                "reviewed_grant_digest",
                Json::str(Digest::of(b"reviewed desk authority").hex()),
            );
        let command = review
            .clone()
            .set("action", Json::str("EXTEND_GRANT"))
            .set("command_id", Json::str("extend-1"))
            .set("expires_at_ms", Json::int(i64::MAX - 1));
        let review = review.set("grant_sha256", Json::str(Digest::of_json(&prior).hex()));
        let capital = Json::object()
            .set("projection", Json::str("DURABLE"))
            .set("pending", Json::Null)
            .set("grant_expired", Json::Bool(false))
            .set("grant", prior);
        let status = Json::object()
            .set("status", Json::str("OK"))
            .set("capital", capital)
            .set("grant_extension_review", review);
        (store, entry.set("request", command), status)
    }

    #[test]
    fn extension_requires_exact_single_private_command() {
        let (store, document, _) = extension_fixture("extend-wire");
        let request = document.get("request").unwrap().clone();
        let parse = |row: &Json| member(&store, row, "EXTEND_GRANT");
        let item = parse(&document).unwrap();
        assert_eq!(item.request, request);
        assert!(CapitalCommand::from_json(&request).is_err());
        assert!(member(&store, &document, "AUTHORIZE").is_err());
        for row in [
            document.clone().set("principal", Json::str("delegate")),
            document.clone().set("credential_revision", Json::int(1)),
            document
                .clone()
                .set("paper_service_sha256", Json::str(item.identity.binding.hex())),
            document.clone().set("lanes", Json::array(vec![])),
            document.clone().set("batch_id", Json::str("owner")),
            document.clone().set("capability", Json::object()),
        ] {
            assert!(parse(&row).is_err());
        }
        for bad in [
            request.clone().set("expires_at_ms", Json::int(i64::MAX - 2)),
            request.clone().set("expires_at_ms", Json::int(i64::MAX - 3)),
            request.clone().set("reviewed_grant_digest", Json::str("bad")),
            request.clone().set("grant_generation", Json::int(0)),
            request.clone().set("action", Json::str("AUTHORIZE")),
            request.clone().set("task_limits", Json::object()),
            request.clone().set("principal_limit", Json::str("99")),
            request
                .clone()
                .set("instruments", Json::array(vec![Json::str("ETHUSDT")])),
            request
                .clone()
                .set("credential_binding", Json::str(item.identity.binding.hex())),
            request.clone().set("principal", Json::str("private-operator")),
        ] {
            assert!(parse(&document.clone().set("request", bad)).is_err());
        }
        let path = store.path.join("control.json");
        let control = jsonutil::load(&path)
            .unwrap()
            .set("principal", Json::str("delegate"));
        jsonutil::save(&path, &control).unwrap();
        assert!(parse(&document).is_err());
        assert!(!store.path.join("capital-reviews.sec").exists());
    }

    #[test]
    fn extension_requires_current_durable_desk_and_exact_authority() {
        let (store, document, status) = extension_fixture("extend-stale");
        let (item, lane) = member_and_lane(&store, &document, "EXTEND_GRANT").unwrap();
        let check = |row: &Json| validate_status(&item, &lane, row);
        let capital = status.get("capital").unwrap().clone();
        let grant = capital.get("grant").unwrap().clone();
        let review = status.get("grant_extension_review").unwrap().clone();
        let other = Json::str(Digest::of(b"other").hex());
        check(&status).unwrap();
        check(&status.clone().set(
            "capital",
            capital.clone().set("financial_revision", Json::int(88)),
        ))
        .unwrap();
        let mut missing = status.clone();
        object(&mut missing).unwrap().remove("grant_extension_review");
        assert!(check(&missing).is_err());
        assert!(check(&status.clone().set("desk_binding", other.clone())).is_err());
        assert!(check(&status.clone().set("status", Json::str("BLOCKED"))).is_err());
        for bad in [
            capital.clone().set("grant_expired", Json::Bool(true)),
            capital.clone().set("pending", Json::object()),
            capital.clone().set("projection", Json::str("AWAITING_JOURNAL")),
            capital
                .clone()
                .set("grant", grant.clone().set("principal_limit", Json::str("49"))),
        ] {
            assert!(check(&status.clone().set("capital", bad)).is_err());
        }
        for bad in [
            review.clone().set("auth_generation", Json::int(8)),
            review.clone().set("reviewed_grant_digest", other.clone()),
            review.clone().set("grant_sha256", other.clone()),
            review.clone().set("grant_generation", Json::int(2)),
            review.clone().set("grant_id", Json::str("other")),
            review.clone().set("previous_expires_at_ms", Json::int(10)),
            review.clone().set("extra", Json::Null),
        ] {
            assert!(check(&status.clone().set("grant_extension_review", bad)).is_err());
        }
        let source = grant.get("principal_source").unwrap().clone();
        for bad in [
            grant.clone().set("revoked", Json::Bool(true)),
            grant.clone().set("principal", Json::str("delegate")),
            grant.clone().set("credential_binding", other),
            grant
                .clone()
                .set("principal_source", source.set("account", Json::str("other"))),
            grant.clone().set("grant_generation", Json::int(2)),
            grant.clone().set("grant_id", Json::str("other")),
            grant.clone().set("expires_at_ms", Json::int(i64::MAX - 3)),
            grant.clone().set("expires_at_ms", Json::object().set("mode", Json::str("OFF"))),
            grant.clone().set("unknown_term", Json::Bool(true)),
        ] {
            // Matching the hash alone cannot authorize a mismatched grant.
            let refreshed = review
                .clone()
                .set("grant_sha256", Json::str(Digest::of_json(&bad).hex()));
            let changed = status
                .clone()
                .set("capital", capital.clone().set("grant", bad))
                .set("grant_extension_review", refreshed);
            assert!(check(&changed).is_err());
        }
        assert!(!store.path.join("capital-reviews.sec").exists());
    }

    #[test]
    fn extension_persists_only_the_bound_command_and_allows_exact_retry() {
        let (store, document, status) = extension_fixture("extend-store");
        let (item, lane) = member_and_lane(&store, &document, "EXTEND_GRANT").unwrap();
        let checked = [validate_status(&item, &lane, &status).unwrap()];
        let entries = [item];
        let before = reviews(&store).unwrap();
        assert!(record_reviews(&store, &entries, None, &[], None).is_err());
        assert!(
            record_reviews(
                &store,
                &entries,
                Some(("owner", 1, Digest::default())),
                &checked,
                None
            )
            .is_err()
        );
        let changed = entries[0]
            .request
            .clone()
            .set("expires_at_ms", Json::int(i64::MAX));
        let altered = [member(&store, &document.clone().set("request", changed), "EXTEND_GRANT").unwrap()];
        assert!(record_reviews(&store, &altered, None, &checked, None).is_err());
        assert_eq!(reviews(&store).unwrap(), before);
        record_reviews(&store, &entries, None, &checked, None).unwrap();
        let key = review_key(entries[0].identity.owner, "extend-1");
        let expected = before.set("commands", Json::object().set(key, checked[0].clone()));
        assert_eq!(reviews(&store).unwrap(), expected);
        // No boot file or running owner. A fresh STATUS query would fail.
        assert!(inspect(&store, &document).unwrap().is_empty());
        record_reviews(&store, &entries, None, &[], None).unwrap();
        let conflict = [validate_status(&altered[0], &lane, &status).unwrap()];
        let err = record_reviews(&store, &altered, None, &conflict, None).unwrap_err();
        assert!(err.to_string().contains("CAPITAL_OPERATOR_REVIEW_ID_CONFLICT"));
        assert_eq!(reviews(&store).unwrap(), expected);
    }
}
