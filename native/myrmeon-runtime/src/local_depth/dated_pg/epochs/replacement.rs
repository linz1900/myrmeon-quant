//! Only the external custodian survives complete cluster loss. Preserve the
//! original stream generations while importing a bounded, verified batch.
use super::*;
use myrmeon_core::delivery::journal::custody::restore_batch;

pub(super) fn range() -> (usize, usize) {
    let start = std::env::var_os("MYRMEON_EPOCH_START");
    let end = std::env::var_os("MYRMEON_EPOCH_END");
    if start.is_none() && end.is_none() {
        return (0, 21);
    }
    let pair = (number("MYRMEON_EPOCH_START"), number("MYRMEON_EPOCH_END"));
    assert!(matches!(pair, (0, 13) | (13, 18) | (18, 21)));
    pair
}

impl Case {
    pub(super) fn import_client(&self, before: usize, end: usize) {
        let (through, _) = range();
        assert!(before < end && end <= through);
        let prior = self.read_epochs(before);
        assert_eq!(self.witness(&prior).archive, pin("MYRMEON_DATED_PRIOR"));
        let body = jsonutil::load(&self.path(through)).unwrap();
        let rows = restore_batch(
            &self.request,
            &prior,
            Some(&body),
            self.receipt(through),
            end - before,
        )
        .unwrap();
        assert_eq!(rows.len(), end - before);
        jsonutil::save_durable(&self.lane.join(format!("restore-{end}")), &packet(&rows)).unwrap();
        wait_until(&self.lane.join(format!("import-release-{end}")));
        let ready = jsonutil::load(&self.lane.join("journal-ready.json")).unwrap();
        let address = ready.str_field("bind").unwrap().parse().unwrap();
        let mut socket = open_session(&self.lane, address, "covered-archive-importer");
        if before == 0 {
            let opening = head(&mut socket, STREAM);
            assert_eq!(opening.int_field("last_epoch"), Ok(0));
            assert_eq!(opening.int_field("durable_prefix"), Ok(0));
        } else {
            checked_head(&mut socket, &prior);
        }
        let original = jsonutil::load(&self.path(through)).unwrap();
        assert_eq!(prior, self.read_epochs(before));
        assert_eq!(
            restore_batch(
                &self.request,
                &prior,
                Some(&original),
                self.receipt(through),
                end - before
            )
            .unwrap(),
            rows
        );
        write_frame(
            &mut socket,
            &protocol::journal_append(STREAM, rows[0].stream_epoch, &rows),
        )
        .unwrap();
        let _ = read_frame(&mut socket);
        panic!("archive importer was not interrupted before acknowledgement")
    }

    pub(super) fn import_prefix(
        &self,
        server: &mut Journal,
        socket: &mut TcpStream,
        through: usize,
    ) -> Vec<DomainEvent> {
        assert!(self.read_epochs(0).is_empty());
        let (missing, disputes) = self.disputes(through, true);
        assert_eq!((missing, disputes), (1, 6));
        let original = jsonutil::load(&self.path(through)).unwrap();
        let receipt = self.receipt(through);
        let mut prior = vec![];
        let mut interruptions = 0;
        let mut journal_kills = 0;
        while prior.len() < through {
            // Force one cut inside the final epoch and another after its last row.
            let limit = (through - prior.len()).saturating_sub(1).max(1);
            let next =
                restore_batch(&self.request, &prior, Some(&original), receipt, limit).unwrap();
            assert!(!next.is_empty());
            let end = prior.len() + next.len();
            let (client, raw) = self.start("restore", &prior, end);
            assert_eq!(raw, packet(&next));
            let epoch = next[0].stream_epoch;
            let gate = self
                .lane
                .join("journal-state")
                .join(format!("test-epoch-{epoch}-{end}"));
            let committed = gate.with_extension("committed");
            assert!(!committed.exists());
            std::fs::File::create_new(&gate).unwrap();
            if !prior.is_empty() {
                checked_head(socket, &prior);
            } else {
                let opening = head(socket, STREAM);
                assert_eq!(opening.int_field("last_epoch"), Ok(0));
                assert_eq!(opening.int_field("durable_prefix"), Ok(0));
            }
            assert_eq!(prior, self.read_epochs(prior.len()));
            std::fs::File::create_new(self.lane.join(format!("import-release-{end}"))).unwrap();
            wait_until(&committed);
            assert_eq!(
                std::fs::read_to_string(&committed).unwrap(),
                next.last().unwrap().event_id.hex()
            );
            interrupt(client, "restore", end);
            std::fs::remove_file(gate).unwrap();
            interruptions += 1;
            prior.extend(next);
            assert_eq!(self.read_epochs(end), prior);
            if end < through {
                assert!(reconcile(&self.request, &prior, Some(&original), receipt).is_err());
                // Lose the committing listener too. All surviving information
                // on the replacement side must come from the durable stream.
                let pid = server.0.id();
                assert!(server.0.try_wait().unwrap().is_none());
                server.0.kill().unwrap();
                assert!(!server.0.wait().unwrap().success());
                std::fs::remove_file(self.lane.join("journal-ready.json")).unwrap();
                (*server, *socket) = connect(&self.lane);
                assert_ne!(server.0.id(), pid);
                checked_head(socket, &prior);
                assert_eq!(prior, self.read_epochs(end));
                journal_kills += 1;
            }
        }
        assert!(
            restore_batch(&self.request, &prior, Some(&original), receipt, 128)
                .unwrap()
                .is_empty()
        );
        assert_eq!(packet(&prior), *original.get("events").unwrap());
        let recovered = self.recover(through);
        for role in ["audit", "repeat"] {
            let (mut reader, result) = self.start(role, &prior, through);
            assert!(reader.0.wait().unwrap().success());
            assert_eq!(&result, recovered.report());
        }
        assert_eq!(self.read_epochs(through), prior);
        let epoch = generation(through);
        assert_eq!(interruptions, epoch + 1);
        assert_eq!(journal_kills, epoch);
        // The external observer reads the replacement database before a
        // producer can even propose a new input. No order authority is conveyed.
        let verified = self
            .lane
            .parent()
            .unwrap()
            .join(format!("observed-{through}.json"));
        assert!(!verified.exists());
        eprintln!("EPOCH_IMPORT through={through} epoch={epoch} interruptions={interruptions} journal_kills={journal_kills} missing={missing} disputes={disputes}");
        wait_until(&verified);
        assert_eq!(
            jsonutil::load(&verified).unwrap(),
            Json::str(receipt.bundle.hex())
        );
        assert_eq!(self.read_epochs(through), prior);
        checked_head(socket, &prior);
        prior
    }
}
