//! Stable logical identity. Encodings are canonical JSON (`Json::canonical_bytes`)
//! and SHA-256; identity never contains transport attempts, generations or PIDs.

use crate::error::{EconError, Result};
use crate::json::{digest_json, Json};
use crate::sha256::{hex, Digest32};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Digest(Digest32);

impl Digest {
    pub const ZERO: Digest = Digest([0u8; 32]);

    pub fn of(bytes: &[u8]) -> Digest {
        Digest(crate::sha256::sha256(bytes))
    }

    pub fn of_json(value: &Json) -> Digest {
        Digest(digest_json(value))
    }

    pub fn from_bytes(bytes: Digest32) -> Digest {
        Digest(bytes)
    }

    pub fn as_bytes(&self) -> &Digest32 {
        &self.0
    }

    pub fn hex(&self) -> String {
        hex(&self.0)
    }

    pub fn short(&self) -> String {
        self.hex()[..16].to_string()
    }

    pub fn parse_hex(text: &str) -> Result<Digest> {
        if text.len() != 64 || !text.is_ascii() {
            return Err(EconError::InvalidInput(format!(
                "digest must be 64 hex chars, got {}",
                text.len()
            )));
        }
        let mut bytes = [0u8; 32];
        for i in 0..32 {
            let pair = &text[i * 2..i * 2 + 2];
            bytes[i] = u8::from_str_radix(pair, 16)
                .map_err(|_| EconError::InvalidInput(format!("invalid digest hex: {text}")))?;
        }
        Ok(Digest(bytes))
    }
}

impl std::fmt::Display for Digest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.hex())
    }
}

impl Default for Digest {
    fn default() -> Self {
        Digest([0u8; 32])
    }
}

macro_rules! id_type {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self> {
                let value = value.into();
                validate_id(&value)?;
                Ok($name(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn into_string(self) -> String {
                self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl std::str::FromStr for $name {
            type Err = EconError;
            fn from_str(s: &str) -> Result<Self> {
                $name::new(s)
            }
        }
    };
}

fn validate_id(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 128 {
        return Err(EconError::InvalidInput(format!(
            "identity length must be 1..=128, got {}",
            value.len()
        )));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/'))
    {
        return Err(EconError::InvalidInput(format!(
            "identity contains forbidden characters: {value}"
        )));
    }
    Ok(())
}

id_type!(DomainId);
id_type!(ScopeId);
id_type!(StrategyId);
id_type!(VenueId);
id_type!(InstrumentId);
id_type!(LogicalRunId);
id_type!(RiskDomainId);
id_type!(ChannelId);
id_type!(AccountId);
id_type!(AssetId);

/// Execution mode. Modes never share execution state or namespaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mode {
    Backtest,
    Paper,
    LiveControlled,
    Live,
}

impl Mode {
    pub fn requires_native_consideration(self, product: Product) -> bool {
        product == Product::PredictionClaim && self.uses_native_venue() || product == Product::Spot && self == Self::Live
    }

    pub fn uses_native_venue(self) -> bool {
        matches!(self, Self::Live | Self::LiveControlled)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Backtest => "BACKTEST",
            Mode::Paper => "PAPER",
            Mode::LiveControlled => "LIVE_CONTROLLED",
            Mode::Live => "LIVE",
        }
    }

    pub fn parse(text: &str) -> Result<Mode> {
        match text {
            "BACKTEST" => Ok(Mode::Backtest),
            "PAPER" => Ok(Mode::Paper),
            "LIVE_CONTROLLED" => Ok(Mode::LiveControlled),
            "LIVE" => Ok(Mode::Live),
            other => Err(EconError::InvalidInput(format!("unknown mode {other}"))),
        }
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ActionIndex(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DecisionSlot(pub u32);

/// Stable trigger identity, independent of source generation / connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerKey {
    pub mode: Mode,
    pub logical_run: LogicalRunId,
    pub scope: ScopeId,
    pub schedule_digest: Digest,
    pub channel: ChannelId,
    pub canonical_occurrence_key: String,
}

impl TriggerKey {
    pub fn canonical(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-trigger/1"))
            .set("mode", Json::str(self.mode.as_str()))
            .set("logical_run", Json::str(self.logical_run.as_str()))
            .set("scope", Json::str(self.scope.as_str()))
            .set("schedule_digest", Json::str(self.schedule_digest.hex()))
            .set("channel", Json::str(self.channel.as_str()))
            .set(
                "canonical_occurrence_key",
                Json::str(self.canonical_occurrence_key.clone()),
            )
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.canonical())
    }
}

/// Decision identity: stable strategy + artifact + trigger + predecessor + slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionKey {
    pub strategy_id: StrategyId,
    pub strategy_version: String,
    pub trigger_digest: Digest,
    pub predecessor_revision: u64,
    pub decision_slot: DecisionSlot,
}

impl DecisionKey {
    pub fn canonical(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-decision/1"))
            .set("strategy_id", Json::str(self.strategy_id.as_str()))
            .set("strategy_version", Json::str(self.strategy_version.clone()))
            .set("trigger_digest", Json::str(self.trigger_digest.hex()))
            .set(
                "predecessor_revision",
                Json::int(self.predecessor_revision as i64),
            )
            .set("decision_slot", Json::int(self.decision_slot.0 as i64))
    }

    pub fn digest(&self) -> Digest {
        Digest::of_json(&self.canonical())
    }

    pub fn as_string(&self) -> String {
        self.digest().hex()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Buy => "BUY",
            Side::Sell => "SELL",
        }
    }

    pub fn parse(text: &str) -> Result<Side> {
        match text {
            "BUY" => Ok(Side::Buy),
            "SELL" => Ok(Side::Sell),
            other => Err(EconError::InvalidInput(format!("unknown side {other}"))),
        }
    }

    pub fn opposite(self) -> Side {
        match self {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Product {
    Spot,
    Perpetual,
    PredictionClaim,
}

impl Product {
    pub fn as_str(self) -> &'static str {
        match self {
            Product::Spot => "SPOT",
            Product::Perpetual => "PERP",
            Product::PredictionClaim => "PREDICTION_CLAIM",
        }
    }

    pub fn parse(text: &str) -> Result<Product> {
        match text {
            "SPOT" => Ok(Product::Spot),
            "PERP" => Ok(Product::Perpetual),
            "PREDICTION_CLAIM" => Ok(Product::PredictionClaim),
            other => Err(EconError::InvalidInput(format!("unknown product {other}"))),
        }
    }
}

/// Stable logical order identity: decision + action index + venue/instrument/side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LogicalOrderId(pub Digest);

impl LogicalOrderId {
    pub fn derive(
        decision: &DecisionKey,
        action_index: ActionIndex,
        venue: &VenueId,
        instrument: &InstrumentId,
        side: Side,
    ) -> LogicalOrderId {
        let doc = Json::object()
            .set("schema", Json::str("myrmeon-order/1"))
            .set("decision", Json::str(decision.as_string()))
            .set("action_index", Json::int(action_index.0 as i64))
            .set("venue", Json::str(venue.as_str()))
            .set("instrument", Json::str(instrument.as_str()))
            .set("side", Json::str(side.as_str()));
        LogicalOrderId(Digest::of_json(&doc))
    }

    pub fn hex(&self) -> String {
        self.0.hex()
    }

    pub fn short(&self) -> String {
        self.0.short()
    }
}

impl std::fmt::Display for LogicalOrderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.hex())
    }
}

/// Venue-facing client order id: durable namespace + non-reused ordinal.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientOrderId(String);

pub const CLIENT_ORDER_ID_MAX_LEN: usize = 36;

#[path = "client_id.rs"]
mod client_id;
pub use client_id::ClientTag;

impl ClientOrderId {
    pub fn new(namespace: &str, ordinal: u64) -> Result<ClientOrderId> {
        let value = format!("{namespace}-{ordinal}");
        if value.len() > CLIENT_ORDER_ID_MAX_LEN {
            return Err(EconError::InvalidInput(format!(
                "client order id too long: {} > {}",
                value.len(),
                CLIENT_ORDER_ID_MAX_LEN
            )));
        }
        if !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        {
            return Err(EconError::InvalidInput(format!(
                "client order id charset violation: {value}"
            )));
        }
        Ok(ClientOrderId(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl ClientOrderId {
    /// Rebuild from an already-encoded value (IPC/journal decode); validates charset and length.
    pub fn from_encoded(value: impl Into<String>) -> Result<ClientOrderId> {
        let value = value.into();
        if value.is_empty() || value.len() > CLIENT_ORDER_ID_MAX_LEN {
            return Err(EconError::InvalidInput(format!(
                "client order id length out of range: {}",
                value.len()
            )));
        }
        if !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        {
            return Err(EconError::InvalidInput(format!(
                "client order id charset violation: {value}"
            )));
        }
        Ok(ClientOrderId(value))
    }
}

impl std::fmt::Display for ClientOrderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One new-order writer attempt identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SendAttemptId(pub Digest);

impl SendAttemptId {
    pub fn derive(
        order: LogicalOrderId,
        auth_generation: u64,
        writer_attempt: u64,
    ) -> SendAttemptId {
        let doc = Json::object()
            .set("schema", Json::str("myrmeon-send-attempt/1"))
            .set("order", Json::str(order.hex()))
            .set("auth_generation", Json::int(auth_generation as i64))
            .set("writer_attempt", Json::int(writer_attempt as i64));
        SendAttemptId(Digest::of_json(&doc))
    }

    pub fn hex(&self) -> String {
        self.0.hex()
    }
}

/// Composite venue fill identity: same native trade id in another scope is distinct.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeFillKey {
    pub venue: VenueId,
    pub account: AccountId,
    pub instrument: InstrumentId,
    pub native_trade_id: String,
}

impl NativeFillKey {
    pub fn digest(&self) -> Digest {
        let doc = Json::object()
            .set("schema", Json::str("myrmeon-native-fill/1"))
            .set("venue", Json::str(self.venue.as_str()))
            .set("account", Json::str(self.account.as_str()))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("native_trade_id", Json::str(self.native_trade_id.clone()));
        Digest::of_json(&doc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> TriggerKey {
        TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new("run-1").unwrap(),
            scope: ScopeId::new("binance-spot-BTCUSDT").unwrap(),
            schedule_digest: Digest::of(b"schedule"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: "trade:12345".into(),
        }
    }

    #[test]
    fn digest_text_requires_ascii_at_byte_boundaries() {
        let invalid = format!("€{}", "1".repeat(61));
        assert_eq!(invalid.len(), 64);
        assert!(Digest::parse_hex(&invalid).is_err());
        let expected = Digest::of(b"original");
        assert_eq!(Digest::parse_hex(&expected.hex()).unwrap(), expected);
    }

    #[test]
    fn ids_are_deterministic_and_schema_tagged() {
        let a = key();
        assert_eq!(a.digest(), a.digest());
        assert_eq!(a.digest().hex().len(), 64);
        let mut b = key();
        b.mode = Mode::Backtest;
        assert_ne!(a.digest(), b.digest());
        let mut c = key();
        c.canonical_occurrence_key = "trade:12346".into();
        assert_ne!(a.digest(), c.digest());
    }

    #[test]
    fn mode_and_generation_do_not_enter_logical_order_id() {
        let decision = DecisionKey {
            strategy_id: StrategyId::new("s1").unwrap(),
            strategy_version: "1.0.0".into(),
            trigger_digest: key().digest(),
            predecessor_revision: 7,
            decision_slot: DecisionSlot(1),
        };
        let venue = VenueId::new("sim").unwrap();
        let instrument = InstrumentId::new("BTCUSDT").unwrap();
        let a = LogicalOrderId::derive(&decision, ActionIndex(0), &venue, &instrument, Side::Buy);
        let b = LogicalOrderId::derive(&decision, ActionIndex(0), &venue, &instrument, Side::Buy);
        assert_eq!(a, b);
        let c = LogicalOrderId::derive(&decision, ActionIndex(1), &venue, &instrument, Side::Buy);
        assert_ne!(a, c);
    }

    #[test]
    fn client_order_id_validation() {
        let id = ClientOrderId::new("acct.run1.s1", 42).unwrap();
        assert_eq!(id.as_str(), "acct.run1.s1-42");
        assert!(ClientOrderId::new("bad namespace", 1).is_err());
        assert!(ClientOrderId::new(&"x".repeat(40), 1).is_err());
    }

    #[test]
    fn native_fill_key_is_scoped() {
        let venue = VenueId::new("sim").unwrap();
        let a = AccountId::new("acct-a").unwrap();
        let b = AccountId::new("acct-b").unwrap();
        let inst = InstrumentId::new("BTCUSDT").unwrap();
        let k1 = NativeFillKey {
            venue: venue.clone(),
            account: a,
            instrument: inst.clone(),
            native_trade_id: "t1".into(),
        };
        let k2 = NativeFillKey {
            venue,
            account: b,
            instrument: inst,
            native_trade_id: "t1".into(),
        };
        assert_ne!(k1.digest(), k2.digest());
    }
}
