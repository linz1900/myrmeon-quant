//! The suffix locates a candidate. It carries no authority or economic proof.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientTag {
    Decimal,
    Manual,
    Strategy(u16),
}

fn invalid() -> EconError {
    EconError::InvalidInput("invalid or exhausted client order ID".into())
}

fn base36(mut n: u64, width: usize) -> Result<String> {
    let mut encoded = vec![b'0'; width];
    for digit in encoded.iter_mut().rev() {
        *digit = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"[(n % 36) as usize];
        n /= 36;
    }
    if n != 0 || width == 0 {
        return Err(invalid());
    }
    String::from_utf8(encoded).map_err(|_| invalid())
}

impl ClientOrderId {
    /// Preserve decimal bytes on legacy lanes. Tagged ordinals occupy the full
    /// remaining venue width and cannot be truncated, wrapped or re-prefixed.
    pub fn encode_in(namespace: &str, ordinal: u64, tag: ClientTag) -> Result<Self> {
        if ordinal >= i64::MAX as u64 {
            return Err(invalid());
        }
        let (class, slot) = match tag {
            // Empty historical namespaces produced canonical IDs such as "-1".
            ClientTag::Decimal => return Self::new(namespace, ordinal),
            ClientTag::Manual => ('M', 0),
            ClientTag::Strategy(slot) if slot != 0 => ('S', slot),
            _ => return Err(invalid()),
        };
        let width = (CLIENT_ORDER_ID_MAX_LEN - 4)
            .checked_sub(namespace.len())
            .ok_or_else(invalid)?;
        if namespace.is_empty() || ordinal == 0 {
            return Err(invalid());
        }
        let slot = base36(u64::from(slot), 2)?;
        let digits = base36(ordinal, width)?;
        Self::from_encoded(format!("{namespace}-{class}{slot}{digits}"))
    }

    pub fn decode_in(&self, namespace: &str) -> Result<(u64, ClientTag)> {
        let suffix = self
            .as_str()
            .strip_prefix(namespace)
            .and_then(|s| s.strip_prefix('-'))
            .ok_or_else(invalid)?;
        let (ordinal, tag) = match suffix.as_bytes() {
            [b'M' | b'S', _, _, _, ..] => {
                // from_encoded and new permit only ASCII.
                let slot = u16::from_str_radix(&suffix[1..3], 36).map_err(|_| invalid())?;
                let tag = match (suffix.as_bytes()[0], slot) {
                    (b'M', 0) => ClientTag::Manual,
                    (b'S', 1..) => ClientTag::Strategy(slot),
                    _ => return Err(invalid()),
                };
                (
                    u64::from_str_radix(&suffix[3..], 36).map_err(|_| invalid())?,
                    tag,
                )
            }
            _ => (suffix.parse().map_err(|_| invalid())?, ClientTag::Decimal),
        };
        if Self::encode_in(namespace, ordinal, tag)? != *self {
            return Err(invalid());
        }
        Ok((ordinal, tag))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rv2_empty_namespace_is_legacy_decimal_only() {
        let historical = ClientOrderId::new("", 1).unwrap();
        assert_eq!(historical.as_str(), "-1");
        assert_eq!(historical.decode_in("").unwrap(), (1, ClientTag::Decimal));
        assert_eq!(
            ClientOrderId::encode_in("", 1, ClientTag::Decimal).unwrap(),
            historical
        );
        assert!(ClientOrderId::from_encoded("-01")
            .unwrap()
            .decode_in("")
            .is_err());
        for tag in [ClientTag::Manual, ClientTag::Strategy(7)] {
            assert!(ClientOrderId::encode_in("", 1, tag).is_err());
        }
        assert!(ClientOrderId::encode_in("", i64::MAX as u64, ClientTag::Decimal).is_err());
    }

    #[test]
    fn rv2_wire_examples_and_strict_width() {
        let ns = "lane-0123456789abcdefabcd";
        for (ordinal, tag, suffix) in [
            (42, ClientTag::Strategy(7), "S070000016"),
            (43, ClientTag::Manual, "M000000017"),
            (44, ClientTag::Decimal, "44"),
            (36u64.pow(7) - 1, ClientTag::Strategy(1295), "SZZZZZZZZZ"),
        ] {
            let id = ClientOrderId::encode_in(ns, ordinal, tag).unwrap();
            assert_eq!(id.as_str(), format!("{ns}-{suffix}"));
            assert_eq!(id.decode_in(ns).unwrap(), (ordinal, tag));
            assert!(id.decode_in("lane-0123456789abcdefabce").is_err());
        }
        for suffix in [
            "S07000001",
            "M010000017",
            "S000000016",
            "S07000000z",
            "0042",
            "-1",
        ] {
            let id = ClientOrderId::from_encoded(format!("{ns}-{suffix}")).unwrap();
            assert!(id.decode_in(ns).is_err());
        }
        for tag in [ClientTag::Strategy(0), ClientTag::Strategy(1296)] {
            assert!(ClientOrderId::encode_in(ns, 1, tag).is_err());
        }
        assert!(ClientOrderId::encode_in(ns, 36u64.pow(7), ClientTag::Manual).is_err());
        assert!(ClientOrderId::encode_in(&"x".repeat(32), 1, ClientTag::Manual).is_err());
        assert!(ClientOrderId::encode_in(&"x".repeat(32), 1, ClientTag::Decimal).is_ok());
        assert!(ClientOrderId::encode_in("x", i64::MAX as u64, ClientTag::Decimal).is_err());
    }
}
