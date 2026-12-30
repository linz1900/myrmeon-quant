//! Controlled full replay from the static opening. No checkpoint or tail skips.
//! The caller supplies the writer's watermark epoch, absolute D and last event
//! identity independently of the read-only database. An empty epoch can carry
//! an event issued by an older writer.

use super::*;

fn sql_error(error: PgError) -> EconError {
    EconError::InvalidInput(format!("paged recovery read failed: {error}"))
}

fn watermark(row: &[Option<String>]) -> Result<RecoveryAnchor> {
    let head = RecoveryAnchor {
        epoch: row_u64(row, 0, "epoch")?,
        sequence: row_u64(row, 1, "durable_prefix")?,
        event_id: Digest::parse_hex(row_text(row, 2, "durable_digest")?)?,
    };
    if head.epoch == 0 || (head.sequence == 0) != (head.event_id == Digest::ZERO) {
        return Err(EconError::Conflict {
            what: "invalid Journal watermark",
        });
    }
    Ok(head)
}

const EMPTY: RecoveryAnchor = RecoveryAnchor {
    epoch: 0,
    sequence: 0,
    event_id: Digest::ZERO,
};

fn current_head(pg: &mut PgConnection, stream: &str) -> Result<RecoveryAnchor> {
    // Do not scope this lookup to the old writer. A newer, even empty, epoch
    // disqualifies a stale pin with exactly the same sequence and event ID.
    let rows = pg
        .simple_query_bounded(
            &format!(
                "SELECT epoch, durable_prefix, durable_digest FROM {JOURNAL_SCHEMA}.journal_streams
         WHERE stream_id = {stream} ORDER BY epoch DESC LIMIT 1"
            ),
            QueryBudget::SMALL,
        )
        .map_err(sql_error)?;
    Ok(rows.first().map(|row| watermark(row)).transpose()?.unwrap_or(EMPTY))
}

fn check_capacity(sequence: u64, max_events: usize) -> Result<()> {
    if sequence > max_events as u64 {
        return Err(EconError::LimitExceeded {
            rule: "recovery_event_capacity",
            limit: max_events.to_string(),
            observed: sequence.to_string(),
        });
    }
    Ok(())
}

// Preserve the aggregate cap of the ordinary single watermark query, even
// for inherited epochs that consume no event budget. Mirror the PG client's
// simple_row_bytes_upper_bound until it exposes a shared counter.
fn charge_watermark(remaining: &mut QueryBudget, row: &[Option<String>]) -> Result<()> {
    let bytes = row.iter().fold(32usize, |n, cell| {
        n.saturating_add(8).saturating_add(cell.as_ref().map_or(1, String::len))
    });
    if remaining.max_rows == 0 || bytes > remaining.max_bytes {
        return Err(EconError::InvalidInput(
            "recovery watermark result budget exhausted".into(),
        ));
    }
    remaining.max_rows -= 1;
    remaining.max_bytes -= bytes;
    Ok(())
}

fn blocked(reason: &str) -> RecoveryOutcome {
    RecoveryOutcome::blocked(reason, ReplayOutcome::default(), ReconciliationOutcome::not_attempted())
}

/// Test-only instrumentation sees counts, never the staged Core or event buffers.
pub(super) fn restore(
    config: &RecoveryConfig,
    opening: &mut EconomicCore,
    current_epoch: u64,
    clock: &AuthorityClockHandle,
    account: RecoveryAccount<'_>,
    writer: RecoveryAnchor,
    probe: RecoveryProbe<'_, EconomicCore>,
    mut page_applied: impl FnMut(usize),
) -> Result<RecoveryOutcome> {
    let descriptor = &opening.config().descriptor;
    if opening.seq() != 0
        || opening.last_event_id().is_some()
        || opening.pending_event_count() != 0
        || descriptor.mode != myrmeon_core::ids::Mode::LiveControlled
        || config.stream_id != RecoveryConfig::stream_id_for_risk_domain(descriptor.risk_domain.as_str())
        || config.pg.host != "127.0.0.1"
        || config.timeline != opening.timeline().as_str()
        || current_epoch <= 1
        || current_epoch <= writer.epoch
    {
        return Err(EconError::Conflict {
            what: "paged recovery requires a controlled opening and successor writer",
        });
    }
    let mut scoped = config.clone();
    scoped.replay_through_epoch = Some(current_epoch - 1);
    let timeline = TimelineId::new(scoped.timeline.clone())?;
    let stream = pg::quote_literal(&scoped.stream_id);
    let mut pg = PgConnection::connect(&scoped.pg).map_err(sql_error)?;
    // A failure drops this dedicated reader and its read-only transaction.
    pg.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .map_err(sql_error)?;
    if current_head(&mut pg, &stream)? != writer {
        return Ok(blocked("JOURNAL_RECOVERY_HEAD_MISMATCH"));
    }
    check_capacity(writer.sequence, scoped.max_events)?;
    let mut previous = EMPTY;
    let mut replay = ReplayOutcome::default();
    let mut prior_horizon = 0;
    let mut account_horizon = 0;
    let mut witnessed = false;
    let mut staged = Some(opening.clone());
    let mut remaining = pg.result_budget();
    // Bound watermark input too. Only the epoch IDs required by ReplayOutcome
    // and the Core's own replay identities survive the page that supplied them.
    while previous.epoch < writer.epoch {
        let cursor = if previous == EMPTY {
            String::new()
        } else {
            format!("AND epoch > {}", previous.epoch)
        };
        let rows = pg
            .simple_query_bounded(
                &format!(
                    "SELECT epoch, durable_prefix, durable_digest FROM {JOURNAL_SCHEMA}.journal_streams
             WHERE stream_id = {stream} {cursor} ORDER BY epoch LIMIT 1024"
                ),
                QueryBudget::RECOVERY_PAGE,
            )
            .map_err(sql_error)?;
        if rows.is_empty() {
            return Err(EconError::Conflict {
                what: "Journal watermark history stopped before the writer head",
            });
        }
        for row in rows {
            charge_watermark(&mut remaining, &row)?;
            let next = watermark(&row)?;
            if next.epoch <= previous.epoch
                || next.sequence < previous.sequence
                || next.sequence > writer.sequence
                || (next.sequence == previous.sequence && next.event_id != previous.event_id)
            {
                return Err(EconError::Conflict {
                    what: "Journal watermark continuity",
                });
            }
            if next.sequence > previous.sequence {
                visit_epoch_event_pages(
                    &mut pg,
                    &scoped.stream_id,
                    next.epoch,
                    previous.sequence + 1,
                    next.sequence,
                    next.event_id,
                    |_, page| {
                        if page[0].sequence != replay.last_sequence + 1 {
                            return Err(EconError::Conflict {
                                what: "noncontiguous recovery page",
                            });
                        }
                        for event in &page {
                            witnessed |= witnessed_account_event(event);
                            if event.logical_time.timeline_id == timeline {
                                prior_horizon = prior_horizon.max(event.logical_time.ticks_ns);
                                account_horizon = account_horizon.max(account_event_floor(event));
                            }
                        }
                        let end = page.last().expect("validated nonempty page");
                        let core = staged.take().expect("private replay owner").replay_owned_batch(&page)?;
                        if core.seq() != end.sequence
                            || core.last_event_id() != Some(end.event_id)
                            || core.stream_epoch() != next.epoch
                        {
                            return Err(EconError::Conflict {
                                what: "Core did not reach the verified page boundary",
                            });
                        }
                        staged = Some(core);
                        replay.events += page.len();
                        replay.last_sequence = end.sequence;
                        replay.last_event_id = end.event_id;
                        page_applied(page.len());
                        Ok(())
                    },
                )?;
            }
            // Match load_durable_epochs_after: skip initial zero watermarks,
            // include inherited nonzero ones without advancing the Core.
            if next.sequence > 0 {
                replay.replayed_epochs.push(next.epoch);
            }
            previous = next;
        }
    }
    if previous != writer
        || replay.events as u64 != writer.sequence
        || replay.last_sequence != writer.sequence
        || replay.last_event_id != writer.event_id
    {
        return Ok(blocked("JOURNAL_RECOVERY_HEAD_MISMATCH"));
    }
    pg.simple_query("COMMIT").map_err(sql_error)?;
    if writer.sequence == 0 {
        return Ok(blocked("NO_DURABLE_PREFIX"));
    }
    let mut core = staged.expect("verified private replay owner");
    replay.semantic_digest = core.semantic_digest();
    // Use a fresh snapshot on each side of the independent observation. These
    // checks cannot grant an exclusive writer lease. No live caller is wired.
    if current_head(&mut pg, &stream)? != writer {
        return Ok(blocked("JOURNAL_RECOVERY_HEAD_MISMATCH"));
    }
    let observations = load_reconciliation_inputs(&scoped, account, witnessed);
    let outcome = probe_and_reconcile(
        &scoped,
        &mut core,
        clock,
        current_epoch,
        observations,
        RestoredPrefix {
            replay,
            prior_horizon,
            account_horizon,
            previously_witnessed_account: witnessed,
            checkpoint_status: "DISABLED".into(),
            checkpoint_base: 0,
            checkpoint_details: Json::Null,
            native_report: None,
        },
        Some(probe),
    )?;
    if current_head(&mut pg, &stream)? != writer {
        return Ok(blocked("JOURNAL_RECOVERY_HEAD_MISMATCH"));
    }
    *opening = core;
    Ok(outcome)
}

#[test]
fn paging_keeps_existing_absolute_event_limit() {
    assert_eq!(DEFAULT_MAX_REPLAY_EVENTS, 2_000_000);
    for sequence in [1_999_999, 2_000_000, 2_000_001] {
        assert_eq!(
            check_capacity(sequence, DEFAULT_MAX_REPLAY_EVENTS).is_ok(),
            sequence <= 2_000_000
        );
    }
}

#[test]
fn inherited_epochs_share_the_existing_watermark_budget() {
    let row = [Some("1".to_owned()), Some("0".to_owned()), Some(Digest::ZERO.hex())];
    let bytes = 32 + 3 * 8 + 1 + 1 + 64;
    for mut remaining in [QueryBudget::new(2, 3 * bytes), QueryBudget::new(3, 3 * bytes - 1)] {
        charge_watermark(&mut remaining, &row).unwrap();
        charge_watermark(&mut remaining, &row).unwrap();
        assert!(charge_watermark(&mut remaining, &row).is_err());
    }
}
