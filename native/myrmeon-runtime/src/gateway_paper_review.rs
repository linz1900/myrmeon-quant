//! Recheck the original approvals and sealed files at the first shared PAPER placement.
//! Reading the local snapshot must not block emergency STOP on the writer lock.
use super::*;

/// The original paused installation and every stopped sibling are immutable.
/// The resumed Worker publishes to a different directory and can advance.
pub(crate) struct PaperStopAnchor {
    proof_path: PathBuf,
    checkpoint_path: PathBuf,
    proof_digest: Digest,
    checkpoint: Json,
}

impl PaperStopAnchor {
    /// The Service verifies the seal against its original registry before
    /// passing this document. The Worker never chooses either path.
    pub(crate) fn new(
        proof_path: PathBuf,
        checkpoint_path: PathBuf,
        proof: &Json,
    ) -> myrmeon_core::error::Result<Self> {
        let size = proof.int_field("checkpoint_file_size")?;
        let digest = Digest::parse_hex(proof.str_field("checkpoint_file_digest")?)?;
        Ok(Self {
            proof_path,
            checkpoint_path,
            proof_digest: Digest::of_json(proof),
            checkpoint: Json::object()
                .set("file_size", Json::int(size))
                .set("file_digest", Json::str(digest.hex())),
        })
    }

    fn current(&self) -> bool {
        use myrmeon_core::json::MAX_DOCUMENT_BYTES;
        use std::io::Read;
        let Ok(file) = std::fs::File::open(&self.proof_path) else {
            return false;
        };
        let mut data = String::new();
        if file
            .take(MAX_DOCUMENT_BYTES as u64 + 1)
            .read_to_string(&mut data)
            .is_err()
            || data.len() > MAX_DOCUMENT_BYTES
            || !Json::parse(&data).is_ok_and(|proof| Digest::of_json(&proof) == self.proof_digest)
        {
            return false;
        }
        crate::worker_checkpoint::matches_verified_file(&self.checkpoint_path, &self.checkpoint)
            .is_ok()
    }
}

pub(crate) enum PaperReview {
    Files {
        approvals: PathBuf,
        stop: PathBuf,
        deployment: Digest,
        predecessor: Option<[Digest; 2]>,
        anchors: BTreeMap<String, PaperStopAnchor>,
    },
    #[cfg(test)]
    MemoryOnly,
}

impl PaperReview {
    // Only compare the owner set under the writer gate. All disk checks run
    // outside that lock immediately before a first-write attempt.
    pub(super) fn covers(&self, target: &str, siblings: &BTreeMap<String, String>) -> bool {
        match self {
            Self::Files { anchors, .. } => {
                anchors.len() == siblings.len() + 1
                    && anchors.contains_key(target)
                    && siblings.keys().all(|tag| anchors.contains_key(tag))
            }
            #[cfg(test)]
            Self::MemoryOnly => true,
        }
    }

    pub(super) fn current(&self, worker: Digest, gateway: Digest) -> bool {
        match self {
            Self::Files {
                approvals,
                stop,
                deployment,
                predecessor,
                anchors,
            } => {
                if !anchors.values().all(PaperStopAnchor::current) {
                    return false;
                }
                let Ok(doc) = crate::jsonutil::load(approvals) else {
                    return false;
                };
                matches_approvals(&doc, *deployment, *predecessor, worker, gateway)
                    && !stop.try_exists().unwrap_or(true)
            }
            #[cfg(test)]
            Self::MemoryOnly => true,
        }
    }
}

// The owner already checked scope, deadline, principal and one-time use. Every
// field of each original record must still match. Adding an unrelated approval
// is harmless. Reusing a reference with different content makes it ambiguous.
fn matches_approvals(
    doc: &Json,
    deployment: Digest,
    predecessor: Option<[Digest; 2]>,
    worker: Digest,
    gateway: Digest,
) -> bool {
    let expected = [
        Some(deployment), Some(worker), Some(gateway),
        predecessor.map(|pair| pair[0]), predecessor.map(|pair| pair[1]),
    ];
    if doc.str_field("schema") != Ok("myrmeon-mcp-approvals/1") {
        return false;
    }
    let Some(rows) = doc.get("approvals").and_then(Json::as_array) else {
        return false;
    };
    let mut matched = BTreeSet::new();
    let now = crate::jsonutil::now_ns();
    for row in rows {
        let digest = Digest::of_json(row);
        if !expected.contains(&Some(digest)) {
            continue;
        }
        let Ok(reference) = row.str_field("approval_ref") else {
            return false;
        };
        if reference.is_empty()
            || !matched.insert(digest)
            || !row
                .int_field("expires_at_ns")
                .is_ok_and(|expiry| expiry > now)
            || rows
                .iter()
                .filter(|r| r.str_field("approval_ref") == Ok(reference))
                .count()
                != 1
        {
            return false;
        }
    }
    matched.len() == expected.iter().flatten().count()
}

#[test]
fn paper_pending_cycle_gateway_rechecks_the_deployment_and_both_pairs() {
    let expiry = crate::jsonutil::now_ns() + 60_000_000_000;
    let rows = ["deploy", "first-worker", "first-gateway", "worker", "gateway"]
        .map(|name| Json::object()
            .set("approval_ref", Json::str(name))
            .set("expires_at_ns", Json::int(expiry)));
    let doc = |records| Json::object()
        .set("schema", Json::str("myrmeon-mcp-approvals/1"))
        .set("approvals", Json::array(records));
    let [deploy, first_worker, first_gateway, worker, gateway] = rows.each_ref().map(Digest::of_json);
    assert!(matches_approvals(
        &doc(rows[..3].to_vec()), deploy, None, first_worker, first_gateway,
    ));
    let later = |records| matches_approvals(
        &doc(records), deploy, Some([first_worker, first_gateway]), worker, gateway,
    );
    assert!(later(rows.to_vec()));
    for index in 0..rows.len() {
        let mut missing = rows.to_vec();
        missing.remove(index);
        assert!(!later(missing), "missing approval {index}");
        let mut changed = rows.to_vec();
        changed[index] = changed[index].clone().set("used", Json::Bool(true));
        assert!(!later(changed), "changed approval {index}");
        let mut duplicate = rows.to_vec();
        duplicate.push(rows[index].clone().set("different", Json::Bool(true)));
        assert!(!later(duplicate), "ambiguous approval {index}");
    }
}
