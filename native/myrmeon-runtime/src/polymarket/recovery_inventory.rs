//! Joining a complete wallet page set with direct native order observations.
//! Never derive a client identity, settlement, cancellation or funding entry here.
use super::*;
use crate::account_watch::WalletTerms;
use crate::recovery::{NativeRecoveryReport, RecoveryOrderState, WalletOpenInventory};
use alloy_primitives::U256;

fn unverified() -> EconError {
    invalid("unverified wallet open order set")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Open {
    condition: String,
    token: String,
    kind: String,
    side: Side,
    price: Price,
    size: Cash,
    matched: Cash,
}

fn hash(value: &str) -> Result<&str> {
    if value.len() != 66
        || !value.starts_with("0x")
        || !value.as_bytes()[2..]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
        || value.as_bytes()[2..].iter().all(|&c| c == b'0')
    {
        return Err(unverified());
    }
    Ok(value)
}

// A wallet summary may omit signer metadata. Only an already bound
// native hash can use the summary to KEEP a debit. Explicit disagreement
// still fails, and this cannot witness ownership, a fill or a release.
pub(super) fn compatible_owner(row: &Json, funder: Address, owner: &str) -> bool {
    row.get("owner").is_none_or(|v| v.as_str() == Some(owner))
        && row.get("maker_address").is_none_or(|v|
            v.as_str().and_then(|s| s.parse::<Address>().ok()) == Some(funder))
}

fn read_row(row: &Json) -> Result<(String, Open)> {
    let id = hash(row.str_field("id")?)?;
    let condition = hash(row.str_field("market")?)?;
    let terms = WalletTerms::parse(row).ok_or_else(unverified)?;
    let token = &terms.token;
    if token.len() > 78
        || token.is_empty()
        || !token.bytes().all(|c| c.is_ascii_digit())
        || token.starts_with('0')
        || U256::from_str_radix(token, 10).is_err()
        || row.str_field("status")? != "LIVE"
    {
        return Err(unverified());
    }
    let matched = Cash::from(Qty::parse(row.str_field("size_matched")?)?);
    if matched.is_negative() || matched >= terms.size {
        return Err(unverified());
    }
    Ok((
        id.to_owned(),
        Open {
            condition: condition.into(),
            token: terms.token,
            kind: terms.kind,
            side: terms.side,
            price: terms.price,
            size: terms.size,
            matched,
        },
    ))
}

fn compare(
    rows: Vec<Json>,
    mut known: BTreeMap<String, Open>,
    reserved: &BTreeSet<String>,
) -> Result<WalletOpenInventory> {
    let open_count = rows.len();
    let mut observed = BTreeMap::new();
    for row in rows {
        let (id, terms) = read_row(&row)?;
        if observed.insert(id, terms).is_some() {
            return Err(unverified());
        }
    }
    let mut external = Vec::new();
    for (id, row) in observed {
        if let Some(local) = known.remove(&id) {
            if row != local {
                return Err(unverified());
            }
        } else {
            if reserved.contains(&id) {
                return Err(unverified());
            }
            external.push(
                Json::object()
                    .set("venue_order_id", Json::str(id))
                    .set("asset_id", Json::str(row.token))
                    .set("side", Json::str(row.side.as_str()))
                    .set(
                        "remaining_qty",
                        Json::str(row.size.checked_sub(row.matched)?.to_string()),
                    )
                    .set("classification", Json::str("EXTERNAL")),
            );
        }
    }
    if !known.is_empty() {
        return Err(unverified());
    }
    Ok(WalletOpenInventory::Observed {
        open_count,
        external,
    })
}

fn from_order(tracked: &Tracked, matched: Cash) -> Open {
    Open {
        condition: tracked.claim.condition.clone(),
        token: tracked.claim.asset_id.clone(),
        kind: tracked.terms.kind.as_str().into(),
        side: tracked.side,
        price: tracked.price,
        size: Cash::from(tracked.requested),
        matched,
    }
}

fn collect(
    client: &Client,
    report: &NativeRecoveryReport,
    verified: &BTreeMap<String, Tracked>,
    pending: &BTreeMap<String, (Tracked, Cash)>,
    retained_only: bool,
) -> Result<WalletOpenInventory> {
    let mut totals = BTreeMap::new();
    for trade in &report.evidence.trades {
        let amount = totals
            .entry(trade.client_order_id.as_str())
            .or_insert(Cash::ZERO);
        *amount = amount.checked_add(Cash::from(trade.qty))?;
    }
    let mut known = BTreeMap::new();
    let mut reserved = BTreeSet::new();
    for row in &report.orders {
        if let Some(id) = &row.venue_order_id {
            if !reserved.insert(id.clone()) {
                return Err(unverified());
            }
        }
        if !row.is_resolved() || row.state != RecoveryOrderState::Open {
            continue;
        }
        let tracked = verified.get(&row.client_order_id).ok_or_else(unverified)?;
        let id = row.venue_order_id.as_deref().ok_or_else(unverified)?;
        if id != format!("{:#x}", tracked.order) {
            return Err(unverified());
        }
        let matched = totals
            .get(row.client_order_id.as_str())
            .copied()
            .unwrap_or(Cash::ZERO);
        known.insert(id.to_owned(), from_order(tracked, matched));
    }
    read_wallet(client, known, &reserved, pending, retained_only)
}

// An order resolved by the monitor still needs a fresh wallet-wide comparison.
// Only the unchanged Service cut can use a successful observation.
pub(super) fn recheck(
    client: &Client,
    orders: Vec<(Tracked, Cash)>,
    pending: &BTreeMap<String, (Tracked, Cash)>,
    retained_only: bool,
) -> Result<()> {
    let mut known = BTreeMap::new();
    for (tracked, matched) in orders {
        if known
            .insert(
                format!("{:#x}", tracked.order),
                from_order(&tracked, matched),
            )
            .is_some()
        {
            return Err(unverified());
        }
    }
    match read_wallet(client, known, &BTreeSet::new(), pending, retained_only)? {
        WalletOpenInventory::Observed { external, .. } if external.is_empty() => Ok(()),
        _ => Err(unverified()),
    }
}

fn read_wallet(
    client: &Client,
    mut known: BTreeMap<String, Open>,
    reserved: &BTreeSet<String>,
    pending: &BTreeMap<String, (Tracked, Cash)>,
    retained_only: bool,
) -> Result<WalletOpenInventory> {
    if client.live {
        if eoa_address(&client.key) != client.wallet.signer
            || Wallet::bind(client.wallet.signer, client.wallet.funder)? != client.wallet
        {
            return Err(unverified());
        }
        Polygon::production(&client.rpc, &client.rpc_url)?.verify(client.wallet)?;
    }
    let rows = client
        .clob
        .open_orders_gated(
            now_ms()? / 1000,
            || client.rate_gate_remaining().is_none(),
            |limit| client.defer_clob_reads(limit),
        )
        .map_err(|_| unverified())?;
    if client.live {
        // User orders alone cannot exclude another signer on the wallet.
        // The broader response must contain every authenticated user row.
        let user = recovery_lookup::pages("/data/orders", |p| client.clob_optional(p))?;
        verify_scope(&rows, &user, client.wallet.funder, client.clob.owner())?;
    }
    // A held order may be absent or still LIVE. Neither observation
    // changes its Journal state. An active one must agree in every field.
    for row in &rows {
        let id = row.str_field("id")?;
        if let Some((tracked, matched)) = pending.get(id) {
            if retained_only {
                let (_, actual) = read_row(row)?;
                if !compatible_owner(row, client.wallet.funder, client.clob.owner())
                    || !tracked.terms.kind.rests()
                    || actual.matched < *matched || actual != from_order(tracked, actual.matched)
                    || match row.get("expiration") {
                        Some(v) => v.as_str().and_then(|s| s.parse::<u64>().ok()) != Some(tracked.terms.expiration_s),
                        None => tracked.terms.expiration_s != 0,
                    }
                    || known.insert(id.to_owned(), actual).is_some()
                {
                    return Err(unverified());
                }
                continue;
            }
            let (qty, status) = client.validate_order_state(tracked, row)?;
            if !tracked.terms.kind.rests() || status != OrderStatus::Open
                || Cash::from(qty) != *matched
                || known.insert(id.to_owned(), from_order(tracked, Cash::from(qty))).is_some()
            {
                return Err(unverified());
            }
        }
    }
    compare(rows, known, reserved)
}

fn verify_scope(rows: &[Json], user: &[Json], funder: Address, owner: &str) -> Result<()> {
    let mut wallet = BTreeMap::new();
    for row in rows {
        let (id, order) = read_row(row)?;
        let signer = row.get("owner").map(|_| row.str_field("owner")).transpose()?;
        if row.get("maker_address").is_some_and(|v|
            v.as_str().and_then(|s| s.parse::<Address>().ok()) != Some(funder))
            || wallet.insert(id, (order, signer, row.get("maker_address").is_some())).is_some()
        {
            return Err(unverified());
        }
    }
    for row in user {
        let (id, order) = read_row(row)?;
        // The authenticated user endpoint must independently supply the
        // missing identity, with the exact same native hash and open terms.
        let (observed, signer, _) = wallet.remove(&id).ok_or_else(unverified)?;
        if row.str_field("maker_address")?.parse::<Address>().ok() != Some(funder)
            || row.str_field("owner")? != owner || observed != order
            || signer.is_some_and(|s| s != owner)
        {
            return Err(unverified());
        }
    }
    if wallet.values().any(|(_, signer, funded)| !*funded || signer.is_none_or(|s| s == owner)) {
        return Err(unverified());
    }
    Ok(())
}

pub(super) fn observe(
    client: &Client,
    report: &mut NativeRecoveryReport,
    verified: &BTreeMap<String, Tracked>,
    pending: &BTreeMap<String, (Tracked, Cash)>,
    retained_only: bool,
) {
    // Still read the wallet when a recorded order is absent. A competing or
    // missing hash prevents attribution, even if the wallet itself responded.
    let result = collect(client, report, verified, pending, retained_only)
        .ok()
        .filter(|_| report.orders.iter().all(|row|
            row.is_resolved() || (row.state == RecoveryOrderState::Unknown && row.venue_order_id.is_some())))
        .unwrap_or(WalletOpenInventory::Unverified);
    match &result {
        WalletOpenInventory::Unverified => report
            .issues
            .push("WALLET_OPEN_INVENTORY_UNVERIFIED".into()),
        WalletOpenInventory::Observed { external, .. } if !external.is_empty() => report
            .issues
            .push("EXTERNAL_WALLET_ORDER_UNRESOLVED".into()),
        _ => {}
    }
    report.wallet_open_inventory = Some(result);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(n: u64) -> Json {
        Json::object()
            .set("id", Json::str(format!("0x{n:064x}")))
            .set("market", Json::str(format!("0x{:064x}", 24)))
            .set(
                "asset_id",
                Json::str(
                    "452312848583266388373324160190187140051835877600158453279131187530910662656",
                ),
            )
            .set("status", Json::str("LIVE"))
            .set("order_type", Json::str("GTC"))
            .set("side", Json::str("BUY"))
            .set("price", Json::str("0.5"))
            .set("original_size", Json::str("10"))
            .set("size_matched", Json::str("4"))
    }

    #[test]
    fn wallet_inventory_user_and_wallet_views_must_agree_for_same_signer() {
        let maker = Address::from([7; 20]);
        let own = row(1).set("owner", Json::str(OWNER))
            .set("maker_address", Json::str(format!("{maker:#x}")));
        let other = row(2).set("owner", Json::str("other"))
            .set("maker_address", Json::str(format!("{maker:#x}")));
        let user = std::slice::from_ref(&own);
        let wallet = [own.clone(), other];
        verify_scope(&wallet, user, maker, OWNER).unwrap();
        verify_scope(&[row(1)], user, maker, OWNER).unwrap();
        assert!(verify_scope(&[row(1)], &[], maker, OWNER).is_err());
        assert!(verify_scope(&[row(1).set("owner", Json::str("wrong"))], user, maker, OWNER).is_err());
        assert!(verify_scope(&wallet, &[], maker, OWNER).is_err());
        assert!(verify_scope(&[], user, maker, OWNER).is_err());
        assert!(verify_scope(&wallet, user, Address::from([8; 20]), OWNER).is_err());
        assert!(verify_scope(&wallet, &[own.clone().set("size_matched", Json::str("3"))], maker, OWNER).is_err());
    }

    #[test]
    fn wallet_inventory_keeps_unregistered_and_same_terms_external() {
        let local = row(1);
        let known = BTreeMap::from([read_row(&local).unwrap()]);
        let other = row(3)
            .set("asset_id", Json::str("100"))
            .set("side", Json::str("SELL"))
            .set("order_type", Json::str("GTD"))
            .set("size_matched", Json::str("0.123456"));
        let result = compare(vec![other, row(2), local], known, &BTreeSet::new()).unwrap();
        let WalletOpenInventory::Observed {
            open_count,
            external,
        } = result
        else {
            panic!()
        };
        assert_eq!(open_count, 3);
        assert_eq!(external.len(), 2);
        assert_eq!(
            external[0].str_field("venue_order_id"),
            row(2).str_field("id")
        );
        assert_eq!(external[0].str_field("remaining_qty"), Ok("6"));
        assert_eq!(external[1].str_field("asset_id"), Ok("100"));
        assert_eq!(external[1].str_field("remaining_qty"), Ok("9.876544"));
        assert!(external
            .iter()
            .all(|v| v.str_field("classification") == Ok("EXTERNAL")
                && v.get("strategy").is_none()
                && v.get("client_order_id").is_none()));
    }

    #[test]
    fn wallet_inventory_refuses_inconsistent_or_partial_sets() {
        let local = row(1);
        let known = BTreeMap::from([read_row(&local).unwrap()]);
        let check = |rows| compare(rows, known.clone(), &BTreeSet::new()).is_err();
        assert!(check(vec![]));
        assert!(check(vec![row(2)]));
        assert!(check(vec![row(1), row(1)]));
        assert!(check(vec![
            row(1),
            row(2),
            row(2).set("asset_id", Json::str("42"))
        ]));
        let conflict = BTreeSet::from([local.str_field("id").unwrap().to_owned()]);
        assert!(compare(vec![local], BTreeMap::new(), &conflict).is_err());
        for (key, value) in [
            ("asset_id", "44"),
            ("side", "SELL"),
            ("order_type", "GTD"),
            ("original_size", "11"),
            ("size_matched", "4.01"),
            ("price", "0.49"),
        ] {
            assert!(check(vec![row(1).set(key, Json::str(value))]), "{key}");
        }
        assert!(check(vec![
            row(1).set("market", Json::str(format!("0x{:064x}", 25)))
        ]));
        for (key, value) in [
            ("id", ""),
            ("market", "invalid"),
            ("asset_id", "01"),
            ("asset_id", "0"),
            ("asset_id", "-1"),
            ("status", "CANCELED"),
            ("side", "BID"),
            ("original_size", "0"),
            ("price", "1"),
            ("price", "0"),
            ("size_matched", "-1"),
            ("size_matched", "10"),
            ("size_matched", "11"),
            ("order_type", "IOC"),
        ] {
            assert!(
                check(vec![row(1), row(2).set(key, Json::str(value))]),
                "{key} {value}"
            );
        }
        assert!(check(vec![
            row(1),
            row(2).set("asset_id", Json::str("9".repeat(78)))
        ]));
    }
}
