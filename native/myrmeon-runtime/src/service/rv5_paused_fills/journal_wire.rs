fn connect(lane: &Path) -> (Journal, TcpStream) {
    connect_with_opening(lane, None)
}

fn connect_with_opening(
    lane: &Path,
    opening: Option<(&myrmeon_core::core::EconomicCore, bool)>,
) -> (Journal, TcpStream) {
    let (child, addr) = start_journal(lane);
    let mut socket = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    set_timeouts(&socket, 10000, 10000).unwrap();
    let boot = boot_namespace(&lane.join("boot.txt")).unwrap();
    let welcome = handshake_client(&mut socket, PeerRole::Journal, TOKEN, &boot, CHILD_TEST).unwrap();
    if let Some((core, existing)) = opening {
        let config = core.config();
        let scope = &config.descriptor;
        if scope.mode == myrmeon_core::ids::Mode::Paper {
            use crate::journal::paper_namespace;
            let stream = myrmeon_core::multidomain::journal_stream_id(&scope.risk_domain);
            paper_namespace::claim_stream(&mut socket, &welcome, &stream).unwrap();
            let identity = paper_namespace::Owner::new(
                &stream, scope.account.as_str(), scope.venue.as_str(), &config.client_namespace,
                config.logical_run.as_str(), core.semantic_digest(), false,
            ).unwrap();
            let directory = lane.canonicalize().unwrap();
            let key = myrmeon_core::ids::Digest::of(directory.to_str().unwrap().as_bytes());
            identity.register(key).unwrap().claim(&mut socket, &welcome, existing).unwrap();
        }
    }
    (child, socket)
}

fn head(socket: &mut TcpStream, stream: &str) -> Json {
    let query =
        protocol::message(protocol::JOURNAL_STREAM_HEAD).set("stream_id", Json::str(stream));
    write_frame(socket, &query).unwrap();
    let reply = read_frame(socket).unwrap();
    assert_eq!(reply.str_field("type"), Ok(protocol::JOURNAL_STREAM_HEAD));
    reply
}

fn commit(socket: &mut TcpStream, stream: &str, epoch: &DurableEpoch, prior: u64) -> Json {
    let start = epoch.events.partition_point(|e| e.sequence <= prior);
    let batch = &epoch.events[start..];
    assert_eq!(batch[0].sequence, prior + 1);
    write_frame(
        socket,
        &protocol::journal_append(stream, epoch.epoch, batch),
    )
    .unwrap();
    let frame = read_frame(socket).unwrap();
    let ack = protocol::journal_ack_from(&frame).unwrap();
    assert_eq!(ack.stream_id, stream);
    assert_eq!(ack.epoch, epoch.epoch);
    assert_eq!(ack.durable_prefix, epoch.durable_prefix);
    assert_eq!(ack.verified_digest, epoch.durable_digest);
    let reply = head(socket, stream);
    let pin = Pin::from_journal(stream, &reply).unwrap();
    assert_eq!(pin.anchor.position.sequence, ack.durable_prefix);
    assert_eq!(pin.anchor.position.event_id, ack.verified_digest);
    assert_eq!(
        frame.get("journal_prefix_anchor"),
        Some(&pin.anchor.to_json())
    );
    reply
}
