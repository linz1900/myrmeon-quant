//! Match private input before removing either record. Advancing strategy
//! state for an acceptance belongs to the caller.
use super::{BTreeMap, DecisionReceipt, Digest, Disposition, EconError, Json, Result};

pub(crate) const UNSENT_COMMIT_PENDING: &str = "RESUME_UNSENT_COMMIT_PENDING";

pub(super) const UNNUMBERED_RELEASE: &str = "pending release refusal needs numbered PAPER input";

pub(super) fn pending_release(receipt: &DecisionReceipt) -> bool {
    matches!(&receipt.disposition, Disposition::Rejected { code } if code == UNSENT_COMMIT_PENDING)
}

pub(crate) fn scope(
    domain: &str,
    run: &str,
    strategy: &str,
    manifest: Digest,
    program: Option<Digest>,
) -> String {
    Digest::of_json(&Json::array(vec![
        Json::str(domain),
        Json::str(run),
        Json::str(strategy),
        Json::str(manifest.hex()),
        program.map(|d| Json::str(d.hex())).unwrap_or(Json::Null),
    ]))
    .hex()
}

pub(crate) fn pending_digest(pending: &BTreeMap<String, Digest>) -> Digest {
    let entries = pending
        .iter()
        .map(|(key, digest)| (key.clone(), Json::str(digest.hex())))
        .collect();
    Digest::of_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-worker-pending-identity/1"))
            .set("pending_decisions", Json::Object(entries)),
    )
}

// A checkpoint can already hold a proposal for this key. Never let a
// recomputed input conceal a disagreement with the recovered payload.
pub(super) fn replay_proposal(
    pending: &mut BTreeMap<String, Digest>,
    originals: &BTreeMap<String, (Digest, DecisionReceipt)>,
    key: String,
    digest: Digest,
) -> Result<()> {
    if let Some((original, receipt)) = originals.get(&key) {
        if *original != digest || pending.get(&key).is_some_and(|saved| {
            *saved != digest || pending_release(receipt)
        }) {
            return Err(EconError::Conflict { what: "recomputed proposal differs from original" });
        }
        pending.insert(key, digest);
    }
    Ok(())
}

pub(super) fn resolve(
    pending: &mut BTreeMap<String, Digest>,
    originals: &mut BTreeMap<String, (Digest, DecisionReceipt)>,
    replaying: bool,
    accepted_cursor: u64,
    receipt: &DecisionReceipt,
) -> Result<()> {
    let key = &receipt.decision_key;
    // A local pending-release refusal has no Core decision row. It must
    // consume exactly one proposal. A replay also needs the Service's
    // original payload and receipt, even when the accepted head is unchanged.
    if pending_release(receipt) && (!pending.contains_key(key)
        || replaying && !originals.contains_key(key)
        || receipt.accepted_cursor < accepted_cursor || !receipt.order_refs.is_empty())
    {
        return Err(EconError::Conflict { what: "unproven pending release refusal" });
    }
    if replaying {
        if let Some((digest, original)) = originals.get(key) {
            if pending.get(key) != Some(digest) || original != receipt {
                return Err(EconError::Conflict {
                    what: "original receipt lacks matching private input",
                });
            }
            originals.remove(key);
        } else if receipt.disposition == Disposition::Accepted
            && receipt.accepted_cursor > accepted_cursor
        {
            return Err(EconError::Conflict {
                what: "accepted receipt missing from scoped registry",
            });
        }
    }
    pending.remove(key);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_release_cannot_replace_private_proposal_at_replay() {
        let key = "pending".to_string();
        let payload = Digest::of(b"recorded");
        let stale = Digest::of(b"other");
        let receipt = DecisionReceipt {
            decision_key: key.clone(),
            disposition: Disposition::Rejected { code: UNSENT_COMMIT_PENDING.into() },
            accepted_cursor: 30, economic_revision: 25, order_refs: Vec::new(),
        };
        let originals = BTreeMap::from([(key.clone(), (payload, receipt))]);
        let mut pending = BTreeMap::from([(key.clone(), stale)]);
        assert!(replay_proposal(&mut pending, &originals, key.clone(), payload).is_err());
        assert_eq!(pending[&key], stale);
        pending.clear();
        replay_proposal(&mut pending, &originals, key.clone(), payload).unwrap();
        assert!(replay_proposal(&mut pending, &originals, key.clone(), payload).is_err());
        assert_eq!(pending[&key], payload);
    }

    #[test]
    fn shared_paper_receipt_replay_conflict_keeps_both_maps_for_inspection() {
        let key = "proposal".to_string();
        let digest = Digest::of(b"expected");
        let receipt = DecisionReceipt {
            decision_key: key.clone(),
            disposition: Disposition::Rejected {
                code: "TARGET_POSITION_CHANGED".into(),
            },
            accepted_cursor: 57,
            economic_revision: 2,
            order_refs: vec![],
        };
        let mut originals = BTreeMap::from([(key.clone(), (digest, receipt.clone()))]);
        for (payload, prior) in [(Digest::ZERO, 57), (digest, 56)] {
            let mut pending = BTreeMap::from([(key.clone(), payload)]);
            let mut conflict = receipt.clone();
            conflict.accepted_cursor = prior;
            assert!(resolve(&mut pending, &mut originals, true, 52, &conflict).is_err());
            assert_eq!(pending.get(&key), Some(&payload));
            assert_eq!(originals[&key], (digest, receipt.clone()));
        }
        let mut pending = BTreeMap::from([(key, digest)]);
        resolve(&mut pending, &mut originals, true, 52, &receipt).unwrap();
        assert!(pending.is_empty() && originals.is_empty());
    }

    #[test]
    fn shared_paper_receipt_acceptance_needs_original_beyond_cursor() {
        let key = "candidate".to_string();
        let mut pending = BTreeMap::from([(key.clone(), Digest::ZERO)]);
        let mut originals = BTreeMap::new();
        let receipt = DecisionReceipt {
            decision_key: key.clone(),
            disposition: Disposition::Accepted,
            accepted_cursor: 5,
            economic_revision: 0,
            order_refs: vec![],
        };
        assert!(resolve(&mut pending, &mut originals, true, 4, &receipt).is_err());
        assert!(pending.contains_key(&key));
        resolve(&mut pending, &mut originals, true, 5, &receipt).unwrap();
        assert!(pending.is_empty());
    }
}
