//! A local simulation has its own request and review formats. It cannot
//! consume a controlled fixture, native trading grant or account credential.
use super::*;

fn select<'a>(doc: &'a Json, scope: &str, request: &str) -> Result<&'a Json> {
    let rows = doc
        .config_array("approvals")?
        .ok_or_else(|| invalid("APPROVAL_STORE_INVALID"))?;
    let mut matches = rows
        .iter()
        .filter(|r| r.str_field("scope") == Ok(scope) && r.str_field("digest") == Ok(request));
    let row = matches.next().ok_or_else(|| invalid("APPROVAL_UNKNOWN"))?;
    let reference = row.str_field("approval_ref")?;
    if matches.next().is_some()
        || !hex(reference, 32)
        || row.get("used") != Some(&Json::Bool(false))
    {
        return Err(invalid("APPROVAL_REJECTED"));
    }
    row.config_fields(
        "covered review",
        &[
            "approval_ref",
            "principal",
            "mode",
            "scope",
            "action",
            "used",
            "approved_by",
            "expires_at_ns",
            "digest",
        ],
    )?;
    Ok(row)
}

#[cfg(any(feature = "local-covered-journal", all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures")))]
pub(super) fn selected<'a>(doc: &'a Json, scope: &str, request: &str) -> Result<&'a Json> {
    let row = select(doc, scope, request)?;
    if row.str_field("approved_by")? != "fixture-reviewer" {
        return Err(invalid("APPROVAL_REJECTED"));
    }
    Ok(row)
}

fn review(profile: Profile, doc: &Json, scope: &str, request: &str) -> Result<Json> {
    let (row, action, principal) = match profile {
        Profile::Local => {
            let row = select(doc, scope, request)?;
            let principal = doc.str_field("principal")?;
            let reviewer = row.str_field("approved_by")?;
            if principal.trim().is_empty() || principal.trim().eq_ignore_ascii_case(reviewer.trim())
                || [principal, reviewer].iter().any(|name| {
                    matches!(name.trim(), "fixture-owner" | "fixture-reviewer")
                })
            {
                return Err(invalid("APPROVAL_REJECTED"));
            }
            (row, format!("local-covered-{scope}"), principal)
        }
        #[cfg(any(feature = "local-covered-journal", all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures")))]
        Profile::Controlled => (selected(doc, scope, request)?, format!("covered-{scope}"), "fixture-owner"),
    };
    approved_row(doc, row.str_field("approval_ref")?, scope, &action, Some(principal))
}

pub(super) fn record(review: &Json) -> Result<Json> {
    Ok(Json::object()
        .set("reference", object(review, "approval_ref")?.clone())
        .set("digest", Json::str(Digest::of_json(review).hex())))
}

fn needs_deployment(head: &Json) -> bool {
    cfg!(feature = "local-covered-journal")
        && head.str_field("schema") == Ok("covered-journal-head/1")
        && head.str_field("stage") == Ok("PAUSED")
        && head.get("replacement").is_some()
        && head.get("deployment") == Some(&Json::Null)
        && head
            .get("reviews")
            .and_then(Json::as_array)
            .is_some_and(Vec::is_empty)
}

impl Lane {
    fn reviews(&self) -> Result<Json> {
        if self.root.join("STOP").try_exists().unwrap_or(true) {
            return Err(invalid("COVERED_STOP"));
        }
        let doc = load(&self.root.join("approvals.json"))?;
        let schema = match self.profile {
            Profile::Local => {
                doc.config_fields("local PAPER reviews", &["schema", "principal", "approvals"])?;
                "local-covered-paper-reviews/1"
            }
            #[cfg(any(feature = "local-covered-journal", all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures")))]
            Profile::Controlled => {
                doc.config_fields("fixture reviews", &["schema", "approvals"])?;
                "covered-fixture-reviews/1"
            }
        };
        if doc.str_field("schema")? != schema {
            return Err(invalid("APPROVAL_STORE_INVALID"));
        }
        Ok(doc)
    }

    fn request(&self, after: &str, generation: i64) -> String {
        #[cfg(feature = "local-covered-journal")]
        let cluster = self.journal.as_ref().map(|conn| conn.cluster_id.as_str());
        #[cfg(not(feature = "local-covered-journal"))]
        let cluster = None;
        digest_for(
            self.profile,
            &self.name,
            &self.pin.hex(),
            &self.worker,
            cluster,
            after,
            generation,
        )
    }

    fn current(&self, head: &Json, after: &str, generation: i64) -> Result<Vec<Json>> {
        let doc = self.reviews()?;
        let deploy = review(self.profile, &doc, "deploy", &self.request("-", 1))?;
        let mut records = vec![record(&deploy)?];
        if generation > 1 {
            if !needs_deployment(head) && head.get("deployment") != records.first() {
                return Err(invalid("COVERED_DEPLOY_CHANGED"));
            }
            let digest = self.request(after, generation);
            let worker = review(self.profile, &doc, "resume", &digest)?;
            let gateway = review(self.profile, &doc, "gateway", &digest)?;
            if worker.get("expires_at_ns") != gateway.get("expires_at_ns")
                || worker.int_field("expires_at_ns")? > deploy.int_field("expires_at_ns")?
            {
                return Err(invalid("RESUME_GATEWAY_APPROVAL_MISMATCH"));
            }
            records.extend([record(&worker)?, record(&gateway)?]);
        }
        Ok(records)
    }

    pub(super) fn authorize(&self, head: Json, deploy: bool) -> Result<Json> {
        let generation = head.int_field("generation")? + 1;
        let after = if deploy {
            "-".to_owned()
        } else {
            Digest::of_json(&head).hex()
        };
        let records = self.current(&head, &after, generation)?;
        with_reviews(head, deploy, &after, records)
    }

    pub(super) fn recheck(&self, head: &Json) -> Result<()> {
        self.pools.check()?;
        let active = self.current(
            head,
            head.str_field("issued_after")?,
            head.int_field("generation")?,
        )?;
        if head.get("reviews") != Some(&Json::array(active)) {
            return Err(invalid("RESUME_SESSION_OR_AUTHORITY_CHANGED"));
        }
        Ok(())
    }
}

#[cfg(feature = "local-covered-journal")]
pub(super) fn request_digest(
    lane: &str,
    header: &str,
    worker: &str,
    cluster: Option<&str>,
    after: &str,
    generation: i64,
) -> String {
    digest_for(Profile::Controlled, lane, header, worker, cluster, after, generation)
}

fn digest_for(
    profile: Profile,
    lane: &str,
    header: &str,
    worker: &str,
    cluster: Option<&str>,
    after: &str,
    generation: i64,
) -> String {
    let request = Json::object()
        .set(
            "schema",
            Json::str(if profile == Profile::Local {
                "local-covered-paper-request/1"
            } else if cluster.is_some() {
                "covered-journal-request/1"
            } else {
                "covered-request/1"
            }),
        )
        .set("lane", Json::str(lane))
        .set("header_sha256", Json::str(header))
        .set("worker_sha256", Json::str(worker))
        .set("after_sha256", Json::str(after))
        .set("generation", Json::int(generation));
    let request = if let Some(id) = cluster {
        request.set("cluster_id", Json::str(id))
    } else {
        request
    };
    Digest::of_json(&request).hex()
}

pub(super) fn with_reviews(
    head: Json,
    deploy: bool,
    after: &str,
    records: Vec<Json>,
) -> Result<Json> {
    if records.is_empty() {
        return Err(invalid("COVERED_REVIEW_REQUIRED"));
    }
    let generation = head.int_field("generation")? + 1;
    let mut used = head
        .config_array("used")?
        .cloned()
        .ok_or_else(|| invalid("COVERED_USED"))?;
    for row in records
        .iter()
        .skip(usize::from(!deploy && !needs_deployment(&head)))
    {
        let reference = object(row, "reference")?;
        if used.contains(reference) {
            return Err(invalid("COVERED_REVIEW_USED"));
        }
        used.push(reference.clone());
    }
    Ok(head
        .set("generation", Json::int(generation))
        .set("issued_after", Json::str(after))
        .set("deployment", records[0].clone())
        .set("reviews", Json::array(records))
        .set("used", Json::array(used))
        .set("stage", Json::str("RUNNING"))
        .set("pause", Json::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_review(scope: &str, digest: &str) -> Json {
        Json::object()
            .set("approval_ref", Json::str("e".repeat(32)))
            .set("principal", Json::str("simulation-plan"))
            .set("approved_by", Json::str("local-review"))
            .set("mode", Json::str("PAPER"))
            .set("scope", Json::str(scope))
            .set("action", Json::str(format!("local-covered-{scope}")))
            .set("expires_at_ns", Json::int(jsonutil::now_ns() + 60_000_000_000))
            .set("digest", Json::str(digest))
            .set("used", Json::Bool(false))
    }

    #[test]
    fn local_stop_after_wallet_reservation_blocks_head_publication() {
        let id = format!("{:032x}", jsonutil::now_ns());
        let worker = "c".repeat(64);
        let group = std::env::temp_dir().join(format!("local-paper-{id}")).join("covered-pools");
        let workspace = group.join("owner");
        let root = workspace.join("lanes").join(&id);
        fs::create_dir_all(&root).unwrap();
        let actual = workspace.canonicalize().unwrap();
        let dir = actual.to_str().unwrap();
        #[cfg(windows)]
        let dir = dir.strip_prefix(r"\\?\").unwrap_or(dir);
        let route = Json::object().set("venue", Json::str("local")).set("wallet", Json::str(&id));
        let account = route.clone().set("mode", Json::str("PAPER"));
        let original = Json::object()
            .set("schema", Json::str("local-covered-stream/1"))
            .set("template", Json::object().set("account", account))
            .set("count", Json::int(1));
        let pool = route.clone()
            .set("aliases", Json::array(vec![]))
            .set("lane", Json::str(&id))
            .set("installation", Json::str(dir))
            .set("worker_sha256", Json::str(&worker))
            .set("stream_sha256", Json::str(Digest::of_json(&original).hex()));
        let registry = Json::object()
            .set("schema", Json::str("covered-paper-pools/1"))
            .set("pools", Json::array(vec![pool]));
        let pin = Digest::of_json(&registry).hex();
        let key = Digest::of_json(&Json::array(vec![Json::str("local"), Json::str(&id)])).hex();
        let seed = Digest::of_json(&Json::array(vec![
            Json::str("covered-pool-heads/1"), Json::str(&pin), Json::str(&key),
        ])).hex();
        fs::write(group.join("registry.json"), registry.canonical_bytes()).unwrap();
        fs::write(group.join(format!("pool-{key}.heads")), format!("{seed}\n")).unwrap();
        let header = original
            .set("schema", Json::str("local-covered-stream/2"))
            .set("custody", route.set("registry_sha256", Json::str(pin)));
        let digest = Digest::of_json(&header).hex();
        fs::write(root.join("header.json"), header.canonical_bytes()).unwrap();
        let lane = Lane::open_in(Profile::Local, &workspace, &id, &worker, &digest).unwrap();
        let doc = Json::object()
            .set("schema", Json::str("local-covered-paper-reviews/1"))
            .set("principal", Json::str("simulation-plan"))
            .set("approvals", Json::array(vec![local_review("deploy", &lane.request("-", 1))]));
        fs::write(root.join("approvals.json"), doc.canonical_bytes()).unwrap();
        let head = lane.authorize(opening(lane.schema(), &id, &worker, &digest), true)
            .unwrap().set("version", Json::int(1));
        lane.recheck(&head).unwrap();
        let marker = Lane::boundary("DEPLOY", "-".into(), &head);
        lane.pools.advance(1, &marker).unwrap();
        lane.write_boundary(1, &marker).unwrap();

        // An operator stops the owner during the two durable writes.
        fs::write(root.join("STOP"), b"STOP").unwrap();
        let error = lane.publish_reserved(head.clone(), true).unwrap_err();
        assert!(error.to_string().contains("COVERED_STOP"));
        assert!(!root.join("head.json").exists());
        assert_eq!(load(&lane.marker(1)).unwrap(), marker);
        lane.pools.verify(Some(&head)).unwrap();
        assert!(lane.pools.verify(None).is_err());
    }

    #[test]
    fn local_resume_review_cannot_outlive_or_change_its_paused_request() {
        let request = |after: &str| {
            digest_for(Profile::Local, &"a".repeat(32), &"b".repeat(64), &"c".repeat(64), None, after, 2)
        };
        let digest = request(&"d".repeat(64));
        let row = local_review("resume", &digest);
        let verify = |approval: Json, target: &str| {
            let doc = Json::object()
                .set("schema", Json::str("local-covered-paper-reviews/1"))
                .set("principal", Json::str("simulation-plan"))
                .set("approvals", Json::array(vec![approval]));
            review(Profile::Local, &doc, "resume", target)
        };
        assert_eq!(verify(row.clone(), &digest).unwrap(), row);
        assert!(verify(row.clone(), &request(&"f".repeat(64))).is_err());
        for changed in [
            row.clone().set("expires_at_ns", Json::int(jsonutil::now_ns())),
            row.clone().set("approved_by", Json::str("fixture-reviewer")),
            row.clone().set("approved_by", Json::str("simulation-plan")),
            row.set("mode", Json::str("LIVE")),
        ] {
            assert!(verify(changed, &digest).is_err());
        }
    }
}
