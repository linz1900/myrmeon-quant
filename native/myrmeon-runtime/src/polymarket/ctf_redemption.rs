//! Verify Polygon CTF redemption as a continuous chain of wallet custody,
//! CTF burns, and the collateral that actually reaches that wallet.
use super::receipt::{decode, field, hash, number, NativeLog};
use super::{invalid, route, MarketVersion, OutcomeAsset};
use alloy_primitives::{address, keccak256, Address, B256, U256};
use alloy_sol_types::{sol, SolEvent};
use myrmeon_core::{error::Result, json::Json};

pub(super) const USDCE: Address = address!("2791bca1f2de4661ed88a30c99a7a9449aa84174");
pub(super) const WRAPPED_NEG_RISK: Address = address!("3a3bd7bb9528e159577f7c2e685cc81a765002e2");
const LEGACY_NEG_RISK: Address = address!("d91e80cf2e7be2e162c6513ced06f1dd0da35296");

mod ctf {
    use alloy_sol_types::sol;
    sol! {
        event PayoutRedemption(address indexed redeemer, address indexed collateralToken,
            bytes32 indexed parentCollectionId, bytes32 conditionId, uint256[] indexSets, uint256 payout);
    }
}
mod negative_risk {
    use alloy_sol_types::sol;
    sol! {
        event PayoutRedemption(address indexed redeemer, bytes32 indexed conditionId,
            uint256[] amounts, uint256 payout);
    }
}
sol! {
    event Transfer(address indexed from, address indexed to, uint256 value);
    event TransferSingle(address indexed operator, address indexed from, address indexed to,
        uint256 id, uint256 value);
    event TransferBatch(address indexed operator, address indexed from, address indexed to,
        uint256[] ids, uint256[] values);
    event Wrapped(address indexed caller, address indexed asset, address indexed to, uint256 amount);
}

type Pair = [U256; 2];

fn addresses(asset: &OutcomeAsset) -> Result<(Address, Address, Address)> {
    let route = asset.route()?;
    Ok((
        route
            .ledger
            .parse()
            .map_err(|_| invalid("invalid CTF ledger"))?,
        route
            .position_operations
            .parse()
            .map_err(|_| invalid("invalid CTF adapter"))?,
        route::COLLATERAL
            .parse()
            .map_err(|_| invalid("invalid pUSD collateral"))?,
    ))
}

pub(super) fn binary(outcomes: &[OutcomeAsset]) -> Result<[&OutcomeAsset; 2]> {
    let [first, second] = outcomes else {
        return Err(invalid("CTF redemption requires two registered outcomes"));
    };
    if first.version != MarketVersion::Ctf
        || second.version != MarketVersion::Ctf
        || first.outcome_count != 2
        || second.outcome_count != 2
        || first.condition != second.condition
        || first.market_id != second.market_id
        || first.negative_risk.is_none()
        || first.negative_risk != second.negative_risk
        || first.asset_id == second.asset_id
        || first.instrument == second.instrument
    {
        return Err(invalid(
            "CTF redemption assets must be one registered binary condition",
        ));
    }
    match (first.outcome_index, second.outcome_index) {
        (0, 1) => Ok([first, second]),
        (1, 0) => Ok([second, first]),
        _ => Err(invalid("invalid CTF outcome indices")),
    }
}

fn unsigned(text: &str) -> Result<U256> {
    if text.is_empty() || !text.bytes().all(|digit| digit.is_ascii_digit()) {
        return Err(invalid("invalid decimal CTF receipt amount"));
    }
    U256::from_str_radix(text, 10).map_err(|_| invalid("CTF receipt amount overflow"))
}

fn pair_field<'a>(witness: &'a Json, key: &str) -> Result<[&'a str; 2]> {
    let rows = field(witness, key)?
        .as_array()
        .ok_or_else(|| invalid(key))?;
    let [left, right] = rows.as_slice() else {
        return Err(invalid(key));
    };
    Ok([
        left.as_str().ok_or_else(|| invalid(key))?,
        right.as_str().ok_or_else(|| invalid(key))?,
    ])
}

pub(super) fn position_id(collateral: Address, collection: B256) -> U256 {
    let mut packed = [0; 52];
    packed[..20].copy_from_slice(collateral.as_slice());
    packed[20..].copy_from_slice(collection.as_slice());
    U256::from_be_bytes(keccak256(packed).0)
}

// Both the read-only resolution and the final receipt use collection order
// by outcome index. The CTF position depends on its backing collateral.
pub(super) fn checked_positions(
    [first, second]: [&OutcomeAsset; 2],
    collections: [B256; 2],
) -> Result<[U256; 2]> {
    let backing = if first.negative_risk == Some(true) { WRAPPED_NEG_RISK } else { USDCE };
    let ids = collections.map(|id| position_id(backing, id));
    if collections.contains(&B256::ZERO)
        || ids != [unsigned(&first.asset_id)?, unsigned(&second.asset_id)?]
    {
        return Err(invalid(
            "canonical CTF collection IDs do not match registered outcome tokens",
        ));
    }
    Ok(ids)
}

fn payouts(witness: &Json, burned: Pair) -> Result<Pair> {
    let [left, right] = pair_field(witness, "payout_numerators")?;
    let weights = [unsigned(left)?, unsigned(right)?];
    let denominator = unsigned(witness.str_field("payout_denominator")?)?;
    if denominator.is_zero() || weights[0].checked_add(weights[1]) != Some(denominator) {
        return Err(invalid("invalid binary CTF payout vector"));
    }
    let shares = |i: usize| {
        burned[i]
            .checked_mul(weights[i])
            .map(|n| n / denominator)
            .ok_or_else(|| invalid("CTF payout multiplication overflow"))
    };
    Ok([shares(0)?, shares(1)?])
}

fn exact<T>(slot: &mut Option<T>, value: T) -> Result<()> {
    if slot.replace(value).is_some() {
        return Err(invalid(
            "multiple CTF redemption events would make wallet attribution ambiguous",
        ));
    }
    Ok(())
}

fn token_moves(logs: &[NativeLog], token: Address) -> Result<Vec<(u64, Transfer)>> {
    logs.iter()
        .filter(|log| log.emitter == token && log.topics.first() == Some(&Transfer::SIGNATURE_HASH))
        .map(|log| Ok((log.index, decode::<Transfer>(&log.topics, &log.data)?)))
        .collect()
}

fn matching_transfer(
    moves: &[(u64, Transfer)],
    from: Address,
    to: Address,
    before: u64,
    after: Option<u64>,
    amount: U256,
) -> Result<Option<u64>> {
    let mut found = None;
    for (index, event) in moves
        .iter()
        .filter(|(_, event)| event.from == from && event.to == to)
    {
        if *index >= before || after.is_some_and(|lower| *index <= lower) || event.value != amount {
            return Err(invalid(
                "CTF redemption collateral transfer differs from its payout or log sequence",
            ));
        }
        exact(&mut found, *index)?;
    }
    if found.is_none() && !amount.is_zero() {
        return Err(invalid(
            "missing attributed CTF redemption collateral transfer",
        ));
    }
    Ok(found)
}

struct PositionProof {
    burned: Pair,
    wallet_debit: Pair,
    wallet_transfer: Option<u64>,
}

fn position_movements(
    logs: &[NativeLog],
    ledger: Address,
    ids: Pair,
    wallet: Address,
    adapter: Option<Address>,
    holder: Address,
    payout_log: u64,
) -> Result<PositionProof> {
    let mut incoming = None;
    let mut bridge = None;
    let mut burns = [None, None];
    let touches_path =
        |owner: Address| owner == wallet || owner == holder || Some(owner) == adapter;
    for log in logs.iter().filter(|log| log.emitter == ledger) {
        match log.topics.first() {
            Some(topic) if *topic == TransferSingle::SIGNATURE_HASH => {
                let entry = decode::<TransferSingle>(&log.topics, &log.data)?;
                let Some(side) = ids.iter().position(|id| *id == entry.id) else {
                    continue;
                };
                if !touches_path(entry.from) && !touches_path(entry.to) {
                    continue;
                }
                if entry.operator != holder
                    || entry.from != holder
                    || entry.to != Address::ZERO
                    || log.index >= payout_log
                    || entry.value.is_zero()
                {
                    return Err(invalid(
                        "unrelated CTF single-token movement on the redemption path",
                    ));
                }
                exact(&mut burns[side], (log.index, entry.value))?;
            }
            Some(topic) if *topic == TransferBatch::SIGNATURE_HASH => {
                let entry = decode::<TransferBatch>(&log.topics, &log.data)?;
                if !entry.ids.iter().any(|id| ids.contains(id))
                    || (!touches_path(entry.from) && !touches_path(entry.to))
                {
                    continue;
                }
                let amounts: Pair = entry
                    .values
                    .try_into()
                    .map_err(|_| invalid("invalid CTF batch amounts"))?;
                if entry.ids.as_slice() != ids || log.index >= payout_log {
                    return Err(invalid("unrelated CTF batch on the redemption path"));
                }
                if entry.from == wallet && Some(entry.to) == adapter && entry.operator == entry.to {
                    exact(&mut incoming, (log.index, amounts))?;
                } else if Some(entry.from) == adapter
                    && Some(holder) != adapter
                    && entry.to == holder
                    && entry.operator == holder
                {
                    exact(&mut bridge, (log.index, amounts))?;
                } else {
                    return Err(invalid(
                        "unrelated CTF batch movement for the funded wallet or adapter",
                    ));
                }
            }
            _ => (),
        }
    }
    let burned = burns.map(|entry| entry.map_or(U256::ZERO, |(_, amount)| amount));
    if let Some(adapter) = adapter {
        let (from_wallet, wallet_debit) =
            incoming.ok_or_else(|| invalid("missing wallet transfer to the pinned CTF adapter"))?;
        let to_holder = if adapter == holder {
            from_wallet
        } else {
            let (index, amounts) = bridge.ok_or_else(|| {
                invalid("missing transfer to pinned legacy negative-risk adapter")
            })?;
            if index <= from_wallet || amounts != wallet_debit {
                return Err(invalid(
                    "legacy negative-risk second transfer disagrees with wallet debit",
                ));
            }
            index
        };
        if wallet_debit != burned || burns.iter().flatten().any(|(index, _)| *index <= to_holder) {
            return Err(invalid("CTF burns do not match wallet debits"));
        }
        Ok(PositionProof {
            burned,
            wallet_debit,
            wallet_transfer: Some(from_wallet),
        })
    } else {
        Ok(PositionProof {
            burned,
            wallet_debit: burned,
            wallet_transfer: None,
        })
    }
}

/// The trusted caller supplies Polygon RPC evidence and a payout-vector read at the
/// receipt's canonical block hash. No signatures or transaction receipts are created here.
pub(super) fn observe_ctf_redemption(
    outcomes: &[OutcomeAsset],
    wallet: Address,
    tx: B256,
    witness: &Json,
) -> Result<Json> {
    let [first, second] = binary(outcomes)?;
    let condition: B256 = first
        .condition
        .parse()
        .map_err(|_| invalid("invalid CTF condition"))?;
    if wallet == Address::ZERO || tx == B256::ZERO || condition == B256::ZERO {
        return Err(invalid("invalid CTF redemption identity"));
    }
    let (ledger, adapter, collateral) = addresses(first)?;
    if [ledger, adapter, collateral, LEGACY_NEG_RISK].contains(&wallet) {
        return Err(invalid("CTF protocol contract cannot be the funded wallet"));
    }
    let neg_risk = first.negative_risk == Some(true);
    let backing = if neg_risk { WRAPPED_NEG_RISK } else { USDCE };
    let receipt = field(witness, "receipt")?;
    let canonical = field(witness, "block")?;
    let finalized = field(witness, "finalized")?;
    let block = hash(receipt, "blockHash")?;
    let height = number(receipt, "blockNumber")?;
    let final_height = number(finalized, "number")?;
    let finalized_hash = hash(finalized, "hash")?;
    let result = Json::object()
        .set("tx", Json::str(format!("{tx:#x}")))
        .set("wallet", Json::str(format!("{wallet:#x}")))
        .set("condition_id", Json::str(format!("{condition:#x}")));
    if number(witness, "chain_id")? != route::CHAIN
        || hash(receipt, "transactionHash")? != tx
        || block == B256::ZERO
        || finalized_hash == B256::ZERO
    {
        return Err(invalid("wrong or unknown CTF chain identity"));
    }
    if number(canonical, "number")? != height
        || hash(canonical, "hash")? != block
        || (height == final_height && finalized_hash != block)
    {
        return Ok(result.set("status", Json::str("NONCANONICAL")));
    }
    if final_height < height {
        return Ok(result.set("status", Json::str("AWAITING_FINALITY")));
    }
    let payer: Address = receipt
        .str_field("from")?
        .parse()
        .map_err(|_| invalid("receipt fee payer"))?;
    if payer == Address::ZERO {
        return Err(invalid("invalid Polygon transaction fee payer"));
    }
    let gas =
        U256::from(number(receipt, "gasUsed")?) * U256::from(number(receipt, "effectiveGasPrice")?);
    let result = result
        .set("block_hash", Json::str(format!("{block:#x}")))
        .set("fee_asset", Json::str("POL"))
        .set("fee_payer", Json::str(format!("{payer:#x}")))
        .set("fee_wei", Json::str(gas.to_string()));
    match number(receipt, "status")? {
        0 => return Ok(result.set("status", Json::str("TRANSACTION_REVERTED"))),
        1 => (),
        _ => return Err(invalid("unknown Polygon transaction status")),
    }
    let raw = field(receipt, "logs")?
        .as_array()
        .ok_or_else(|| invalid("missing CTF receipt logs"))?;
    let mut logs = raw
        .iter()
        .map(|row| NativeLog::parse(row, tx, block, height))
        .collect::<Result<Vec<_>>>()?;
    logs.sort_unstable_by_key(|log| log.index);
    if logs.windows(2).any(|pair| pair[0].index == pair[1].index) {
        return Err(invalid("duplicate CTF receipt log index"));
    }
    let wrapped_holder = if neg_risk { LEGACY_NEG_RISK } else { adapter };
    let mut redemption = None;
    for log in logs.iter().filter(|log| {
        log.emitter == ledger && log.topics.first() == Some(&ctf::PayoutRedemption::SIGNATURE_HASH)
    }) {
        let event = decode::<ctf::PayoutRedemption>(&log.topics, &log.data)?;
        if event.redeemer != wrapped_holder && (neg_risk || event.redeemer != wallet) {
            continue;
        }
        if event.conditionId == condition {
            exact(&mut redemption, (log.index, event))?;
        }
    }
    let Some((index, event)) = redemption else {
        return Ok(result.set("status", Json::str("NO_REDEMPTION")));
    };
    if event.parentCollectionId != B256::ZERO || event.collateralToken != backing {
        return Err(invalid(
            "CTF payout uses the wrong position collection or collateral",
        ));
    }
    let wrapped = event.redeemer != wallet;
    let subset: Vec<u64> = event
        .indexSets
        .iter()
        .map(|index| {
            if *index == U256::ONE {
                Ok(1)
            } else if *index == U256::from(2) {
                Ok(2)
            } else {
                Err(invalid("unsupported CTF redemption index set"))
            }
        })
        .collect::<Result<_>>()?;
    if (wrapped && subset != [1, 2])
        || (!wrapped && !matches!(subset.as_slice(), [1] | [2] | [1, 2] | [2, 1]))
    {
        return Err(invalid(
            "CTF redemption index sets are empty, duplicated, or outside the route",
        ));
    }
    let [left, right] = pair_field(witness, "collection_ids")?;
    let collections = [
        left.parse::<B256>()
            .map_err(|_| invalid("invalid collection ID"))?,
        right
            .parse()
            .map_err(|_| invalid("invalid collection ID"))?,
    ];
    let ids = checked_positions([first, second], collections)?;
    let proof = position_movements(
        &logs,
        ledger,
        ids,
        wallet,
        wrapped.then_some(adapter),
        event.redeemer,
        index,
    )?;
    if proof
        .burned
        .iter()
        .enumerate()
        .any(|(i, amount)| !amount.is_zero() && !subset.contains(&(i as u64 + 1)))
    {
        return Err(invalid(
            "burned position lies outside the signed redemption index sets",
        ));
    }
    let received = payouts(witness, proof.burned)?;
    if received[0].checked_add(received[1]) != Some(event.payout) {
        return Err(invalid(
            "per-outcome CTF payout differs from the on-chain payout",
        ));
    }
    let usdce = token_moves(&logs, USDCE)?;
    let pusd = token_moves(&logs, collateral)?;
    let label = if wrapped {
        verify_wrapped_credit(
            &logs,
            &usdce,
            &pusd,
            collateral,
            ledger,
            adapter,
            wallet,
            condition,
            neg_risk,
            proof.wallet_transfer,
            index,
            proof.burned,
            event.payout,
        )?;
        if neg_risk {
            "CTF_NEG_RISK_PUSD"
        } else {
            "CTF_ADAPTER_PUSD"
        }
    } else {
        let credit = matching_transfer(&usdce, ledger, wallet, index, None, event.payout)?;
        if usdce.iter().any(|(log, transfer)| {
            (transfer.to == wallet || transfer.from == wallet) && Some(*log) != credit
        }) {
            return Err(invalid(
                "unrelated USDC.e wallet transfer in direct CTF redemption",
            ));
        }
        "CTF_DIRECT_USDCE"
    };
    let rows = [first, second]
        .into_iter()
        .enumerate()
        .map(|(i, asset)| {
            Json::object()
                .set("asset_id", Json::str(&asset.asset_id))
                .set("instrument", Json::str(asset.instrument.as_str()))
                .set("outcome_index", Json::int(i as i64))
                .set("outcome", Json::str(&asset.outcome))
                .set(
                    "wallet_debit_1e6",
                    Json::str(proof.wallet_debit[i].to_string()),
                )
                .set("burned_1e6", Json::str(proof.burned[i].to_string()))
                .set("received_1e6", Json::str(received[i].to_string()))
        })
        .collect();
    Ok(result
        .set(
            "status",
            Json::str(if proof.burned == [U256::ZERO; 2] {
                "NO_REDEMPTION"
            } else {
                "FINALIZED_REDEMPTION"
            }),
        )
        .set("redemption_route", Json::str(label))
        .set("log_index", Json::str(index.to_string()))
        .set("received_1e6", Json::str(event.payout.to_string()))
        .set(
            "collateral_contract",
            Json::str(format!("{:#x}", if wrapped { collateral } else { USDCE })),
        )
        .set("outcomes", Json::array(rows)))
}

#[allow(clippy::too_many_arguments)]
fn verify_wrapped_credit(
    logs: &[NativeLog],
    usdce: &[(u64, Transfer)],
    pusd: &[(u64, Transfer)],
    collateral: Address,
    ledger: Address,
    adapter: Address,
    wallet: Address,
    condition: B256,
    neg_risk: bool,
    wallet_transfer: Option<u64>,
    payout_log: u64,
    burned: Pair,
    amount: U256,
) -> Result<()> {
    let after = if neg_risk {
        let wcol = token_moves(logs, WRAPPED_NEG_RISK)?;
        matching_transfer(
            &wcol,
            ledger,
            LEGACY_NEG_RISK,
            payout_log,
            wallet_transfer,
            amount,
        )?;
        let mut observed = None;
        for log in logs.iter().filter(|log| {
            log.emitter == LEGACY_NEG_RISK
                && log.topics.first() == Some(&negative_risk::PayoutRedemption::SIGNATURE_HASH)
        }) {
            let event = decode::<negative_risk::PayoutRedemption>(&log.topics, &log.data)?;
            if event.redeemer != adapter || event.conditionId != condition {
                continue;
            }
            if event.amounts.as_slice() != burned
                || event.payout != amount
                || log.index <= payout_log
            {
                return Err(invalid(
                    "legacy negative-risk payout differs from CTF burns and transfers",
                ));
            }
            exact(&mut observed, log.index)?;
        }
        let legacy_event =
            observed.ok_or_else(|| invalid("missing legacy negative-risk payout proof"))?;
        let unwrap = matching_transfer(
            &wcol,
            LEGACY_NEG_RISK,
            Address::ZERO,
            legacy_event,
            Some(payout_log),
            amount,
        )?;
        matching_transfer(
            usdce,
            WRAPPED_NEG_RISK,
            adapter,
            legacy_event,
            unwrap.or(Some(payout_log)),
            amount,
        )?;
        legacy_event
    } else {
        matching_transfer(usdce, ledger, adapter, payout_log, wallet_transfer, amount)?;
        payout_log
    };
    let mut wrap = None;
    for log in logs.iter().filter(|log| {
        log.emitter == collateral && log.topics.first() == Some(&Wrapped::SIGNATURE_HASH)
    }) {
        let event = decode::<Wrapped>(&log.topics, &log.data)?;
        if event.to != wallet {
            continue;
        }
        if event.caller != adapter
            || event.asset != USDCE
            || event.amount != amount
            || log.index <= after
        {
            return Err(invalid("pUSD wrap is unrelated to the scoped CTF payout"));
        }
        exact(&mut wrap, log.index)?;
    }
    let wrap = wrap.ok_or_else(|| invalid("missing pUSD wrap for CTF redemption"))?;
    let paid = matching_transfer(usdce, adapter, collateral, wrap, Some(after), amount)?;
    let credited = matching_transfer(
        pusd,
        Address::ZERO,
        wallet,
        wrap,
        paid.or(Some(after)),
        amount,
    )?;
    if pusd.iter().any(|(log, transfer)| {
        (transfer.to == wallet || transfer.from == wallet) && Some(*log) != credited
    }) || usdce
        .iter()
        .any(|(_, transfer)| transfer.to == wallet || transfer.from == wallet)
    {
        return Err(invalid(
            "unrelated collateral movement for the scoped redemption wallet",
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use alloy_primitives::{hex, LogData};
    use myrmeon_core::ids::InstrumentId;

    const WALLET: Address = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    const RELAYER: Address = address!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    const BLOCK: B256 = B256::repeat_byte(1);
    const TX: B256 = B256::repeat_byte(2);
    const CONDITION: B256 = B256::repeat_byte(3);
    const COLLECTIONS: [B256; 2] = [B256::repeat_byte(4), B256::repeat_byte(5)];

    fn assets(neg_risk: bool) -> [OutcomeAsset; 2] {
        let backing = if neg_risk { WRAPPED_NEG_RISK } else { USDCE };
        std::array::from_fn(|i| OutcomeAsset {
            market_id: "1".into(),
            condition: format!("{CONDITION:#x}"),
            asset_id: position_id(backing, COLLECTIONS[i]).to_string(),
            instrument: InstrumentId::new(&format!("ctf-side-{i}")).unwrap(),
            outcome: ["Yes", "No"][i].into(),
            outcome_index: i,
            outcome_count: 2,
            version: MarketVersion::Ctf,
            negative_risk: Some(neg_risk),
        })
    }

    fn log(index: u64, emitter: Address, event: impl SolEvent) -> Json {
        let encoded: LogData = event.encode_log_data();
        Json::object()
            .set("transactionHash", Json::str(format!("{TX:#x}")))
            .set("blockHash", Json::str(format!("{BLOCK:#x}")))
            .set("blockNumber", Json::str("0x10"))
            .set("logIndex", Json::str(format!("0x{index:x}")))
            .set("address", Json::str(format!("{emitter:#x}")))
            .set("removed", Json::Bool(false))
            .set(
                "topics",
                Json::array(
                    encoded
                        .topics()
                        .iter()
                        .map(|topic| Json::str(format!("{topic:#x}")))
                        .collect(),
                ),
            )
            .set(
                "data",
                Json::str(format!("0x{}", hex::encode(&encoded.data))),
            )
    }

    fn witness(logs: Vec<Json>, weights: [u64; 2]) -> Json {
        let block = Json::object()
            .set("hash", Json::str(format!("{BLOCK:#x}")))
            .set("number", Json::str("0x10"));
        Json::object()
            .set("chain_id", Json::str("0x89"))
            .set("block", block.clone())
            .set("finalized", block)
            .set(
                "receipt",
                Json::object()
                    .set("transactionHash", Json::str(format!("{TX:#x}")))
                    .set("blockHash", Json::str(format!("{BLOCK:#x}")))
                    .set("blockNumber", Json::str("0x10"))
                    .set("status", Json::str("0x1"))
                    .set("from", Json::str(format!("{RELAYER:#x}")))
                    .set("gasUsed", Json::str("0x12"))
                    .set("effectiveGasPrice", Json::str("0x5"))
                    .set("logs", Json::array(logs)),
            )
            .set(
                "payout_denominator",
                Json::str((weights[0] + weights[1]).to_string()),
            )
            .set(
                "payout_numerators",
                Json::array(
                    weights
                        .into_iter()
                        .map(|weight| Json::str(weight.to_string()))
                        .collect(),
                ),
            )
            .set(
                "collection_ids",
                Json::array(
                    COLLECTIONS
                        .into_iter()
                        .map(|id| Json::str(format!("{id:#x}")))
                        .collect(),
                ),
            )
    }

    fn adapter_logs(negative: bool, sizes: [u64; 2], credit: u64) -> Vec<Json> {
        let assets = assets(negative);
        let (ledger, adapter, collateral) = addresses(&assets[0]).unwrap();
        let backing = if negative { WRAPPED_NEG_RISK } else { USDCE };
        let holder = if negative { LEGACY_NEG_RISK } else { adapter };
        let ids = COLLECTIONS.map(|id| position_id(backing, id));
        let sizes = sizes.map(U256::from);
        let credit = U256::from(credit);
        let mut logs = vec![log(
            0,
            ledger,
            TransferBatch {
                operator: adapter,
                from: WALLET,
                to: adapter,
                ids: ids.to_vec(),
                values: sizes.to_vec(),
            },
        )];
        if negative {
            logs.push(log(
                1,
                ledger,
                TransferBatch {
                    operator: holder,
                    from: adapter,
                    to: holder,
                    ids: ids.to_vec(),
                    values: sizes.to_vec(),
                },
            ));
        }
        for (i, value) in sizes
            .into_iter()
            .enumerate()
            .filter(|(_, amount)| !amount.is_zero())
        {
            logs.push(log(
                2 + i as u64,
                ledger,
                TransferSingle {
                    operator: holder,
                    from: holder,
                    to: Address::ZERO,
                    id: ids[i],
                    value,
                },
            ));
        }
        if !credit.is_zero() {
            logs.push(log(
                4,
                backing,
                Transfer {
                    from: ledger,
                    to: holder,
                    value: credit,
                },
            ));
        }
        logs.push(log(
            5,
            ledger,
            ctf::PayoutRedemption {
                redeemer: holder,
                collateralToken: backing,
                parentCollectionId: B256::ZERO,
                conditionId: CONDITION,
                indexSets: vec![U256::ONE, U256::from(2)],
                payout: credit,
            },
        ));
        if negative {
            if !credit.is_zero() {
                logs.push(log(
                    6,
                    backing,
                    Transfer {
                        from: holder,
                        to: Address::ZERO,
                        value: credit,
                    },
                ));
                logs.push(log(
                    7,
                    USDCE,
                    Transfer {
                        from: backing,
                        to: adapter,
                        value: credit,
                    },
                ));
            }
            logs.push(log(
                8,
                LEGACY_NEG_RISK,
                negative_risk::PayoutRedemption {
                    redeemer: adapter,
                    conditionId: CONDITION,
                    amounts: sizes.to_vec(),
                    payout: credit,
                },
            ));
        }
        logs.extend([
            log(
                9,
                USDCE,
                Transfer {
                    from: adapter,
                    to: collateral,
                    value: credit,
                },
            ),
            log(
                10,
                collateral,
                Transfer {
                    from: Address::ZERO,
                    to: WALLET,
                    value: credit,
                },
            ),
            log(
                11,
                collateral,
                Wrapped {
                    caller: adapter,
                    asset: USDCE,
                    to: WALLET,
                    amount: credit,
                },
            ),
        ]);
        logs
    }

    // Emulate reads only. Every contract query must target the same canonical
    // block as the observation. Resolution precedes the observed transaction.
    fn read(source: &Json, method: &str, params: Vec<Json>) -> Result<Json> {
        use crate::polymarket::positions::{
            balanceOfCall, getCollectionIdCall, payoutDenominatorCall, payoutNumeratorsCall,
        };
        use alloy_sol_types::SolCall;
        match method {
            "eth_chainId" => return Ok(field(source, "chain_id")?.clone()),
            "eth_getTransactionReceipt" => {
                assert_eq!(params, [Json::str(format!("{TX:#x}"))]);
                return Ok(field(source, "receipt")?.clone());
            }
            "eth_getBlockByNumber" => {
                let key = match params[0].as_str().unwrap() {
                    "finalized" => "finalized",
                    "0x10" => "block",
                    other => panic!("unexpected block {other}"),
                };
                return Ok(field(source, key)?.clone());
            }
            "eth_call" => {}
            _ => panic!("unexpected observation {method}"),
        }
        assert_eq!(
            params[1].str_field("blockHash")?,
            field(source, "block")?.str_field("hash")?
        );
        assert!(params[1].bool_field("requireCanonical")?);
        assert_eq!(
            params[0].str_field("to")?,
            MarketVersion::Ctf.position_ledger()
        );
        let data = hex::decode(&params[0].str_field("data")?[2..]).unwrap();
        let value = if data.starts_with(&payoutDenominatorCall::SELECTOR) {
            assert_eq!(
                payoutDenominatorCall::abi_decode_validate(&data)
                    .unwrap()
                    .conditionId,
                CONDITION
            );
            unsigned(source.str_field("payout_denominator")?)?
        } else if data.starts_with(&payoutNumeratorsCall::SELECTOR) {
            let args = payoutNumeratorsCall::abi_decode_validate(&data).unwrap();
            assert_eq!(args.conditionId, CONDITION);
            unsigned(
                pair_field(source, "payout_numerators")?[usize::try_from(args.index).unwrap()],
            )?
        } else if data.starts_with(&getCollectionIdCall::SELECTOR) {
            let args = getCollectionIdCall::abi_decode_validate(&data).unwrap();
            assert_eq!(args.conditionId, CONDITION);
            assert_eq!(args.parent, B256::ZERO);
            return Ok(Json::str(
                pair_field(source, "collection_ids")?[usize::try_from(args.indexSet).unwrap() - 1],
            ));
        } else {
            let args = balanceOfCall::abi_decode_validate(&data).unwrap();
            assert_eq!(args.owner, WALLET);
            let side = COLLECTIONS
                .iter()
                .position(|id| position_id(USDCE, *id) == args.id)
                .unwrap();
            U256::from([6_000_000u64, 5_000_000][side])
        };
        Ok(Json::str(format!("0x{value:064x}")))
    }

    /// Supply the Service test with actual adapter results, including the cuts
    /// that contain no credit. No client, network or sender is constructed.
    pub(crate) fn resolution_and_receipts() -> Result<(Vec<Json>, Json, Json, Json, Json)> {
        use crate::polymarket::positions::{observe_redemption_transaction, observe_resolution};
        let claims = assets(false);
        let before = Json::object()
            .set("hash", Json::str(format!("{:#x}", B256::repeat_byte(9))))
            .set("number", Json::str("0xf"));
        let resolution = |weights| {
            let block = if weights == [0, 0] {
                Json::object()
                    .set("hash", Json::str(format!("{:#x}", B256::repeat_byte(10))))
                    .set("number", Json::str("0xe"))
            } else {
                before.clone()
            };
            let source = witness(vec![], weights)
                .set("block", block.clone())
                .set("finalized", block);
            observe_resolution(&claims, WALLET, |m, p| read(&source, m, p))
        };
        let unresolved = resolution([0, 0])?;
        assert_eq!(unresolved.str_field("status")?, "UNRESOLVED");
        let resolved = resolution([1, 0])?;
        assert_eq!(resolved.str_field("status")?, "PAYOUT_DETERMINED");
        assert_eq!(
            resolved.str_field("redemption_scope")?,
            "FULL_WALLET_CONDITION"
        );
        let balances = resolved.config_array("outcomes")?.unwrap();
        let logs = adapter_logs(false, [6_000_000, 5_000_000], 6_000_000);
        let source = witness(logs.clone(), [1, 0]);
        let inspect = |source: &Json| {
            observe_redemption_transaction(&claims, &claims[0].asset_id, WALLET, TX, |m, p| {
                read(source, m, p)
            })
        };
        let absent = inspect(&source.clone().set("receipt", Json::Null))?;
        let pending = inspect(&source.clone().set("finalized", before))?;
        let fork = Json::object()
            .set("hash", Json::str(format!("{:#x}", B256::repeat_byte(8))))
            .set("number", Json::str("0x10"));
        let orphan = inspect(&source.clone().set("block", fork))?;
        assert_eq!(absent.str_field("status")?, "RECEIPT_UNAVAILABLE");
        assert_eq!(pending.str_field("status")?, "AWAITING_FINALITY");
        assert_eq!(orphan.str_field("status")?, "NONCANONICAL");
        let wrong_tokens = source.clone().set(
            "collection_ids",
            Json::array(
                COLLECTIONS
                    .into_iter()
                    .rev()
                    .map(|id| Json::str(format!("{id:#x}")))
                    .collect(),
            ),
        );
        assert!(inspect(&wrong_tokens).is_err());
        assert!(inspect(&witness(logs.clone(), [0, 1])).is_err());
        let mut repeated = logs;
        repeated.push(repeated[0].clone());
        assert!(inspect(&witness(repeated, [1, 0])).is_err());
        let sponsored = inspect(&source)?;
        let receipt = field(&source, "receipt")?
            .clone()
            .set("from", Json::str(format!("{WALLET:#x}")))
            .set("gasUsed", Json::str("0x5208"))
            .set("effectiveGasPrice", Json::str("0x2540be400"));
        let failed = receipt
            .clone()
            .set("status", Json::str("0x0"))
            .set("logs", Json::array(vec![]));
        let revert_source = source.clone().set("receipt", failed.clone());
        let reverted =
            observe_redemption_transaction(&claims, &claims[0].asset_id, WALLET, TX, |m, p| {
                assert_ne!(m, "eth_call", "no historical payout lookup on a revert");
                read(&revert_source, m, p)
            })?;
        let moved = Json::object()
            .set("hash", Json::str(format!("{:#x}", B256::repeat_byte(8))))
            .set("number", Json::str("0x10"));
        let noncanonical = inspect(&revert_source.clone().set("block", moved))?;
        assert_eq!(noncanonical.str_field("status")?, "NONCANONICAL");
        assert!(noncanonical.get("fee_wei").is_none());
        let sponsored_revert = inspect(&source.clone().set(
            "receipt",
            failed.set("from", Json::str(format!("{RELAYER:#x}"))),
        ))?;
        assert_eq!(reverted.str_field("status")?, "TRANSACTION_REVERTED");
        assert_eq!(reverted.str_field("fee_wei")?, "210000000000000");
        assert!(reverted.get("outcomes").is_none());
        let paid = inspect(&source.set("receipt", receipt))?;
        assert_eq!(paid.str_field("fee_wei")?, "210000000000000");
        assert_eq!(
            paid.str_field("condition_id")?,
            resolved.str_field("condition")?
        );
        assert_eq!(paid.str_field("received_1e6")?, "6000000");
        let rows = paid.config_array("outcomes")?.unwrap();
        assert_eq!(rows.len(), 2);
        for i in 0..2 {
            assert_eq!(
                rows[i].str_field("asset_id")?,
                balances[i].str_field("asset_id")?
            );
            assert_eq!(
                rows[i].str_field("wallet_debit_1e6")?,
                balances[i].str_field("wallet_balance_1e6")?
            );
            assert_eq!(
                rows[i].str_field("burned_1e6")?,
                balances[i].str_field("wallet_balance_1e6")?
            );
            assert_eq!(rows[i].str_field("received_1e6")?, ["6000000", "0"][i]);
        }
        Ok((
            vec![unresolved, resolved, absent, pending, orphan],
            paid,
            sponsored,
            reverted,
            sponsored_revert,
        ))
    }

    #[test]
    fn resolution_requires_both_canonical_tokens_before_reporting_balances() {
        use crate::polymarket::positions::{observe_redemption_transaction, observe_resolution};
        let claims = assets(false);
        let source = witness(adapter_logs(false, [6_000_000, 5_000_000], 6_000_000), [1, 0]);
        let inspect = |pair: &[OutcomeAsset], source: &Json| {
            observe_resolution(pair, WALLET, |m, p| read(source, m, p))
        };
        let original = inspect(&claims, &source).unwrap();
        let reversed = [claims[1].clone(), claims[0].clone()];
        assert_eq!(inspect(&reversed, &source).unwrap(), original);
        let receipt = |pair: &[OutcomeAsset]| {
            observe_redemption_transaction(pair, &claims[0].asset_id, WALLET, TX, |m, p| {
                read(&source, m, p)
            })
        };
        assert_eq!(receipt(&claims).unwrap(), receipt(&reversed).unwrap());
        let pending = witness(vec![], [0, 0]);
        assert_eq!(inspect(&claims, &pending).unwrap().str_field("status"), Ok("UNRESOLVED"));
        for observed in [&source, &pending] {
            for ids in [[COLLECTIONS[1], COLLECTIONS[0]], [COLLECTIONS[0], B256::ZERO],
                        [COLLECTIONS[0], COLLECTIONS[0]]] {
                let altered = observed.clone().set("collection_ids", Json::array(
                    ids.map(|id| Json::str(format!("{id:#x}"))).to_vec(),
                ));
                assert!(inspect(&claims, &altered).is_err());
            }
            let absent = observed.clone().set("collection_ids", Json::Null);
            assert!(inspect(&claims, &absent).is_err());
            let mut swapped = claims.clone();
            swapped[0].asset_id = claims[1].asset_id.clone();
            swapped[1].asset_id = claims[0].asset_id.clone();
            assert!(inspect(&swapped, observed).is_err());
            let mut wrong_backing = claims.clone();
            wrong_backing.iter_mut().for_each(|a| a.negative_risk = Some(true));
            assert!(inspect(&wrong_backing, observed).is_err());
        }
        let mut foreign = claims.clone();
        foreign[1].market_id = "2".into();
        assert!(observe_resolution(&foreign, WALLET, |_, _| panic!("mixed markets")).is_err());
    }

    #[test]
    fn both_adapters_verify_actual_pusd_and_fractional_side_rounding() {
        for neg_risk in [false, true] {
            // Tie outcome: floor each side independently. 5/2 + 3/2 = 3, not 4.
            let evidence = witness(adapter_logs(neg_risk, [5, 3], 3), [1, 1]);
            let report = observe_ctf_redemption(&assets(neg_risk), WALLET, TX, &evidence).unwrap();
            assert_eq!(report.str_field("status").unwrap(), "FINALIZED_REDEMPTION");
            assert_eq!(report.str_field("received_1e6").unwrap(), "3");
            assert_eq!(
                report.str_field("fee_payer").unwrap(),
                format!("{RELAYER:#x}")
            );
            assert_eq!(report.str_field("fee_wei").unwrap(), "90");
            let rows = report.get("outcomes").unwrap().as_array().unwrap();
            assert_eq!(rows[0].str_field("wallet_debit_1e6").unwrap(), "5");
            assert_eq!(rows[1].str_field("burned_1e6").unwrap(), "3");
            assert_eq!(rows[0].str_field("received_1e6").unwrap(), "2");
            assert_eq!(rows[1].str_field("received_1e6").unwrap(), "1");
        }
    }

    #[test]
    fn losing_shares_are_burned_and_credited_zero_and_finality_cannot_be_faked() {
        let evidence = witness(adapter_logs(false, [0, 3], 0), [1, 0]);
        let report = observe_ctf_redemption(&assets(false), WALLET, TX, &evidence).unwrap();
        assert_eq!(report.str_field("status").unwrap(), "FINALIZED_REDEMPTION");
        assert_eq!(report.str_field("received_1e6").unwrap(), "0");
        let other = format!("{:#x}", B256::repeat_byte(8));
        let pending = evidence.clone().set(
            "finalized",
            Json::object()
                .set("hash", Json::str(&other))
                .set("number", Json::str("0xf")),
        );
        let reorg = evidence.set(
            "block",
            Json::object()
                .set("hash", Json::str(other))
                .set("number", Json::str("0x10")),
        );
        for (witness, status) in [(pending, "AWAITING_FINALITY"), (reorg, "NONCANONICAL")] {
            let report = observe_ctf_redemption(&assets(false), WALLET, TX, &witness).unwrap();
            assert_eq!(report.str_field("status").unwrap(), status);
            assert!(report.get("outcomes").is_none());
        }
    }

    #[test]
    fn legacy_negative_risk_dust_and_misrouted_credits_cannot_be_attributed() {
        let assets = assets(true);
        let all = adapter_logs(true, [5, 0], 5);
        let no_wrapper_payment = all
            .iter()
            .filter(|row| row.str_field("logIndex").ok() != Some("0x9"))
            .cloned()
            .collect();
        assert!(
            observe_ctf_redemption(&assets, WALLET, TX, &witness(no_wrapper_payment, [1, 0]))
                .is_err()
        );
        assert!(observe_ctf_redemption(
            &assets,
            WALLET,
            TX,
            &witness(adapter_logs(true, [5, 0], 6), [1, 0])
        )
        .is_err());
        let mut duplicate = all.clone();
        duplicate.push(all[0].clone());
        assert!(observe_ctf_redemption(&assets, WALLET, TX, &witness(duplicate, [1, 0])).is_err());
        let wrong = all
            .into_iter()
            .map(|row| {
                if row.str_field("logIndex").ok() == Some("0x7") {
                    log(
                        7,
                        USDCE,
                        Transfer {
                            from: RELAYER,
                            to: addresses(&assets[0]).unwrap().1,
                            value: U256::from(5),
                        },
                    )
                } else {
                    row
                }
            })
            .collect();
        assert!(observe_ctf_redemption(&assets, WALLET, TX, &witness(wrong, [1, 0])).is_err());
    }

    #[test]
    fn direct_ctf_verifies_selected_subset_and_actual_usdce_not_pusd() {
        let assets = assets(false);
        let (ledger, _, _) = addresses(&assets[0]).unwrap();
        let amount = U256::from(7);
        let logs = vec![
            log(
                1,
                ledger,
                TransferSingle {
                    operator: WALLET,
                    from: WALLET,
                    to: Address::ZERO,
                    id: position_id(USDCE, COLLECTIONS[0]),
                    value: amount,
                },
            ),
            log(
                2,
                USDCE,
                Transfer {
                    from: ledger,
                    to: WALLET,
                    value: amount,
                },
            ),
            log(
                3,
                ledger,
                ctf::PayoutRedemption {
                    redeemer: WALLET,
                    collateralToken: USDCE,
                    parentCollectionId: B256::ZERO,
                    conditionId: CONDITION,
                    indexSets: vec![U256::ONE],
                    payout: amount,
                },
            ),
        ];
        let evidence = witness(logs, [1, 0]);
        let report = observe_ctf_redemption(&assets, WALLET, TX, &evidence).unwrap();
        assert_eq!(
            report.str_field("redemption_route").unwrap(),
            "CTF_DIRECT_USDCE"
        );
        assert_eq!(
            report.str_field("collateral_contract").unwrap(),
            format!("{USDCE:#x}")
        );
        let rows = report.get("outcomes").unwrap().as_array().unwrap();
        assert_eq!(rows[0].str_field("received_1e6").unwrap(), "7");
        assert_eq!(rows[1].str_field("burned_1e6").unwrap(), "0");
        let wrong_collections = evidence.set(
            "collection_ids",
            Json::array(
                COLLECTIONS
                    .into_iter()
                    .rev()
                    .map(|id| Json::str(format!("{id:#x}")))
                    .collect(),
            ),
        );
        assert!(observe_ctf_redemption(&assets, WALLET, TX, &wrong_collections).is_err());
    }
}
