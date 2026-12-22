# ADR-0015 · Emergency dispatch during Journal outages

Candidate decision, 2026-12-21. Changes the acknowledgement boundary in [ADR-0012](0012-desk-cancellation.md).

Waiting for a database acknowledgement can delay an emergency cancellation or an approved reduction. Sending without a durable record can erase the reservation and attempt identity on restart.

The service retains the existing PostgreSQL Journal and its asynchronous outbox. With the existing exclusive writer lease, a pending risk request can also trigger a background atomic write of the unacknowledged suffix beside the service status file. The first durable source covering the request permits a fresh authorization, deadline, order and STOP check. Local completion cannot acknowledge ordinary entries, advance PostgreSQL progress, release a reservation on cancel request or certify completed retirement. A failed write retries. If neither source can record the attempt, the gateway must not dispatch it. STOP still closes the gate locally.

On startup under that lease, compare account origin, stream, epoch, checksum and durable boundary. Verify every overlapping event against PostgreSQL including envelope fields outside its event ID. Append only missing events, check the durable head and remove the local file after confirmation. Never rebuild a gateway send queue. Keep the file on conflict and investigate before resuming.

The local record inherits the private service directory’s trust boundary. Its checksum detects accidental corruption only. Back up the entire directory with the original database. Do not restore a stale copy over newer state. A snapshot copies outstanding events on the service thread and uses a worker for disk I/O. Measure queue pressure before increasing the outbox limit. No history scan occurs on ordinary trading decisions.

See [tests](../../TESTING.md), [runtime](../../native/myrmeon-runtime/src/service/risk_dispatch.rs) and [Journal](../../native/myrmeon-runtime/src/journal.rs). Replace this path if one durable local write-ahead mechanism serves every dispatch class.
