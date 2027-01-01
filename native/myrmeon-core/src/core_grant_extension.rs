//! A deadline extension has no ledger posting and never replaces a contract.
//! The intent records consent and one revision. A separate durable fact
//! proves the owner saw that intent's ACK while the old term was still open.
use super::*;
use crate::capital::{ExtensionIntent, GrantExtension, CONFIRMATION_SCHEMA};
use crate::grant_diff::GrantDiff;

pub(super) const LEGACY_SCHEMA: &str = "myrmeon-grant-extension/1";
pub(super) const REVISION_SCHEMA: &str = "myrmeon-grant-extension/2";
pub(super) const SCHEMA: &str = "myrmeon-grant-extension/3";

fn stale() -> EconError {
    EconError::Conflict {
        what: "grant extension authority changed or inactive",
    }
}

fn identity(event: &DomainEvent) -> (u64, u64, Digest) {
    (event.stream_epoch, event.sequence, event.event_id)
}

fn confirmation_payload(receipt: &CapitalReceipt, command: &GrantExtension, now_ms: u64) -> Json {
    Json::object()
        .set("schema", Json::str(CONFIRMATION_SCHEMA))
        .set("command_id", Json::str(&command.command_id))
        .set("extension_event_id", Json::str(receipt.event_id.hex()))
        .set("extension_epoch", Json::int(receipt.epoch as i64))
        .set("extension_sequence", Json::int(receipt.sequence as i64))
        .set(
            "previous_expires_at_ms",
            Json::int(command.previous_expires_at_ms as i64),
        )
        .set("expires_at_ms", Json::int(command.expires_at_ms as i64))
        .set("authority_time_ms", Json::int(now_ms as i64))
}

impl EconomicCore {
    // Never bind the review to a moving balance, fill or financial revision.
    fn extension_digest(&self, grant: &CapitalGrant, auth_generation: u64) -> Digest {
        let d = &self.config.descriptor;
        Digest::of_json(
            &Json::object()
                // The review domain is independent of the Journal event version.
                .set("schema", Json::str(LEGACY_SCHEMA))
                .set("risk_domain", Json::str(d.risk_domain.as_str()))
                .set("mode", Json::str(d.mode.as_str()))
                .set("venue", Json::str(d.venue.as_str()))
                .set("account", Json::str(d.account.as_str()))
                .set("product", Json::str(d.product.as_str()))
                .set("settlement_asset", Json::str(self.config.quote.as_str()))
                .set("auth_generation", Json::int(auth_generation as i64))
                .set("grant", grant.to_json()),
        )
    }

    /// Return no command for an exact match. Replacement and shortening require
    /// a separate operator decision. The caller must preserve the reviewed command.
    pub fn review_grant_extension(
        &self,
        command_id: &str,
        reviewed: &CapitalGrant,
        requested: &CapitalGrant,
        now_ms: u64,
    ) -> Result<Option<GrantExtension>> {
        if self.stopped || self.capital.pending.is_some() {
            return Err(stale());
        }
        match self
            .capital
            .classify_grant_change(reviewed, requested, now_ms)?
        {
            GrantDiff::Unchanged => Ok(None),
            GrantDiff::Replacement => Err(stale()),
            GrantDiff::Extend {
                previous_expires_at_ms,
                expires_at_ms,
            } => {
                let extension = GrantExtension {
                    command_id: crate::capital::identifier(command_id)?,
                    grant: reviewed.grant.clone(),
                    auth_generation: self.auth_generation,
                    reviewed_grant_digest: self.extension_digest(reviewed, self.auth_generation),
                    previous_expires_at_ms,
                    expires_at_ms,
                };
                self.check_grant_extension(&extension, now_ms)?;
                Ok(Some(extension))
            }
        }
    }

    fn check_prior_grant(&self, grant: &CapitalGrant, command: &GrantExtension) -> Result<()> {
        if grant.revoked
            || grant.grant != command.grant
            || grant.expires_at_ms != Some(command.previous_expires_at_ms)
            || command.reviewed_grant_digest
                != self.extension_digest(grant, command.auth_generation)
        {
            return Err(stale());
        }
        Ok(())
    }

    fn check_grant_extension(&self, command: &GrantExtension, now_ms: u64) -> Result<()> {
        let grant = self.capital.confirmed_grant().ok_or_else(stale)?;
        self.check_prior_grant(grant, command)?;
        if command.auth_generation != self.auth_generation {
            return Err(stale());
        }
        self.check_extension_authority(grant, now_ms)
    }

    fn check_extension_authority(&self, grant: &CapitalGrant, now_ms: u64) -> Result<()> {
        if self.stopped
            || self.capital.pending.is_some()
            || self.open_extension_intent()
            || !matches!(
                self.config.descriptor.mode,
                Mode::Paper | Mode::LiveControlled | Mode::Live
            )
            || !grant.contains_time(now_ms)
            || self.capital_domain_uncertain()
            || self.has_unresolved_settlement()
        {
            return Err(stale());
        }
        grant.validate_new_principal_limits(self.config.capital.cap)?;
        grant.validate_new_turnover_limits()?;
        if grant.desk_source.is_some() {
            self.check_desk_origin(grant)?;
            if !self.desk_evidence_clear() {
                return Err(stale());
            }
        }
        Ok(())
    }

    /// Private owner projection. Consent covers the entire current grant and
    /// authority generation. The second digest lets clients match their local copy.
    pub fn grant_extension_review(&self, now_ms: u64) -> Result<Json> {
        let grant = self.capital.confirmed_grant().ok_or_else(stale)?;
        self.check_extension_authority(grant, now_ms)?;
        let deadline = grant.expires_at_ms.ok_or_else(stale)?;
        if deadline >= i64::MAX as u64 || self.auth_generation > i64::MAX as u64 {
            return Err(stale());
        }
        Ok(grant
            .grant
            .write(Json::object())
            .set(
                "previous_expires_at_ms",
                Json::int(deadline as i64),
            )
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set(
                "reviewed_grant_digest",
                Json::str(self.extension_digest(grant, self.auth_generation).hex()),
            )
            .set(
                "grant_sha256",
                Json::str(Digest::of_json(&grant.to_json()).hex()),
            ))
    }

    pub fn grant_extension_receipt(
        &self,
        command: &GrantExtension,
    ) -> Result<Option<CapitalSubmission>> {
        self.capital_submission(&command.command_id, &command.to_json())
    }

    fn record_extension(
        &mut self,
        command: &GrantExtension,
        event: &DomainEvent,
        effect: Json,
    ) -> CapitalReceipt {
        let receipt = CapitalReceipt {
            command_id: command.command_id.clone(),
            command_digest: Digest::of_json(&command.to_json()),
            epoch: event.stream_epoch,
            sequence: event.sequence,
            event_id: event.event_id,
            effect,
        };
        self.capital
            .receipts
            .insert(receipt.command_id.clone(), receipt.clone());
        if event.payload.str_field("schema") == Ok(SCHEMA) {
            self.capital.extension_intent = Some(Box::new(ExtensionIntent {
                event: event.clone(),
                confirmation: None,
            }));
        }
        receipt
    }

    fn extension_payload(&self, row: Json, now_ms: u64, effect: &Json, schema: &str) -> Json {
        let payload = self
            .capital_payload(row, now_ms, effect)
            .set("schema", Json::str(schema));
        if schema == SCHEMA {
            payload.set("confirmation_schema", Json::str(CONFIRMATION_SCHEMA))
        } else {
            payload
        }
    }

    /// Only the account owner may call after verifying an operator decision on
    /// this exact command. Supply current principal, credential and time from
    /// the owner independently of the request. A retry returns historical proof.
    pub fn propose_grant_extension(
        &mut self,
        command: &GrantExtension,
        principal: &str,
        credential_binding: Digest,
        now_ms: u64,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<CapitalSubmission> {
        let row = command.to_json();
        let grant = self.capital.grant().ok_or_else(stale)?;
        if grant.principal != principal
            || grant.credential_binding != credential_binding
            || logical.timeline_id != self.timeline
            || now_ms > i64::MAX as u64
            || GrantExtension::read(&row)? != *command
        {
            return Err(stale());
        }
        if let Some(submission) = self.capital_submission(&command.command_id, &row)? {
            return Ok(submission);
        }
        self.check_grant_extension(command, now_ms)?;
        let sequence = self
            .seq
            .checked_add(1)
            .ok_or(EconError::Overflow("capital event sequence"))?;
        let (effect, revision) = command.transition(self.financial_revision, true)?;
        let payload = self.extension_payload(row, now_ms, &effect, SCHEMA);
        self.financial_revision = revision;
        self.seq = sequence;
        let event = self.issue_event(
            DomainEventType::CapitalManagementInstalled,
            payload,
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        let receipt = self.record_extension(command, &event, effect);
        self.capital.pending = Some(PendingCapital {
            command_id: receipt.command_id.clone(),
            prior_membership: None,
            affected_strategies: BTreeSet::new(),
            all_managed: false,
            credits: BTreeMap::new(),
            returned: None,
        });
        self.emit(event);
        Ok(CapitalSubmission::Pending(receipt))
    }

    pub(super) fn grant_extension_pending(&self) -> bool {
        self.capital
            .pending_receipt()
            .is_some_and(|r| r.effect.get("grant_extension").is_some())
    }

    // Replay never installs a live ACK waiter. Within the intent's epoch only
    // its proof or linked closure can release the capital command sequence.
    pub(super) fn open_extension_intent(&self) -> bool {
        self.capital
            .extension_intent
            .as_ref()
            .is_some_and(|intent| {
                intent.event.stream_epoch == self.stream_epoch
                    && intent.confirmation.is_none()
                    && !self.capital.grant_expired()
            })
    }

    fn pending_grant_intent(&self) -> Option<&ExtensionIntent> {
        let receipt = self.capital.pending_receipt()?;
        self.capital.extension_intent.as_deref().filter(|intent| {
            identity(&intent.event) == (receipt.epoch, receipt.sequence, receipt.event_id)
        })
    }

    fn pending_confirmation(&self) -> Option<&DomainEvent> {
        self.pending_grant_intent()?.confirmation.as_ref()
    }

    /// The reply always identifies the original receipt. The Journal event
    /// that releases it changes after the owner records a timely first ACK.
    pub fn pending_capital_ack_target(&self) -> Option<(u64, u64, Digest)> {
        let receipt = self.capital.pending_receipt()?;
        Some(match self.pending_confirmation() {
            Some(proof) => identity(proof),
            None => (receipt.epoch, receipt.sequence, receipt.event_id),
        })
    }

    /// Maintenance only. The trading path continues to read the old grant
    /// until proof durability. A staged timely decision is already ordered
    /// before any subsequent observation of the *new* deadline.
    pub fn grant_expiry_deadline_ms(&self) -> Option<u64> {
        let grant = self.capital.grant()?;
        Some(match self.pending_confirmation() {
            Some(proof) => proof
                .payload
                .uint_field("expires_at_ms")
                .expect("validated confirmation"),
            None => grant.expires_at_ms?,
        })
    }

    /// Call only for a verified durable intent. None leaves the original
    /// receipt pending on the emitted proof. A late observation instead
    /// retires the old grant and returns the recorded intent unchanged.
    pub fn ack_grant_extension_intent(
        &mut self,
        epoch: u64,
        sequence: u64,
        event_id: Digest,
        now_ms: u64,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Option<CapitalReceipt>> {
        let intent = self.pending_grant_intent().ok_or_else(stale)?;
        if identity(&intent.event) != (epoch, sequence, event_id)
            || epoch != self.stream_epoch
            || intent.confirmation.is_some()
            || logical.timeline_id != self.timeline
            || now_ms > i64::MAX as u64
        {
            return Err(stale());
        }
        let receipt = self.capital.pending_receipt().ok_or_else(stale)?;
        let command = receipt.grant_extension()?.ok_or_else(stale)?;
        self.check_prior_grant(self.capital.grant().ok_or_else(stale)?, &command)?;
        if self.capital.grant_expired() || now_ms >= command.previous_expires_at_ms {
            let receipt = receipt.clone();
            if !self.capital.grant_expired() && !self.observe_grant_expiry(now_ms, logical, mono)? {
                return Err(stale());
            }
            self.capital.pending = None;
            return Ok(Some(receipt));
        }
        let submitted_ms = intent
            .event
            .payload
            .uint_field::<u64>("authority_time_ms")?;
        if now_ms < submitted_ms {
            return Err(stale());
        }
        let payload = confirmation_payload(receipt, &command, now_ms);
        self.seq = self
            .seq
            .checked_add(1)
            .ok_or(EconError::Overflow("capital event sequence"))?;
        let proof = self.issue_event(
            DomainEventType::CapitalManagementInstalled,
            payload,
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.capital
            .extension_intent
            .as_mut()
            .expect("verified intent")
            .confirmation = Some(proof.clone());
        self.emit(proof);
        Ok(None)
    }

    pub(super) fn finish_grant_extension(&mut self, command: &GrantExtension) -> Result<()> {
        if self.capital.extension_intent.is_some() {
            let intent = self.pending_grant_intent().ok_or_else(stale)?;
            if intent.confirmation.is_none() || intent.event.stream_epoch != self.stream_epoch {
                return Err(stale());
            }
            if self.capital.grant_expired() {
                // The new deadline also elapsed before the proof ACK arrived.
                return Ok(());
            }
        }
        self.confirm_grant_extension(command)
    }

    fn confirm_grant_extension(&mut self, command: &GrantExtension) -> Result<()> {
        self.check_prior_grant(self.capital.grant().ok_or_else(stale)?, command)?;
        // Never clear STOP, a journaled closure or any contract's own expiry.
        if !self.capital.grant_expired() {
            self.capital
                .grant
                .as_mut()
                .expect("verified grant")
                .expires_at_ms = Some(command.expires_at_ms);
        }
        Ok(())
    }

    pub(super) fn replay_grant_extension(
        &mut self,
        event: &DomainEvent,
        schema: &str,
    ) -> Result<()> {
        let command = GrantExtension::read(field(&event.payload, "command")?)?;
        if self.capital.receipt(&command.command_id).is_some() {
            return Err(EconError::DuplicateConflict {
                key: command.command_id,
            });
        }
        let now_ms = event.payload.uint_field("authority_time_ms")?;
        self.check_grant_extension(&command, now_ms)?;
        let (effect, revision) =
            command.transition(self.financial_revision, schema != LEGACY_SCHEMA)?;
        let expected = self.extension_payload(command.to_json(), now_ms, &effect, schema);
        if !event.causal_refs.is_empty() || expected != event.payload {
            return Err(EconError::Conflict {
                what: "inconsistent grant extension event",
            });
        }
        if schema != SCHEMA {
            if self.capital.extension_intent.is_some()
                || self.capital.grant().is_some_and(CapitalGrant::has_disabled_limit)
            {
                return Err(stale());
            }
            self.confirm_grant_extension(&command)?;
        }
        self.financial_revision = revision;
        self.record_extension(&command, event, effect);
        Ok(())
    }

    fn intent_receipt(&self, intent: &ExtensionIntent) -> Result<&CapitalReceipt> {
        let id = field(&intent.event.payload, "command")?.str_field("command_id")?;
        let receipt = self.capital.receipt(id).ok_or_else(stale)?;
        if identity(&intent.event) != (receipt.epoch, receipt.sequence, receipt.event_id) {
            return Err(stale());
        }
        Ok(receipt)
    }

    fn check_confirmation(
        &self,
        intent: &ExtensionIntent,
        proof: &DomainEvent,
        command: &GrantExtension,
    ) -> Result<()> {
        let receipt = self.intent_receipt(intent)?;
        let submitted_ms = intent
            .event
            .payload
            .uint_field::<u64>("authority_time_ms")?;
        let now_ms = proof.payload.uint_field::<u64>("authority_time_ms")?;
        if proof.stream_epoch != receipt.epoch
            || proof.sequence <= receipt.sequence
            || proof.financial_revision < intent.event.financial_revision
            || proof.auth_generation < intent.event.auth_generation
            || now_ms < submitted_ms
            || now_ms >= command.previous_expires_at_ms
            || !proof.causal_refs.is_empty()
            || proof.payload != confirmation_payload(receipt, command, now_ms)
        {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn replay_extension_confirmation(&mut self, proof: &DomainEvent) -> Result<()> {
        if !self.open_extension_intent() {
            return Err(stale());
        }
        let intent = self.capital.extension_intent.as_ref().ok_or_else(stale)?;
        let command = self
            .intent_receipt(intent)?
            .grant_extension()?
            .ok_or_else(stale)?;
        self.check_confirmation(intent, proof, &command)?;
        self.confirm_grant_extension(&command)?;
        self.capital
            .extension_intent
            .as_mut()
            .expect("verified intent")
            .confirmation = Some(proof.clone());
        Ok(())
    }

    pub(super) fn check_extension_snapshot(&self) -> Result<()> {
        let Some(intent) = self.capital.extension_intent.as_ref() else {
            return Ok(());
        };
        let receipt = self.intent_receipt(intent)?;
        let command = receipt.grant_extension()?.ok_or_else(stale)?;
        let event = &intent.event;
        let now_ms = event.payload.uint_field::<u64>("authority_time_ms")?;
        let pending = self.pending_grant_intent().is_some();
        let grant = self.capital.grant().ok_or_else(stale)?;
        let installed = intent.confirmation.is_some() && (!pending || self.capital.grant_expired());
        let expected_term = if installed {
            command.expires_at_ms
        } else {
            command.previous_expires_at_ms
        };
        let mut prior = grant.clone();
        self.capital.undo_later_additions(&mut prior, receipt.sequence)?;
        prior.expires_at_ms = Some(command.previous_expires_at_ms);
        self.check_prior_grant(&prior, &command)?;
        if grant.expires_at_ms != Some(expected_term)
            || pending != self.grant_extension_pending()
            || !prior.contains_time(now_ms)
            || event.auth_generation != command.auth_generation
            || event.financial_revision
                != receipt
                    .effect
                    .uint_field::<u64>("financial_revision_after")?
            || event.payload
                != self.extension_payload(command.to_json(), now_ms, &receipt.effect, SCHEMA)
            || pending
                && (receipt.epoch != self.stream_epoch
                    || self
                        .capital
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.all_managed || !p.affected_strategies.is_empty()))
            || (pending || self.open_extension_intent())
                && self
                    .capital
                    .receipts
                    .values()
                    .any(|r| r.sequence > receipt.sequence)
        {
            return Err(stale());
        }
        for row in std::iter::once(event).chain(intent.confirmation.as_ref()) {
            if !self.valid_capital_envelope(row)
                || row.domain_id != self.config.descriptor.risk_domain
                || row.logical_run != self.config.logical_run
                || !row.causal_refs.is_empty()
                || row.sequence == 0
                || row.sequence > self.seq
                || row.sequence == self.seq && Some(row.event_id) != self.last_event_id
                || row.auth_generation > self.auth_generation
                || row.financial_revision > self.financial_revision
                || row.payload_digest != Digest::of_json(&row.payload)
            {
                return Err(stale());
            }
        }
        if let Some(proof) = &intent.confirmation {
            self.check_confirmation(intent, proof, &command)?;
        }
        Ok(())
    }

    /// A same-epoch intent must close with its exact link until a proof is
    /// issued. A later epoch has no ACK waiter and closes the old grant plainly.
    /// Legacy replay alone already applied the extension, so only that format
    /// needs the linked closure to restore the original deadline.
    pub(super) fn unconfirmed_grant_deadline(
        &self,
        grant: &CapitalGrant,
        replay: Option<&Json>,
    ) -> Result<Option<(u64, &CapitalReceipt)>> {
        if let Some(intent) = &self.capital.extension_intent {
            if !self.open_extension_intent() {
                return Ok(None);
            }
            let receipt = self.intent_receipt(intent)?;
            let command = receipt.grant_extension()?.ok_or_else(stale)?;
            self.check_prior_grant(grant, &command)?;
            return Ok(Some((command.previous_expires_at_ms, receipt)));
        }
        let receipt = match replay {
            Some(row) if row.get("unconfirmed_extension").is_some() => self
                .capital
                .receipt(row.str_field("unconfirmed_extension")?)
                .ok_or_else(stale)?,
            Some(_) => return Ok(None),
            None => match self.capital.pending_receipt() {
                Some(receipt) => receipt,
                None => return Ok(None),
            },
        };
        let command = receipt.grant_extension()?.ok_or_else(stale)?;
        let mut prior = grant.clone();
        if replay.is_some() {
            if grant.has_disabled_limit() || grant.expires_at_ms != Some(command.expires_at_ms) {
                return Err(stale());
            }
            prior.expires_at_ms = Some(command.previous_expires_at_ms);
        }
        self.check_prior_grant(&prior, &command)?;
        Ok(Some((command.previous_expires_at_ms, receipt)))
    }
}
