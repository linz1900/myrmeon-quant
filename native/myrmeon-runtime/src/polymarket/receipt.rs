//! Observations from Polygon's canonical finalized chain. Only the trusted adapter supplies
//! RPC evidence. Matching an exchange status or preparing a transaction cannot produce a fill.
use super::{invalid, route, OutcomeAsset};
use alloy_primitives::{hex, Address, B256, U256};
use alloy_sol_types::{sol, SolEvent};
use myrmeon_core::{error::Result, json::Json};
use std::collections::BTreeSet;

sol! {
    event OrderFilled(bytes32 indexed orderHash, address indexed maker, address indexed taker,
        uint8 side, uint256 tokenId, uint256 makerAmountFilled, uint256 takerAmountFilled,
        uint256 fee, bytes32 builder, bytes32 metadata);
    event Transfer(address indexed from, address indexed to, uint256 value);
    event TransferSingle(address indexed operator, address indexed from, address indexed to,
        uint256 id, uint256 value);
    event TransferBatch(address indexed operator, address indexed from, address indexed to,
        uint256[] ids, uint256[] values);
    event RouterPositionRedeemed(address indexed initiator, uint256 indexed positionId, uint256 amount);
    event PositionRedeemed(address indexed initiator, uint256 indexed positionId,
        address indexed recipient, uint256 amount, uint256 payout);
}

pub(super) fn field<'a>(v: &'a Json, k: &str) -> Result<&'a Json> {
    v.get(k)
        .ok_or_else(|| invalid(&format!("missing receipt field {k}")))
}

pub(super) fn number(v: &Json, k: &str) -> Result<u64> {
    let digits = v
        .str_field(k)?
        .strip_prefix("0x")
        .ok_or_else(|| invalid(k))?;
    if digits.is_empty() || digits.len() > 1 && digits.starts_with('0') {
        return Err(invalid(k));
    }
    u64::from_str_radix(digits, 16).map_err(|_| invalid(k))
}

pub(super) fn hash(v: &Json, k: &str) -> Result<B256> {
    v.str_field(k)?.parse().map_err(|_| invalid(k))
}

/// Observe an external or service-initiated PositionManager redemption. The module address
/// must be resolved from the PositionManager registry at the receipt's canonical block.
/// Any ambiguous multi-operation receipt stays out of the economic posting path.
pub(super) fn observe_position_redemption(
    asset: &OutcomeAsset, wallet: Address, tx: B256, resolve_module: impl FnOnce() -> Result<Address>, witness: &Json,
) -> Result<Json> {
    use super::MarketVersion;
    if asset.version != MarketVersion::PositionManager || wallet == Address::ZERO
        || tx == B256::ZERO
    {
        return Err(invalid("invalid PositionManager redemption scope"));
    }
    super::positions::v2_condition(asset)?;
    let route = asset.route()?;
    let router: Address = route.position_operations.parse().map_err(|_| invalid("position router"))?;
    let collateral: Address = route::COLLATERAL.parse().map_err(|_| invalid("collateral"))?;
    let ledger: Address = route.ledger.parse().map_err(|_| invalid("position ledger"))?;
    let position = U256::from_str_radix(&asset.asset_id, 10).map_err(|_| invalid("position token"))?;
    let receipt = field(witness, "receipt")?;
    let canonical = field(witness, "block")?;
    let finalized = field(witness, "finalized")?;
    let block = hash(receipt, "blockHash")?;
    let height = number(receipt, "blockNumber")?;
    let final_height = number(finalized, "number")?;
    let result = Json::object().set("tx", Json::str(format!("{tx:#x}")))
        .set("wallet", Json::str(format!("{wallet:#x}")))
        .set("instrument", Json::str(asset.instrument.as_str()));
    if number(witness, "chain_id")? != route::CHAIN || hash(receipt, "transactionHash")? != tx
        || block == B256::ZERO || hash(finalized, "hash")? == B256::ZERO
    {
        return Err(invalid("wrong or unknown redemption chain identity"));
    }
    if number(canonical, "number")? != height || hash(canonical, "hash")? != block
        || (height == final_height && hash(finalized, "hash")? != block)
    {
        return Ok(result.set("status", Json::str("NONCANONICAL")));
    }
    if final_height < height {
        return Ok(result.set("status", Json::str("AWAITING_FINALITY")));
    }
    let payer: Address = receipt.str_field("from")?.parse().map_err(|_| invalid("receipt fee payer"))?;
    if payer == Address::ZERO { return Err(invalid("invalid Polygon transaction fee payer")); }
    let gas = U256::from(number(receipt, "gasUsed")?) * U256::from(number(receipt, "effectiveGasPrice")?);
    let result = result.set("block_hash", Json::str(format!("{block:#x}")))
        .set("fee_asset", Json::str("POL"))
        .set("fee_payer", Json::str(format!("{payer:#x}")))
        .set("fee_wei", Json::str(gas.to_string()));
    match number(receipt, "status")? {
        0 => return Ok(result.set("status", Json::str("TRANSACTION_REVERTED"))),
        1 => {}
        _ => return Err(invalid("unknown transaction status")),
    }
    // Only a successful call can produce a module payout or burn.
    let module = resolve_module()?;
    if module == Address::ZERO { return Err(invalid("invalid PositionManager redemption scope")); }
    let mut router_event = None;
    let mut payout = None;
    let mut transfer = U256::ZERO;
    let mut burn = U256::ZERO;
    let mut credit = U256::ZERO;
    let mut other_wallet_move = false;
    let mut seen = BTreeSet::new();
    for raw in field(receipt, "logs")?.as_array().ok_or_else(|| invalid("receipt logs"))? {
        let log = NativeLog::parse(raw, tx, block, height)?;
        if !seen.insert(log.index) {
            return Err(invalid("duplicate receipt log index"));
        }
        let Some(&topic) = log.topics.first() else { continue };
        if log.emitter == router && topic == RouterPositionRedeemed::SIGNATURE_HASH {
            let row = decode::<RouterPositionRedeemed>(&log.topics, &log.data)?;
            if row.initiator == wallet && (row.positionId != position
                || router_event.replace((log.index, row.amount)).is_some())
            {
                return Err(invalid("multiple or conflicting redemption operations for wallet"));
            }
        } else if log.emitter == module && topic == PositionRedeemed::SIGNATURE_HASH {
            let row = decode::<PositionRedeemed>(&log.topics, &log.data)?;
            if row.recipient == wallet && (row.initiator != router || row.positionId != position
                || payout.replace((row.amount, row.payout)).is_some())
            {
                return Err(invalid("multiple or conflicting payout events for wallet"));
            }
        } else if log.emitter == ledger && topic == TransferSingle::SIGNATURE_HASH {
            let row = decode::<TransferSingle>(&log.topics, &log.data)?;
            if row.id == position {
                let amount = if row.from == wallet && row.to == module && row.operator == router {
                    &mut transfer
                } else if row.from == module && row.to == Address::ZERO && row.operator == module {
                    &mut burn
                } else {
                    other_wallet_move |= (row.from == wallet || row.to == wallet) && !row.value.is_zero();
                    continue;
                };
                *amount = amount.checked_add(row.value).ok_or_else(|| invalid("position movement overflow"))?;
            }
        } else if log.emitter == ledger && topic == TransferBatch::SIGNATURE_HASH {
            let row = decode::<TransferBatch>(&log.topics, &log.data)?;
            if row.from == wallet || row.to == wallet {
                if row.ids.len() != row.values.len() {
                    return Err(invalid("ERC-1155 batch size mismatch"));
                }
                other_wallet_move |= row.ids.iter().zip(&row.values)
                    .any(|(id, value)| *id == position && !value.is_zero());
            }
        } else if log.emitter == collateral && topic == Transfer::SIGNATURE_HASH {
            let row = decode::<Transfer>(&log.topics, &log.data)?;
            other_wallet_move |= row.from == wallet && !row.value.is_zero();
            if row.to == wallet {
                if row.from != Address::ZERO {
                    return Err(invalid("unrelated collateral credit in redemption transaction"));
                }
                credit = credit.checked_add(row.value).ok_or_else(|| invalid("payout credit overflow"))?;
            }
        }
    }
    let Some((index, amount)) = router_event else {
        return Ok(result.set("status", Json::str("NO_REDEMPTION")));
    };
    // The posting represents only one burn and its payout. Do not credit gross
    // proceeds or release inventory when the same wallet also moved either asset.
    if other_wallet_move {
        return Err(invalid("unattributed wallet movement in PositionManager redemption"));
    }
    if amount.is_zero() || amount != transfer || amount != burn || payout != Some((amount, credit)) {
        return Err(invalid("redemption and wallet movements disagree"));
    }
    Ok(result.set("status", Json::str("FINALIZED_REDEMPTION"))
        .set("log_index", Json::str(index.to_string()))
        .set("burned_1e6", Json::str(amount.to_string()))
        .set("received_1e6", Json::str(credit.to_string()))
        .set("collateral_contract", Json::str(format!("{collateral:#x}"))))
}

pub(super) fn decode<T: SolEvent>(topics: &[B256], data: &[u8]) -> Result<T> {
    T::decode_raw_log_validate(topics.iter().copied(), data)
        .map_err(|_| invalid("invalid event ABI for bound contract"))
}

#[derive(PartialEq, Eq)]
pub(super) struct NativeLog {
    pub(super) index: u64,
    pub(super) emitter: Address,
    pub(super) topics: Vec<B256>,
    pub(super) data: Vec<u8>,
}

impl NativeLog {
    pub(super) fn parse(raw: &Json, tx: B256, block: B256, height: u64) -> Result<Self> {
        if hash(raw, "transactionHash")? != tx
            || hash(raw, "blockHash")? != block
            || number(raw, "blockNumber")? != height
            || field(raw, "removed")?.as_bool() != Some(false)
        {
            return Err(invalid("orphaned or mixed transaction logs"));
        }
        let topics = field(raw, "topics")?
            .as_array()
            .ok_or_else(|| invalid("log topics"))?
            .iter()
            .map(|topic| {
                topic
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| invalid("event topic"))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            index: number(raw, "logIndex")?,
            emitter: raw
                .str_field("address")?
                .parse()
                .map_err(|_| invalid("log address"))?,
            topics,
            data: hex::decode(
                raw.str_field("data")?
                    .strip_prefix("0x")
                    .ok_or_else(|| invalid("log data"))?,
            )
            .map_err(|_| invalid("log data"))?,
        })
    }
}

fn movement(
    acc: &mut Vec<Json>,
    wallet: Address,
    log: &NativeLog,
    subindex: usize,
    label: &str,
    from: Address,
    to: Address,
    amount: U256,
) {
    if from != wallet && to != wallet {
        return;
    }
    acc.push(
        Json::object()
            .set("log_index", Json::str(log.index.to_string()))
            .set("batch_index", Json::str(subindex.to_string()))
            .set("ledger", Json::str(format!("{:#x}", log.emitter)))
            .set("asset", Json::str(label))
            .set("from", Json::str(format!("{from:#x}")))
            .set("to", Json::str(format!("{to:#x}")))
            .set("amount_1e6", Json::str(amount.to_string())),
    );
}

/// Discover candidates only. Callers must use observe() on the same witness
/// before accepting any wallet, token, amount or chain evidence.
pub(super) fn wallet_candidates(
    tx: B256, witness: &Json, wallet: Address, exchanges: &BTreeSet<Address>,
) -> Result<BTreeSet<(Address, String, B256)>> {
    let body = field(witness, "receipt")?;
    let height = number(body, "blockNumber")?;
    let block = hash(body, "blockHash")?;
    let mut out = BTreeSet::new();
    for raw in field(body, "logs")?.as_array().ok_or_else(|| invalid("receipt logs"))? {
        let log = NativeLog::parse(raw, tx, block, height)?;
        if exchanges.contains(&log.emitter) && log.topics.first() == Some(&OrderFilled::SIGNATURE_HASH) {
            let fill = decode::<OrderFilled>(&log.topics, &log.data)?;
            if fill.maker == wallet {
                out.insert((log.emitter, fill.tokenId.to_string(), fill.orderHash));
                if out.len() > 128 { return Err(invalid("wallet receipt order limit")); }
            }
        }
    }
    Ok(out)
}

/// Find a signed native order for a replayed intent whose POST acknowledgement was lost.
pub(super) fn finalized_intent_order(
    asset: &OutcomeAsset,
    wallet: Address,
    metadata: B256,
    tx: B256,
    witness: &Json,
) -> Result<Option<B256>> {
    let r = field(witness, "receipt")?;
    let height = number(r, "blockNumber")?;
    let block = hash(r, "blockHash")?;
    let exchange: Address = asset
        .route()?
        .exchange
        .parse()
        .map_err(|_| invalid("exchange"))?;
    let token = U256::from_str_radix(&asset.asset_id, 10).map_err(|_| invalid("token"))?;
    let mut found = None;
    for raw in field(r, "logs")?
        .as_array()
        .ok_or_else(|| invalid("receipt logs"))?
    {
        let log = NativeLog::parse(raw, tx, block, height)?;
        if log.emitter != exchange || log.topics.first() != Some(&OrderFilled::SIGNATURE_HASH) {
            continue;
        }
        let fill = decode::<OrderFilled>(&log.topics, &log.data)?;
        if fill.maker == wallet && fill.tokenId == token && fill.metadata == metadata {
            if found.is_some_and(|order| order != fill.orderHash) {
                return Err(invalid("multiple native orders for one economic intent"));
            }
            found = Some(fill.orderHash);
        }
    }
    if let Some(order) = found {
        // Apply exactly the same independent chain, block, receipt and maker checks as settlement.
        if observe(asset, wallet, order, tx, witness)?.str_field("status")?
            == "FINALIZED_ORDER_FILL"
        {
            return Ok(Some(order));
        }
    }
    Ok(None)
}

/// The signed order hash, maker, chain and expected transaction independently scope the input.
/// Gross consideration and fees use the exact six-decimal chain integers. Movements are
/// receipt-wide observations for reconciliation; multiple orders can share one transfer.
pub fn observe(
    asset: &OutcomeAsset,
    wallet: Address,
    order: B256,
    tx: B256,
    witness: &Json,
) -> Result<Json> {
    let route = asset.route()?;
    if asset.version == super::MarketVersion::PositionManager {
        super::positions::v2_condition(asset)?;
    }
    let receipt = field(witness, "receipt")?;
    let canonical = field(witness, "block")?;
    let finalized = field(witness, "finalized")?;
    let block = hash(receipt, "blockHash")?;
    let height = number(receipt, "blockNumber")?;
    let final_height = number(finalized, "number")?;
    let final_hash = hash(finalized, "hash")?;
    if wallet == Address::ZERO
        || order == B256::ZERO
        || tx == B256::ZERO
        || block == B256::ZERO
        || final_hash == B256::ZERO
        || number(witness, "chain_id")? != route::CHAIN
        || hash(receipt, "transactionHash")? != tx
    {
        return Err(invalid("unexpected chain, receipt or order identity"));
    }
    let base = Json::object()
        .set("schema", Json::str("myrmeon-polymarket-chain-observation/1"))
        .set("tx", Json::str(format!("{tx:#x}")))
        .set("chain_id", Json::int(route::CHAIN as i64))
        .set("wallet", Json::str(format!("{wallet:#x}")))
        .set("order_hash", Json::str(format!("{order:#x}")))
        .set("block_hash", Json::str(format!("{block:#x}")))
        .set("height", Json::str(height.to_string()))
        .set("instrument", Json::str(asset.instrument.as_str()))
        .set("asset_id", Json::str(&asset.asset_id));
    let pending = |status: &str| {
        base.clone()
            .set("status", Json::str(status))
            .set("fills", Json::array(vec![]))
            .set("wallet_movements", Json::array(vec![]))
    };
    if number(canonical, "number")? != height || hash(canonical, "hash")? != block {
        return Ok(pending("NONCANONICAL"));
    }
    if final_height < height {
        return Ok(pending("AWAITING_FINALITY"));
    }
    if final_height == height && final_hash != block {
        return Ok(pending("NONCANONICAL"));
    }
    match number(receipt, "status")? {
        0 => return Ok(pending("TRANSACTION_REVERTED")),
        1 => {}
        _ => return Err(invalid("unknown transaction status")),
    }
    let ledger: Address = route.ledger.parse().map_err(|_| invalid("bound ledger"))?;
    let exchange: Address = route
        .exchange
        .parse()
        .map_err(|_| invalid("bound exchange"))?;
    let collateral: Address = route::COLLATERAL
        .parse()
        .map_err(|_| invalid("bound collateral"))?;
    let token = U256::from_str_radix(&asset.asset_id, 10).map_err(|_| invalid("asset identity"))?;
    let mut fills = Vec::new();
    let mut moves = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in field(receipt, "logs")?
        .as_array()
        .ok_or_else(|| invalid("receipt logs"))?
    {
        let log = NativeLog::parse(raw, tx, block, height)?;
        if !seen.insert(log.index) {
            return Err(invalid("duplicate receipt log index"));
        }
        let Some(&topic) = log.topics.first() else {
            continue;
        };
        if log.emitter == exchange && topic == OrderFilled::SIGNATURE_HASH {
            let evt = decode::<OrderFilled>(&log.topics, &log.data)?;
            if evt.orderHash != order {
                continue;
            }
            if evt.maker != wallet
                || evt.tokenId != token
                || evt.makerAmountFilled.is_zero()
                || evt.takerAmountFilled.is_zero()
            {
                return Err(invalid("signed order scope disagrees with exchange fill"));
            }
            let (side, shares, quote) = match evt.side {
                0 => ("BUY", evt.takerAmountFilled, evt.makerAmountFilled),
                1 => ("SELL", evt.makerAmountFilled, evt.takerAmountFilled),
                _ => return Err(invalid("unknown exchange side")),
            };
            fills.push(
                Json::object()
                    .set(
                        "native_trade_id",
                        Json::str(format!("137:{tx:#x}:{}", log.index)),
                    )
                    .set("exchange", Json::str(route.exchange))
                    .set("log_index", Json::str(log.index.to_string()))
                    .set("metadata", Json::str(format!("{:#x}", evt.metadata)))
                    .set("side", Json::str(side))
                    .set("shares_1e6", Json::str(shares.to_string()))
                    .set("gross_pusd_1e6", Json::str(quote.to_string()))
                    .set("fee_pusd_1e6", Json::str(evt.fee.to_string())),
            );
        } else if log.emitter == collateral && topic == Transfer::SIGNATURE_HASH {
            let evt = decode::<Transfer>(&log.topics, &log.data)?;
            movement(
                &mut moves, wallet, &log, 0, "pUSD", evt.from, evt.to, evt.value,
            );
        } else if log.emitter == ledger && topic == TransferSingle::SIGNATURE_HASH {
            let evt = decode::<TransferSingle>(&log.topics, &log.data)?;
            if evt.id == token {
                movement(
                    &mut moves,
                    wallet,
                    &log,
                    0,
                    &asset.asset_id,
                    evt.from,
                    evt.to,
                    evt.value,
                );
            }
        } else if log.emitter == ledger && topic == TransferBatch::SIGNATURE_HASH {
            let evt = decode::<TransferBatch>(&log.topics, &log.data)?;
            if evt.ids.len() != evt.values.len() {
                return Err(invalid("ERC-1155 batch size mismatch"));
            }
            for (i, (id, qty)) in evt.ids.into_iter().zip(evt.values).enumerate() {
                if id == token {
                    movement(
                        &mut moves,
                        wallet,
                        &log,
                        i,
                        &asset.asset_id,
                        evt.from,
                        evt.to,
                        qty,
                    );
                }
            }
        }
    }
    Ok(base
        .set(
            "block_time_s",
            Json::str(number(canonical, "timestamp")?.to_string()),
        )
        .set(
            "status",
            Json::str(if fills.is_empty() {
                "NO_MATCHING_ORDER_LOG"
            } else {
                "FINALIZED_ORDER_FILL"
            }),
        )
        .set("fills", Json::array(fills))
        .set("wallet_movements", Json::array(moves)))
}

pub fn describe(request: &Json) -> Result<Json> {
    let outcomes = super::market_outcomes(field(request, "market")?)?;
    let asset = outcomes
        .iter()
        .find(|a| a.asset_id == request.get("asset_id").and_then(Json::as_str).unwrap_or(""))
        .ok_or_else(|| invalid("asset is not in bound market"))?;
    let owner = request
        .str_field("wallet")?
        .parse()
        .map_err(|_| invalid("wallet address"))?;
    observe(
        asset,
        owner,
        hash(request, "order_hash")?,
        hash(request, "tx")?,
        field(request, "witness")?,
    )
}

#[cfg(test)]
mod redemption_tests {
    use super::*;
    use alloy_primitives::address;

    #[test]
    fn redemption_requires_finalized_burn_and_actual_wallet_credit() {
        let wallet = address!("0000000000000000000000000000000000000001");
        let module = address!("0000000000000000000000000000000000000002");
        let mut condition = [0; 32];
        condition[0] = 1;
        let token = U256::from_be_bytes(condition);
        let asset = OutcomeAsset {
            market_id: "resolution-example".into(),
            condition: format!("{:#x}", B256::new(condition)),
            asset_id: token.to_string(),
            instrument: myrmeon_core::ids::InstrumentId::new("test-yes").unwrap(),
            outcome: "Yes".into(),
            outcome_index: 0,
            outcome_count: 2,
            version: super::super::MarketVersion::PositionManager,
            negative_risk: Some(false),
        };
        let route = asset.route().unwrap();
        let router: Address = route.position_operations.parse().unwrap();
        let ledger: Address = route.ledger.parse().unwrap();
        let collateral = route::COLLATERAL.parse().unwrap();
        let tx = B256::repeat_byte(1);
        let block = B256::repeat_byte(2);
        let log = |index: usize, emitter: Address, log: alloy_primitives::LogData| {
            Json::object().set("transactionHash", Json::str(format!("{tx:#x}")))
                .set("blockHash", Json::str(format!("{block:#x}")))
                .set("blockNumber", Json::str("0x10"))
                .set("logIndex", Json::str(format!("0x{index:x}")))
                .set("address", Json::str(format!("{emitter:#x}")))
                .set("removed", Json::Bool(false))
                .set("topics", Json::array(log.topics().iter().map(|topic| Json::str(format!("{topic:#x}"))).collect()))
                .set("data", Json::str(format!("0x{}", hex::encode(&log.data))))
        };
        let amount = U256::from(5_000_000);
        let witness = |credit: u64, finalized: bool, missing_burn: bool| {
            let payout = U256::from(credit);
            let mut logs = vec![
                log(0, ledger, TransferSingle {operator: router, from: wallet, to: module, id: token, value: amount}.encode_log_data()),
                log(1, collateral, Transfer {from: Address::ZERO, to: wallet, value: payout}.encode_log_data()),
                log(3, module, PositionRedeemed {initiator: router, positionId: token, recipient: wallet, amount, payout}.encode_log_data()),
                log(4, router, RouterPositionRedeemed {initiator: wallet, positionId: token, amount}.encode_log_data()),
            ];
            if !missing_burn {
                logs.insert(2, log(2, ledger, TransferSingle {operator: module, from: module, to: Address::ZERO,
                    id: token, value: amount}.encode_log_data()));
            }
            let header = Json::object().set("hash", Json::str(format!("{block:#x}"))).set("number", Json::str("0x10"));
            let final_header = if finalized {header.clone()} else {
                Json::object().set("hash", Json::str(format!("{:#x}", B256::repeat_byte(3)))).set("number", Json::str("0xf"))
            };
            Json::object().set("chain_id", Json::str("0x89"))
                .set("block", header).set("finalized", final_header)
                .set("receipt", Json::object().set("transactionHash", Json::str(format!("{tx:#x}")))
                    .set("blockHash", Json::str(format!("{block:#x}"))).set("blockNumber", Json::str("0x10"))
                    .set("status", Json::str("0x1")).set("from", Json::str(format!("{wallet:#x}")))
                    .set("gasUsed", Json::str("0x32")).set("effectiveGasPrice", Json::str("0x2"))
                    .set("logs", Json::array(logs)))
        };
        for credit in [0, 1_250_000] {
            let proof = observe_position_redemption(&asset, wallet, tx, || Ok(module), &witness(credit, true, false)).unwrap();
            assert_eq!(proof.str_field("status").unwrap(), "FINALIZED_REDEMPTION");
            assert_eq!(proof.str_field("received_1e6").unwrap(), credit.to_string());
            assert_eq!(proof.str_field("burned_1e6").unwrap(), amount.to_string());
            assert_eq!(proof.str_field("fee_wei").unwrap(), "100");
        }
        assert!(observe_position_redemption(&asset, wallet, tx, || Ok(module), &witness(1, true, true)).is_err());
        let extra = |emitter, data| {
            let source = witness(1_250_000, true, false);
            let receipt = source.get("receipt").unwrap().clone();
            let mut logs = receipt.get("logs").unwrap().as_array().unwrap().to_vec();
            logs.push(log(5, emitter, data));
            let source = source.set("receipt", receipt.set("logs", Json::array(logs)));
            observe_position_redemption(&asset, wallet, tx, || Ok(module), &source)
        };
        let other = address!("0000000000000000000000000000000000000003");
        let one = U256::from(1);
        assert!(extra(collateral, Transfer { from: wallet, to: other, value: one }.encode_log_data()).is_err());
        assert!(extra(ledger, TransferSingle {
            operator: other, from: other, to: wallet, id: token, value: one,
        }.encode_log_data()).is_err());
        let batch = |id| TransferBatch {
            operator: wallet, from: wallet, to: other, ids: vec![one, id], values: vec![one, one],
        }.encode_log_data();
        assert!(extra(ledger, batch(token)).is_err());
        // A different token does not change either leg of this redemption.
        assert_eq!(extra(ledger, batch(U256::from(2))).unwrap().str_field("status"), Ok("FINALIZED_REDEMPTION"));
        let original = witness(0, true, false);
        let failed = original.get("receipt").unwrap().clone()
            .set("status", Json::str("0x0")).set("logs", Json::array(vec![]));
        let failure = original.set("receipt", failed);
        let revert = super::super::positions::observe_redemption_transaction(
            std::slice::from_ref(&asset), &asset.asset_id, wallet, tx, |method, params| {
                let key = match method {
                    "eth_chainId" => "chain_id",
                    "eth_getTransactionReceipt" => "receipt",
                    "eth_getBlockByNumber" if params[0].as_str() == Some("finalized") => "finalized",
                    "eth_getBlockByNumber" => "block",
                    _ => panic!("unexpected contract lookup on a revert: {method}"),
                };
                Ok(failure.get(key).unwrap().clone())
            }).unwrap();
        assert_eq!(revert.str_field("status"), Ok("TRANSACTION_REVERTED"));
        assert_eq!(revert.str_field("fee_wei"), Ok("100"));
        assert_eq!(revert.str_field("fee_payer").unwrap(), format!("{wallet:#x}"));
        assert!(revert.get("burned_1e6").is_none() && revert.get("received_1e6").is_none());
        let pending = observe_position_redemption(&asset, wallet, tx, || Ok(module), &witness(0, false, false)).unwrap();
        assert_eq!(pending.str_field("status").unwrap(), "AWAITING_FINALITY");
        assert!(pending.get("received_1e6").is_none());
    }
}
