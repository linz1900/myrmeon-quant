//! The Journal owner only admits a new step after both the child proposal
//! and the state acknowledgement match. All historical checks run locally.
use super::{packet, Case, Digest, DomainEvent, Json, Witness};
use crate::worker::covered::LocalWorker;
use myrmeon_core::{
    delivery::{journal::simulate_next_with_worker, ProgramPeer},
    EconError, Result,
};

#[derive(Clone, Copy)]
enum Cut {
    Amend,
    Lost,
    Stale,
    None,
}

struct Probe {
    child: Option<LocalWorker>,
    cut: Cut,
    proposal: Option<Digest>,
    ack: Option<Digest>,
}

impl ProgramPeer for Probe {
    fn exchange(&mut self, message: &Json) -> Result<Json> {
        let child = self
            .child
            .as_mut()
            .ok_or(EconError::Unsupported("missing receipt peer"))?;
        let reply = child.exchange(message)?;
        if self.proposal.is_none() {
            assert_eq!(reply.str_field("schema")?, "covered-proposal/1");
            self.proposal = Some(Digest::of_json(&reply));
            match self.cut {
                Cut::Amend => return Ok(reply.set("offers", Json::array(vec![]))),
                Cut::Lost => drop(self.child.take()),
                _ => {}
            }
        } else {
            assert_eq!(reply.str_field("schema")?, "covered-ack/1");
            assert!(self.ack.replace(Digest::of_json(&reply)).is_none());
            if matches!(self.cut, Cut::Stale) {
                return Ok(reply.set("receipt_sha256", Json::str(Digest::ZERO.hex())));
            }
        }
        Ok(reply)
    }
}

impl Case {
    pub(super) fn worker_step(&self, rows: &Json, witness: Witness, input: &Json) -> DomainEvent {
        let pin = std::env::var("MYRMEON_DATED_WORKER_SHA256").unwrap();
        let n = witness.through + 1;
        let simulate = |cut| {
            simulate_next_with_worker(
                &self.request,
                rows,
                witness,
                input,
                |install| {
                    assert_eq!(install.uint_field::<usize>("through")?, n - 1);
                    assert_eq!(install.uint_field::<usize>("count")?, n);
                    assert!(install.get("account").is_none() && install.get("events").is_none());
                    Ok(Probe {
                        child: Some(LocalWorker::start(&pin, install)?),
                        cut,
                        proposal: None,
                        ack: None,
                    })
                },
                |peer| {
                    assert!(matches!(cut, Cut::None));
                    let child = peer.child.unwrap();
                    let pid = child.pid();
                    child.finish()?;
                    eprintln!(
                        "DATED_PEER through={n} pid={pid} proposal={} ack={}",
                        peer.proposal.unwrap().hex(),
                        peer.ack.unwrap().hex()
                    );
                    Ok(())
                },
            )
        };
        // Probe both sides of the round trip at a real trading decision.
        if matches!(n, 4 | 10) {
            for (cut, reason) in [
                (Cut::Amend, "covered worker proposal mismatch"),
                (Cut::Lost, "missing receipt peer"),
                (Cut::Stale, "covered worker receipt mismatch"),
            ] {
                let err = simulate(cut).unwrap_err();
                assert!(
                    matches!(err,EconError::InvalidInput(ref s) if s==reason)
                        || matches!(err,EconError::Unsupported(s) if s==reason),
                    "{err:?}"
                );
                assert_eq!(&packet(&self.load()), rows);
            }
            eprintln!("PEER_BLOCKED through={n} amended=1 dropped=1 wrong_ack=1 unchanged=true");
        }
        simulate(Cut::None).unwrap()
    }
}
