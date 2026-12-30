use myrmeon_core::error::{EconError, Result};

fn atoms(raw: &str) -> Option<u64> {
    let (significand, exponent) = match raw.split_once(['e', 'E']) {
        Some((n, e)) => (n, e.parse::<i32>().ok()?),
        None => (raw, 0),
    };
    let (whole, fraction) = significand.split_once('.').unwrap_or((significand, ""));
    if whole.is_empty() || significand.ends_with('.') || !whole.bytes().chain(fraction.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let trimmed = digits.trim_end_matches('0');
    if trimmed.is_empty() {
        return Some(0);
    }
    let power = 8 + i64::from(exponent) + whole.len() as i64 - trimmed.len() as i64;
    let multiplier = 10u64.checked_pow(u32::try_from(power).ok()?)?;
    trimmed.parse::<u64>().ok()?.checked_mul(multiplier)
}

pub(crate) fn check(field: &str, raw: &str) -> Result<i64> {
    atoms(raw).and_then(|v| i64::try_from(v).ok()).ok_or_else(|| EconError::InvalidInput(
        format!("{field}={raw}: expected 0..92233720368.54775807 at 0.00000001 precision")
    ))
}

pub(crate) fn quantity(field: &str, raw: &str) -> Result<u64> {
    atoms(raw).ok_or_else(|| EconError::InvalidInput(
        format!("{field}={raw}: expected 0..184467440737.09551615 at 0.00000001 precision")
    ))
}

#[test]
fn exact_instrument_rules() {
    for s in ["1e-8", "0.0000000100", "100E-10"] {
        assert_eq!(check("tick", s).unwrap(), 1);
    }
    for s in ["1e-9", "1e-10", "1e-12", "0.000000011", "1e999999", "-1", "1.", "NaN"] {
        assert!(check("tick", s).unwrap_err().to_string().contains(&format!("tick={s}")));
    }
    assert_eq!(quantity("maxQty", "184467440737.095516150").unwrap(), u64::MAX);
    assert!(quantity("maxQty", "184467440737.09551616").is_err());
    assert_eq!(check("maxPrice", "92233720368.54775807").unwrap(), i64::MAX);
    assert!(check("maxPrice", "92233720368.54775808").is_err());
}
