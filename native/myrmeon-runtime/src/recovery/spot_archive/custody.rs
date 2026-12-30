//! A trusted local test parent, outside the lost writer, retains the origins
//! before terminating it. The later synthetic schedule has its own commitment.
//! Neither the writer directory nor the observer's configuration is a witness.
use super::*;

const SCHEMA: &str = "myrmeon-controlled-spot-custody/1";
const LAUNCH: &str = "MYRMEON_RV1_CUSTODY";

pub(super) fn require(funding: &Json, claims: &[Json], archive: Digest) -> Result<()> {
    verify(
        funding,
        claims,
        archive,
        std::env::var(LAUNCH).ok().as_deref(),
    )
    .map_err(|_| EconError::Conflict {
        what: "controlled Spot custody evidence missing or inconsistent",
    })
}

fn origin(funding: &Json, claims: &[Json], predecessor: &Json) -> Result<Digest> {
    // The Gateway fixture predates the Service's PostgreSQL capital prefix.
    // Do not upgrade its timestamp to a durable Journal witness.
    match funding.str_field("schema")? {
        "myrmeon-spot-funding/1" => {
            predecessor.config_fields("Gateway predecessor", &["kind", "at"])?;
            if predecessor.str_field("kind")? != "GATEWAY" || predecessor.int_field("at")? <= 0 {
                return Err(reject());
            }
        }
        "myrmeon-spot-funding/2" => {
            predecessor.config_fields(
                "Service predecessor",
                &["kind", "stream", "epoch", "sequence", "event", "journal"],
            )?;
            let opening = field(field(funding, "opening")?, "body")?;
            let scope = field(opening, "scope")?;
            let stream = RecoveryConfig::stream_id_for_risk_domain(scope.str_field("risk_domain")?);
            let last = array(funding, "links")?.last().ok_or_else(reject)?;
            let event = field(field(last, "body")?, "event")?;
            if predecessor.str_field("kind")? != "JOURNAL"
                || predecessor.str_field("stream")? != stream
                || predecessor.int_field("epoch")? != scope.int_field("writer_epoch")?
                || predecessor.int_field("sequence")? < event.int_field("sequence")?
                || digest(predecessor, "event")? == Digest::ZERO
                || digest(predecessor, "journal")? == Digest::ZERO
            {
                return Err(reject());
            }
        }
        _ => return Err(reject()),
    }
    // Publication order can differ from receipt order. Bind every original
    // once, across the entire final claim set, even on the first boot.
    let mut receipts = BTreeSet::new();
    for row in claims {
        let pin = digest(row, "pin")?;
        if pin != Digest::of_json(field(row, "body")?) || !receipts.insert(pin.hex()) {
            return Err(reject());
        }
    }
    if receipts.is_empty() {
        return Err(reject());
    }
    let original = Json::object()
        .set("schema", Json::str(SCHEMA))
        .set("predecessor", predecessor.clone())
        .set("funding", Json::str(Digest::of_json(funding).hex()))
        .set(
            "receipts",
            Json::array(receipts.into_iter().map(Json::str).collect()),
        );
    Ok(Digest::of_json(&original))
}

fn verify(funding: &Json, claims: &[Json], archive: Digest, raw: Option<&str>) -> Result<()> {
    let proof = Json::parse(raw.filter(|s| s.len() <= 4096).ok_or_else(reject)?)?;
    proof.config_fields(
        "Spot custody",
        &["schema", "predecessor", "origin", "archive"],
    )?;
    if proof.str_field("schema")? != SCHEMA
        || digest(&proof, "origin")? != origin(funding, claims, field(&proof, "predecessor")?)?
        || digest(&proof, "archive")? != archive
    {
        return Err(reject());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(order: i64) -> Json {
        let body = Json::object().set("native", Json::int(order));
        Json::object()
            .set("pin", Json::str(Digest::of_json(&body).hex()))
            .set("body", body)
    }

    fn proof(funding: &Json, claims: &[Json], predecessor: &Json, archive: Digest) -> Json {
        Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("predecessor", predecessor.clone())
            .set(
                "origin",
                Json::str(origin(funding, claims, predecessor).unwrap().hex()),
            )
            .set("archive", Json::str(archive.hex()))
    }

    #[test]
    fn custody_binds_the_entire_original_set_even_after_local_repins() {
        let gateway = Json::parse(r#"{"kind":"GATEWAY","at":99}"#).unwrap();
        let funding = Json::parse(r#"{"schema":"myrmeon-spot-funding/1","total":"200"}"#).unwrap();
        let original = [claim(702), claim(701)];
        let archive = Digest::of_json(&Json::str("schedule"));
        let valid = proof(&funding, &original, &gateway, archive).canonical_string();
        let check = |rows: &[Json]| verify(&funding, rows, archive, Some(&valid));
        assert!(check(&[claim(701), claim(702)]).is_ok());
        assert!(check(&[claim(701)]).is_err());
        assert!(check(&[claim(701), claim(701)]).is_err());
        assert!(check(&[claim(701), claim(704)]).is_err());
        assert!(check(&[claim(701), claim(702).set("body", Json::Null)]).is_err());
        assert!(verify(&funding, &original, archive, None).is_err());
        assert!(verify(&funding, &original, archive, Some("{}")).is_err());
        assert!(verify(&funding, &original, Digest::ZERO, Some(&valid)).is_err());
        let replacement = funding.set("total", Json::str("201"));
        assert!(verify(&replacement, &original, archive, Some(&valid)).is_err());
    }

    #[test]
    fn service_witness_requires_the_original_journal_and_retained_prefix() {
        let funding = Json::parse(
            r#"{"schema":"myrmeon-spot-funding/2",
            "opening":{"body":{"scope":{"risk_domain":"desk","writer_epoch":1}}},
            "links":[{"body":{"event":{"sequence":7}}}]}"#,
        )
        .unwrap();
        let prefix =
            Json::parse(r#"{"kind":"JOURNAL","stream":"domain:desk","epoch":1,"sequence":9}"#)
                .unwrap()
                .set("event", Json::str("1".repeat(64)))
                .set("journal", Json::str("2".repeat(64)));
        let claims = [claim(701)];
        let archive = Digest::of_json(&funding);
        let witness = proof(&funding, &claims, &prefix, archive);
        let check =
            |proof: Json| verify(&funding, &claims, archive, Some(&proof.canonical_string()));
        assert!(check(witness.clone()).is_ok());
        assert!(
            check(witness.set("predecessor", prefix.clone().set("sequence", Json::int(8))))
                .is_err()
        );
        for invalid in [
            prefix.clone().set("sequence", Json::int(6)),
            prefix.clone().set("epoch", Json::int(2)),
            prefix.clone().set("stream", Json::str("domain:other")),
            prefix.clone().set("event", Json::str(Digest::ZERO.hex())),
            prefix.set("journal", Json::str(Digest::ZERO.hex())),
            Json::parse(r#"{"kind":"GATEWAY","at":99}"#).unwrap(),
        ] {
            assert!(origin(&funding, &claims, &invalid).is_err());
        }
    }
}
