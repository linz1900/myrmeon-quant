//! Operator-only deadline changes never pass through the general capital parser.
use super::*;
use crate::event::DomainEvent;

pub(crate) const CONFIRMATION_SCHEMA: &str = "myrmeon-grant-extension-confirmed/1";

// Only the latest intent for the current grant can acquire a confirmation.
// Preserve its exact identity across both live snapshots and replay cuts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExtensionIntent {
    pub event: DomainEvent,
    pub confirmation: Option<DomainEvent>,
}

impl ExtensionIntent {
    pub(super) fn to_json(&self) -> Json {
        let row = Json::object().set("intent", self.event.to_json());
        match &self.confirmation {
            Some(proof) => row.set("confirmation", proof.to_json()),
            None => row,
        }
    }

    pub(super) fn read(row: &Json) -> Result<Box<Self>> {
        Ok(Box::new(Self {
            event: DomainEvent::from_json(field(row, "intent")?)?,
            confirmation: row
                .get("confirmation")
                .map(DomainEvent::from_json)
                .transpose()?,
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantExtension {
    pub command_id: String,
    pub grant: CapitalGrantRef,
    pub auth_generation: u64,
    pub reviewed_grant_digest: Digest,
    pub previous_expires_at_ms: u64,
    pub expires_at_ms: u64,
}

impl GrantExtension {
    pub fn to_json(&self) -> Json {
        self.grant
            .write(Json::object())
            .set("action", Json::str("EXTEND_GRANT"))
            .set("command_id", Json::str(&self.command_id))
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set(
                "reviewed_grant_digest",
                Json::str(self.reviewed_grant_digest.hex()),
            )
            .set(
                "previous_expires_at_ms",
                Json::int(self.previous_expires_at_ms as i64),
            )
            .set("expires_at_ms", Json::int(self.expires_at_ms as i64))
    }

    /// Decode only the canonical, operator-reviewed deadline change.
    pub fn from_json(row: &Json) -> Result<Self> {
        Self::read(row)
    }

    pub(crate) fn read(row: &Json) -> Result<Self> {
        let command = Self {
            command_id: identifier(row.str_field("command_id")?)?,
            grant: CapitalGrantRef::read(row)?,
            auth_generation: row.uint_field("auth_generation")?,
            reviewed_grant_digest: Digest::parse_hex(row.str_field("reviewed_grant_digest")?)?,
            previous_expires_at_ms: row.uint_field("previous_expires_at_ms")?,
            expires_at_ms: row.uint_field("expires_at_ms")?,
        };
        if command.to_json() != *row || command.previous_expires_at_ms >= command.expires_at_ms {
            return Err(EconError::InvalidInput(
                "invalid deadline-only extension".into(),
            ));
        }
        Ok(command)
    }

    // Pending state is recovered from the receipt. No cash or delegation is reserved.
    fn legacy_effect(&self) -> Json {
        Json::object()
            .set("grant_extension", self.to_json())
            .set("credits", Json::array(vec![]))
    }

    pub(crate) fn transition(&self, before: u64, include_revisions: bool) -> Result<(Json, u64)> {
        let overflow = || EconError::Overflow("grant extension receipt revision");
        let before = i64::try_from(before).map_err(|_| overflow())?;
        let after = before.checked_add(1).ok_or_else(overflow)?;
        let mut effect = self.legacy_effect();
        if include_revisions {
            effect = effect
                .set("financial_revision_before", Json::int(before))
                .set("financial_revision_after", Json::int(after));
        }
        Ok((effect, after as u64))
    }
}

impl CapitalReceipt {
    pub(crate) fn grant_extension(&self) -> Result<Option<GrantExtension>> {
        let Some(row) = self.effect.get("grant_extension") else {
            return Ok(None);
        };
        let extension = GrantExtension::read(row)?;
        // Snapshots predate the revision pair. Accept only one complete shape.
        let expected = if self.effect.get("financial_revision_before").is_some() {
            let before = self.effect.uint_field("financial_revision_before")?;
            extension.transition(before, true)?.0
        } else {
            extension.legacy_effect()
        };
        if extension.command_id != self.command_id
            || self.command_digest != Digest::of_json(row)
            || expected != self.effect
        {
            return Err(EconError::Conflict {
                what: "inconsistent grant extension receipt",
            });
        }
        Ok(Some(extension))
    }
}
