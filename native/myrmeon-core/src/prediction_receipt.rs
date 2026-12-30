//! Exact economic projection of a finalized Polygon receipt. Chain observation,
//! canonicality and wallet authority stay with the native adapter.
use crate::error::{EconError, Result};
use crate::{Cash, Digest, Json};

pub const COLLATERAL: &str = "0xC011a7E12a19f7B1f670d46F03B03f3342E82DFB";

fn invalid_redemption(message: &str) -> EconError {
    EconError::InvalidInput(format!("Polymarket redemption: {message}"))
}

fn decimal_u128(value: &Json, key: &str) -> Result<u128> {
    value
        .str_field(key)?
        .parse()
        .map_err(|_| invalid_redemption("invalid integer amount"))
}

// The native observers emit fixed-width lowercase identities. In particular,
// a malformed payer must not be interpreted as a sponsor of the wallet.
fn canonical_identity(value: &str, digits: usize) -> bool {
    value.strip_prefix("0x").is_some_and(|raw| {
        raw.len() == digits
            && raw.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && raw.bytes().any(|b| b != b'0')
    })
}

/// Convert the adapter's six-decimal outcome and collateral amounts and the
/// wallet's gas in wei. Split gas at cumulative burn boundaries in receipt order.
pub fn project_fact(
    receipt: &Json,
    wallet: &str,
    ownership: &Json,
    amount_1e6: u128,
    reservation: Option<Digest>,
) -> Result<Json> {
    if receipt.str_field("status")? != "FINALIZED_REDEMPTION"
        || receipt.str_field("wallet")? != wallet
    {
        return Err(invalid_redemption(
            "expected finalized receipt for the selected wallet",
        ));
    }
    if receipt.str_field("fee_asset")? != "POL" || !receipt.str_field("tx")?.starts_with("0x") {
        return Err(invalid_redemption(
            "invalid receipt fee asset or transaction",
        ));
    }
    let payer = receipt.str_field("fee_payer")?;
    if !canonical_identity(payer, 40) || !canonical_identity(receipt.str_field("block_hash")?, 64) {
        return Err(invalid_redemption("invalid fee payer or finalized block"));
    }
    let gas = decimal_u128(receipt, "fee_wei")?;
    let fee_wei = if payer == wallet {
        gas
    } else {
        0
    };
    if amount_1e6 > i128::MAX as u128 {
        return Err(invalid_redemption("quantity outside ledger range"));
    }
    let outcomes = receipt.config_array("outcomes")?;
    let (rows, collateral) = if let Some(rows) = outcomes {
        let token = receipt.str_field("collateral_contract")?;
        let asset = if token.eq_ignore_ascii_case(COLLATERAL) {
            "pUSD"
        } else if token.eq_ignore_ascii_case("0x2791Bca1f2de4661ED88A30C99A7a9449Aa84174") {
            "USDCe"
        } else {
            return Err(invalid_redemption("unrecognized collateral asset"));
        };
        (rows.as_slice(), asset)
    } else {
        if !receipt
            .str_field("collateral_contract")?
            .eq_ignore_ascii_case(COLLATERAL)
        {
            return Err(invalid_redemption("unrecognized collateral asset"));
        }
        (std::slice::from_ref(receipt), "pUSD")
    };
    if fee_wei % 10_000_000_000 != 0 {
        return Err(invalid_redemption(
            "receipt fee is below the ledger currency granularity",
        ));
    }
    let decimal_cash = |amount: u128, factor: i128| {
        i128::try_from(amount)
            .ok()
            .and_then(|raw| raw.checked_mul(factor))
            .map(|raw| Json::str(Cash::from_raw(raw).to_canonical()))
            .ok_or_else(|| invalid_redemption("cash range"))
    };
    let planned = ownership
        .get("legs")
        .and_then(Json::as_array)
        .ok_or_else(|| invalid_redemption("missing ownership legs"))?;
    let mut total = 0u128;
    let mut credit = 0u128;
    let mut previous_fee = Cash::ZERO;
    let mut legs = Vec::new();
    for row in rows {
        let burned = decimal_u128(row, "burned_1e6")?;
        // CTF proves the debit and burn separately, even on the losing leg.
        // PositionManager uses one flat receipt without outcome rows.
        if outcomes.is_some() && decimal_u128(row, "wallet_debit_1e6")? != burned {
            return Err(invalid_redemption("wallet debit differs from the CTF burn"));
        }
        let received = decimal_u128(row, "received_1e6")?;
        credit = credit
            .checked_add(received)
            .ok_or_else(|| invalid_redemption("credit sum overflow"))?;
        if burned == 0 {
            if received != 0 {
                return Err(invalid_redemption("credit without a burn"));
            }
            continue;
        }
        let instrument = row.str_field("instrument")?;
        let leg = planned
            .iter()
            .find(|leg| leg.str_field("instrument").ok() == Some(instrument))
            .ok_or_else(|| {
                invalid_redemption("finalized burn outside the supplied ownership scope")
            })?;
        total = total
            .checked_add(burned)
            .ok_or_else(|| invalid_redemption("burn sum overflow"))?;
        if total > amount_1e6 {
            return Err(invalid_redemption(
                "finalized burn exceeds supplied ownership",
            ));
        }
        let fee_cash = Cash::from_raw(
            i128::try_from(fee_wei / 10_000_000_000)
                .map_err(|_| invalid_redemption("fee amount outside ledger range"))?,
        );
        let charged =
            crate::fixed::scale_ratio(fee_cash, total as i128, amount_1e6 as i128, false)?;
        legs.push(
            leg.clone()
                .set("burned_shares", decimal_cash(burned, 100)?)
                .set("received", decimal_cash(received, 100)?)
                .set("collateral_asset", Json::str(collateral))
                .set("fee_asset", Json::str("POL"))
                .set(
                    "fee",
                    Json::str(charged.checked_sub(previous_fee)?.to_canonical()),
                ),
        );
        previous_fee = charged;
    }
    if total == 0
        || total != amount_1e6
        || legs.len() != planned.len()
        || credit != decimal_u128(receipt, "received_1e6")?
    {
        return Err(invalid_redemption(
            "receipt does not cover the supplied ownership",
        ));
    }
    let fact = Json::object()
        .set("transaction_id", Json::str(&receipt.str_field("tx")?[2..]))
        .set("wallet", Json::str(wallet))
        .set("evidence", receipt.clone())
        .set("legs", Json::array(legs));
    Ok(if let Some(id) = reservation {
        fact.set("reservation", Json::str(id.hex()))
    } else {
        fact
    })
}

/// Older adapter facts can lack a receipt. When present it must reproduce every
/// economic leg. Ownership is still checked against the ledger and reservation.
pub(crate) fn verify_attached(fact: &Json) -> Result<()> {
    let Some(receipt) = fact.get("evidence") else {
        return Ok(());
    };
    let mismatch = || invalid_redemption("settlement disagrees with retained receipt");
    let mut total = 0u128;
    let mut planned = Vec::new();
    for leg in fact
        .get("legs")
        .and_then(Json::as_array)
        .ok_or_else(mismatch)?
    {
        let raw = Cash::parse(leg.str_field("burned_shares")?)?.raw();
        if raw <= 0 || raw % 100 != 0 {
            return Err(mismatch());
        }
        total = total
            .checked_add((raw / 100) as u128)
            .ok_or_else(mismatch)?;
        planned.push(
            Json::object()
                .set("instrument", Json::str(leg.str_field("instrument")?))
                .set("owners", leg.get("owners").ok_or_else(mismatch)?.clone()),
        );
    }
    let reservation = fact
        .get("reservation")
        .map(|v| Digest::parse_hex(v.as_str().ok_or_else(mismatch)?))
        .transpose()?;
    let plan = Json::object().set("legs", Json::array(planned));
    if project_fact(
        receipt,
        fact.str_field("wallet")?,
        &plan,
        total,
        reservation,
    )? != *fact
    {
        return Err(mismatch());
    }
    Ok(())
}
