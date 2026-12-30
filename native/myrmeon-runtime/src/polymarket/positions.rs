//! ABI encoding only. Preparing a call has no financial effect. Crediting cash requires
//! independent, finalized transfer evidence for the wallet and claim.
use super::route::COLLATERAL;
use super::{invalid, MarketVersion, OutcomeAsset};
use alloy_primitives::{Address, B256, U256};
use alloy_sol_types::{sol, SolCall};
use myrmeon_core::{error::Result, json::Json};

sol! {
    function split(bytes31 conditionId, uint256 amount);
    function merge(bytes31 conditionId, uint256 amount);
    function redeem(bytes31 conditionId, uint256 outcomeIndex, uint256 amount);
    function splitPosition(address collateralToken, bytes32 parentCollectionId, bytes32 conditionId, uint256[] partition, uint256 amount);
    function mergePositions(address collateralToken, bytes32 parentCollectionId, bytes32 conditionId, uint256[] partition, uint256 amount);
    function redeemPositions(address collateralToken, bytes32 parentCollectionId, bytes32 conditionId, uint256[] indexSets);
    function payoutDenominator(bytes32 conditionId) external view returns (uint256);
    function payoutNumerators(bytes32 conditionId, uint256 index) external view returns (uint256);
    function getPayout(uint256 positionId, uint256 amount) external view returns (uint256);
    function moduleById(uint256 moduleId) external view returns (address);
    function hasResult(bytes31 conditionId) external view returns (bool);
    function balanceOf(address owner, uint256 id) external view returns (uint256);
    function getCollectionId(bytes32 parent, bytes32 conditionId, uint256 indexSet) external view returns (bytes32);
}

/// Read the wallet balance and both payout weights from one canonical finalized block.
/// The input market still needs to come from the registered Gamma market in production.
pub fn inspect_redemption(input: &Json) -> Result<Json> {
    let market = input.get("market").ok_or_else(|| invalid("missing Gamma market"))?;
    let wallet: Address = input.str_field("wallet")?.parse().map_err(|_| invalid("invalid wallet"))?;
    let outcomes = super::market_outcomes(market)?;
    let agent = super::wallet::public_agent(std::time::Duration::from_secs(6))?;
    let url = super::wallet::Polygon::default_url();
    let rpc = super::wallet::Polygon::production(&agent, &url)?;
    observe_resolution(&outcomes, wallet, |method, params| rpc.request(method, params))
}

pub fn inspect_redemption_transaction(input: &Json) -> Result<Json> {
    let market = input.get("market").ok_or_else(|| invalid("missing Gamma market"))?;
    let wallet: Address = input.str_field("wallet")?.parse().map_err(|_| invalid("invalid wallet"))?;
    let tx: B256 = input.str_field("tx")?.parse().map_err(|_| invalid("invalid transaction hash"))?;
    let outcomes = super::market_outcomes(market)?;
    let agent = super::wallet::public_agent(std::time::Duration::from_secs(6))?;
    let url = super::wallet::Polygon::default_url();
    let rpc = super::wallet::Polygon::production(&agent, &url)?;
    observe_redemption_transaction(&outcomes, input.str_field("asset_id")?, wallet, tx,
        |method, params| rpc.request(method, params))
}

pub(super) fn observe_redemption_transaction(
    outcomes: &[OutcomeAsset], token: &str, wallet: Address, tx: B256,
    mut rpc: impl FnMut(&str, Vec<Json>) -> Result<Json>,
) -> Result<Json> {
    let chain = rpc("eth_chainId", vec![])?;
    if chain.as_str() != Some("0x89") {
        return Err(invalid("POLYGON_MAINNET_REQUIRED"));
    }
    let receipt = rpc("eth_getTransactionReceipt", vec![Json::str(format!("{tx:#x}"))])?;
    if receipt == Json::Null {
        return Ok(Json::object().set("status", Json::str("RECEIPT_UNAVAILABLE")));
    }
    let block = rpc("eth_getBlockByNumber", vec![Json::str(receipt.str_field("blockNumber")?), Json::Bool(false)])?;
    let finalized = rpc("eth_getBlockByNumber", vec![Json::str("finalized"), Json::Bool(false)])?;
    let block_hash: B256 = block.str_field("hash")?.parse().map_err(|_| invalid("canonical block"))?;
    let witness = Json::object().set("chain_id", chain).set("receipt", receipt)
        .set("block", block).set("finalized", finalized);
    let mut call = |version: MarketVersion, data: Vec<u8>| -> Result<Vec<u8>> {
        let query = Json::object().set("to", Json::str(version.position_ledger()))
            .set("data", Json::str(format!("0x{}", alloy_primitives::hex::encode(data))));
        let result = rpc("eth_call", vec![query, Json::object()
            .set("blockHash", Json::str(format!("{block_hash:#x}")))
            .set("requireCanonical", Json::Bool(true))])?;
        result.as_str().and_then(|hex| hex.strip_prefix("0x"))
            .and_then(|hex| alloy_primitives::hex::decode(hex).ok())
            .ok_or_else(|| invalid("invalid position ledger result"))
    };
    let asset = outcomes.iter().find(|asset| asset.asset_id == token)
        .ok_or_else(|| invalid("outcome outside the selected market"))?;
    if asset.version == MarketVersion::Ctf {
        if outcomes.len() != 2 || outcomes.iter().any(|outcome| outcome.outcome_index > 1) {
            return Err(invalid("CTF receipt inspection requires two outcomes"));
        }
        // A revert cannot have a payout. Its finalized wallet cost must
        // remain observable even when historical contract calls fail.
        let receipt = super::receipt::field(&witness, "receipt")?;
        if super::receipt::number(receipt, "status")? == 0 {
            return super::ctf_redemption::observe_ctf_redemption(outcomes, wallet, tx, &witness);
        }
        let condition: B256 = asset.condition.parse().map_err(|_| invalid("CTF condition"))?;
        let version = asset.version;
        let denominator = payoutDenominatorCall::abi_decode_returns_validate(
            &call(version, payoutDenominatorCall {conditionId: condition}.abi_encode())?
        ).map_err(|_| invalid("invalid CTF payout denominator"))?;
        let mut numerators = Vec::with_capacity(2);
        let mut collections = Vec::with_capacity(2);
        for outcome in super::ctf_redemption::binary(outcomes)? {
            let numerator = payoutNumeratorsCall::abi_decode_returns_validate(&call(version, payoutNumeratorsCall {
                conditionId: condition, index: U256::from(outcome.outcome_index),
            }.abi_encode())?).map_err(|_| invalid("invalid CTF payout numerator"))?;
            let collection = getCollectionIdCall::abi_decode_returns_validate(&call(version, getCollectionIdCall {
                parent: B256::ZERO, conditionId: condition, indexSet: U256::from(1u8 << outcome.outcome_index),
            }.abi_encode())?).map_err(|_| invalid("invalid CTF collection"))?;
            numerators.push(Json::str(numerator.to_string()));
            collections.push(Json::str(format!("{collection:#x}")));
        }
        return super::ctf_redemption::observe_ctf_redemption(outcomes, wallet, tx, &witness
            .set("payout_denominator", Json::str(denominator.to_string()))
            .set("payout_numerators", Json::array(numerators))
            .set("collection_ids", Json::array(collections)));
    }
    let condition = v2_condition(asset)?;
    if !matches!(condition[0], 1 | 2) {
        return Err(invalid("unsupported PositionManager payout module"));
    }
    super::receipt::observe_position_redemption(asset, wallet, tx, || {
        let module = call(asset.version, moduleByIdCall {moduleId: U256::from(condition[0])}.abi_encode())?;
        moduleByIdCall::abi_decode_returns_validate(&module)
            .map_err(|_| invalid("invalid module registry address"))
    }, &witness)
}

pub(super) fn observe_resolution(
    outcomes: &[OutcomeAsset], wallet: Address,
    mut request: impl FnMut(&str, Vec<Json>) -> Result<Json>,
) -> Result<Json> {
    if outcomes.len() != 2 || wallet == Address::ZERO {
        return Err(invalid("redemption inspection requires a binary market and funded wallet address"));
    }
    let outcomes = match outcomes[0].version {
        MarketVersion::Ctf => super::ctf_redemption::binary(outcomes)?,
        MarketVersion::PositionManager => {
            let (first, second) = (&outcomes[0], &outcomes[1]);
            if second.version != first.version || first.market_id != second.market_id
                || first.outcome_count != 2 || second.outcome_count != 2
                || first.instrument == second.instrument
                || v2_condition(first)? != v2_condition(second)?
            {
                return Err(invalid("PositionManager outcomes must share one binary condition"));
            }
            match (first.outcome_index, second.outcome_index) {
                (0, 1) => [first, second],
                (1, 0) => [second, first],
                _ => return Err(invalid("invalid PositionManager outcome indices")),
            }
        }
    };
    if request("eth_chainId", vec![])?.as_str() != Some("0x89") {
        return Err(invalid("POLYGON_MAINNET_REQUIRED"));
    }
    let block = request("eth_getBlockByNumber", vec![Json::str("finalized"), Json::Bool(false)])?;
    let block_hash: B256 = block.str_field("hash")?.parse().map_err(|_| invalid("finalized block hash"))?;
    if block_hash == B256::ZERO {
        return Err(invalid("finalized block hash is zero"));
    }
    let block_ref = Json::object().set("blockHash", Json::str(format!("{block_hash:#x}")))
        .set("requireCanonical", Json::Bool(true));
    let ledger = outcomes[0].version.position_ledger();
    let mut read = |target: &str, data: Vec<u8>| -> Result<U256> {
        let call = Json::object().set("to", Json::str(target))
            .set("data", Json::str(format!("0x{}", alloy_primitives::hex::encode(data))));
        let reply = request("eth_call", vec![call, block_ref.clone()])?;
        let bytes = reply.as_str().and_then(|value| value.strip_prefix("0x"))
            .and_then(|digits| alloy_primitives::hex::decode(digits).ok())
            .ok_or_else(|| invalid("invalid payout RPC result"))?;
        let word: [u8; 32] = bytes.try_into().map_err(|_| invalid("invalid payout ABI word"))?;
        Ok(U256::from_be_bytes(word))
    };
    let condition: B256 = outcomes[0].condition.parse().map_err(|_| invalid("invalid Gamma condition"))?;
    let (denominator, resolved) = match outcomes[0].version {
        MarketVersion::Ctf => {
            if condition == B256::ZERO {
                return Err(invalid("invalid CTF condition"));
            }
            // A valid partition does not establish which wallet token owns
            // each payout. Verify both index sets at the same finalized hash.
            let mut collections = [B256::ZERO; 2];
            for (index, collection) in collections.iter_mut().enumerate() {
                let value = read(ledger, getCollectionIdCall {
                    parent: B256::ZERO,
                    conditionId: condition,
                    indexSet: U256::from(1u8 << index),
                }.abi_encode())?;
                *collection = B256::from(value.to_be_bytes::<32>());
            }
            super::ctf_redemption::checked_positions(outcomes, collections)?;
            let denominator = read(ledger, payoutDenominatorCall {conditionId: condition}.abi_encode())?;
            (denominator, !denominator.is_zero())
        }
        MarketVersion::PositionManager => {
            let condition_id = v2_condition(&outcomes[0])?;
            let module_id = condition_id[0];
            if !matches!(module_id, 1 | 2) {
                return Err(invalid("unsupported PositionManager payout module"));
            }
            let address = read(ledger, moduleByIdCall {moduleId: U256::from(module_id)}.abi_encode())?.to_be_bytes::<32>();
            if address[..12] != [0; 12] || address[12..] == [0; 20] {
                return Err(invalid("invalid PositionManager module address"));
            }
            let module = format!("{:#x}", Address::from_slice(&address[12..]));
            let resolved = read(&module, hasResultCall {conditionId: condition_id}.abi_encode())?;
            if resolved > U256::ONE {
                return Err(invalid("invalid PositionManager result flag"));
            }
            (U256::from(1_000_000), resolved == U256::ONE)
        }
    };
    let mut rows = Vec::with_capacity(2);
    let mut sum = U256::ZERO;
    for asset in outcomes {
        let id = U256::from_str_radix(&asset.asset_id, 10).map_err(|_| invalid("invalid outcome ID"))?;
        let weight = match asset.version {
            _ if !resolved => U256::ZERO,
            MarketVersion::Ctf => read(ledger, payoutNumeratorsCall {
                conditionId: condition, index: U256::from(asset.outcome_index),
            }.abi_encode())?,
            MarketVersion::PositionManager => {
                read(ledger, getPayoutCall {positionId: id, amount: denominator}.abi_encode())?
            }
        };
        sum = sum.checked_add(weight).ok_or_else(|| invalid("payout weight overflow"))?;
        let shares = read(ledger, balanceOfCall {owner: wallet, id}.abi_encode())?;
        rows.push(Json::object().set("outcome", Json::str(&asset.outcome))
            .set("asset_id", Json::str(&asset.asset_id))
            .set("wallet_balance_1e6", Json::str(shares.to_string()))
            .set("payout_numerator", if resolved {Json::str(weight.to_string())} else {Json::Null}));
    }
    if resolved && sum != denominator {
        return Err(invalid("inconsistent contract payout partition"));
    }
    Ok(Json::object().set("schema", Json::str("myrmeon-polymarket-resolution/1"))
        .set("status", Json::str(if resolved { "PAYOUT_DETERMINED" } else { "UNRESOLVED" }))
        .set("market_id", Json::str(&outcomes[0].market_id))
        .set("condition", Json::str(format!("{condition:#x}")))
        .set("version", Json::str(outcomes[0].version.as_str()))
        .set("wallet", Json::str(format!("{wallet:#x}")))
        .set("finalized_block", Json::str(format!("{block_hash:#x}")))
        .set("balance_ledger", Json::str(ledger))
        .set("redemption_scope", Json::str(match outcomes[0].version {
            MarketVersion::Ctf => "FULL_WALLET_CONDITION",
            MarketVersion::PositionManager => "EXACT_OUTCOME_QUANTITY",
        }))
        .set("payout_denominator", Json::str(denominator.to_string()))
        .set("outcomes", Json::array(rows)))
}

#[derive(Clone, Copy)]
pub enum PositionOperation {
    SplitPair(u128),
    MergePair(u128),
    RedeemExact(u128),
    RedeemFullCondition,
}

pub struct PositionCall {
    pub to: Address,
    pub data: Vec<u8>,
}

pub(super) use super::v2_condition;

pub fn prepare(asset: &OutcomeAsset, operation: PositionOperation) -> Result<PositionCall> {
    use PositionOperation::*;
    let route = asset.route()?;
    if asset.outcome_count != 2 || asset.outcome_index > 1 {
        return Err(invalid(
            "binary position operation requires a two-outcome market",
        ));
    }
    if matches!(operation, SplitPair(0) | MergePair(0) | RedeemExact(0)) {
        return Err(invalid("zero position-operation amount"));
    }
    let condition: B256 = asset
        .condition
        .parse()
        .map_err(|_| invalid("invalid Gamma condition"))?;
    let to = route
        .position_operations
        .parse()
        .map_err(|_| invalid("invalid position target"))?;
    let collateral: Address = COLLATERAL
        .parse()
        .map_err(|_| invalid("invalid collateral address"))?;
    let index = asset.outcome_index;
    let partition = vec![U256::from(1), U256::from(2)];
    let data=match asset.version {
        MarketVersion::PositionManager => {
            // This API returns a bytes32 zero-padded condition. The V2 Router accepts
            // its bytes31 prefix. Refuse inconsistent ledger or asset information.
            let id = v2_condition(asset)?;
            match operation {
                SplitPair(n)=>splitCall{conditionId:id,amount:U256::from(n)}.abi_encode(),
                MergePair(n)=>mergeCall{conditionId:id,amount:U256::from(n)}.abi_encode(),
                RedeemExact(n)=>redeemCall{conditionId:id,outcomeIndex:U256::from(index),amount:U256::from(n)}.abi_encode(),
                RedeemFullCondition=>return Err(invalid("V2 redemption requires a witnessed exact amount")),
            }
        }
        MarketVersion::Ctf => match operation {
            SplitPair(n)=>splitPositionCall{collateralToken:collateral,parentCollectionId:B256::ZERO,conditionId:condition,partition,amount:U256::from(n)}.abi_encode(),
            MergePair(n)=>mergePositionsCall{collateralToken:collateral,parentCollectionId:B256::ZERO,conditionId:condition,partition,amount:U256::from(n)}.abi_encode(),
            // The bound CTF collateral adapters read and transfer both wallet balances.
            // An index-set subset cannot scope their effects to the selected outcome.
            RedeemFullCondition=>redeemPositionsCall{collateralToken:collateral,parentCollectionId:B256::ZERO,conditionId:condition,
                indexSets:partition}.abi_encode(),
            RedeemExact(_)=>return Err(invalid("CTF collateral adapter redeems the wallet's full condition; partial amount cannot be encoded")),
        },
    };
    Ok(PositionCall { to, data })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{address, b256, hex};

    fn observe(version: MarketVersion, weights: [u64; 2], denominator: u64) -> Result<Json> {
        observe_pair(version, weights, denominator, |_| {})
    }

    fn observe_pair(version: MarketVersion, weights: [u64; 2], denominator: u64,
                    change: impl FnOnce(&mut [OutcomeAsset; 2])) -> Result<Json> {
        let block = b256!("1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef");
        let wallet = address!("0000000000000000000000000000000000000001");
        let condition = B256::new(std::array::from_fn(|i| u8::from(i == 0)));
        let mut outcomes = [0, 1].map(|index| {
            let mut token = condition.0;
            token[31] = index as u8;
            OutcomeAsset {
                market_id: "binary".into(),
                condition: format!("{condition:#x}"),
                asset_id: match version {
                    MarketVersion::Ctf => super::super::ctf_redemption::position_id(
                        super::super::ctf_redemption::USDCE, B256::repeat_byte(1 << index),
                    ),
                    MarketVersion::PositionManager => U256::from_be_bytes(token),
                }.to_string(),
                instrument: myrmeon_core::ids::InstrumentId::new(if index == 0 { "pm.yes" } else { "pm.no" }).unwrap(),
                outcome: if index == 0 { "Yes" } else { "No" }.into(),
                outcome_index: index,
                outcome_count: 2,
                version,
                negative_risk: Some(false),
            }
        });
        change(&mut outcomes);
        observe_resolution(&outcomes, wallet, |method, params| {
            match method {
                "eth_chainId" => return Ok(Json::str("0x89")),
                "eth_getBlockByNumber" => {
                    assert_eq!(params[0].as_str(), Some("finalized"));
                    return Ok(Json::object().set("hash", Json::str(format!("{block:#x}"))));
                }
                "eth_call" => {}
                _ => panic!("unexpected RPC method"),
            }
            assert_eq!(params[1].str_field("blockHash")?, format!("{block:#x}"));
            assert_eq!(params[1].get("requireCanonical").and_then(Json::as_bool), Some(true));
            let data = hex::decode(&params[0].str_field("data")?[2..]).unwrap();
            if data.starts_with(&getCollectionIdCall::SELECTOR) {
                assert_eq!(version, MarketVersion::Ctf);
                assert_eq!(params[0].str_field("to")?, version.position_ledger());
                let args = getCollectionIdCall::abi_decode_validate(&data).unwrap();
                assert_eq!((args.parent, args.conditionId), (B256::ZERO, condition));
                let side = u8::try_from(args.indexSet).unwrap();
                assert!(matches!(side, 1 | 2));
                return Ok(Json::str(format!("{:#x}", B256::repeat_byte(side))));
            }
            if data.starts_with(&hasResultCall::SELECTOR) {
                assert_eq!(version, MarketVersion::PositionManager);
                assert_eq!(params[0].str_field("to")?, "0x0000000000000000000000000000000000000002");
                return Ok(Json::str(format!("0x{:064x}", u8::from(weights != [0, 0]))));
            }
            assert_eq!(params[0].str_field("to")?, version.position_ledger());
            let amount = if data.starts_with(&moduleByIdCall::SELECTOR) {
                assert_eq!(version, MarketVersion::PositionManager);
                2
            } else if data.starts_with(&balanceOfCall::SELECTOR) {
                let args = balanceOfCall::abi_decode_validate(&data).unwrap();
                assert_eq!(args.owner, wallet);
                1_000_000
            } else if data.starts_with(&payoutDenominatorCall::SELECTOR) {
                assert_eq!(version, MarketVersion::Ctf);
                assert_eq!(payoutDenominatorCall::abi_decode_validate(&data).unwrap().conditionId, condition);
                denominator
            } else if data.starts_with(&payoutNumeratorsCall::SELECTOR) {
                assert_eq!(version, MarketVersion::Ctf);
                let args = payoutNumeratorsCall::abi_decode_validate(&data).unwrap();
                assert_eq!(args.conditionId, condition);
                weights[usize::try_from(args.index).unwrap()]
            } else {
                assert_eq!(version, MarketVersion::PositionManager);
                let args = getPayoutCall::abi_decode_validate(&data).unwrap();
                assert_eq!(args.amount, U256::from(1_000_000));
                weights[usize::from(args.positionId.to_be_bytes::<32>()[31])]
            };
            Ok(Json::str(format!("0x{}", hex::encode(U256::from(amount).to_be_bytes::<32>()))))
        })
    }

    #[test]
    fn unresolved_pair_cannot_mix_position_manager_conditions() {
        let inspect = |change: fn(&mut [OutcomeAsset; 2])| {
            observe_pair(MarketVersion::PositionManager, [0, 0], 1_000_000, change)
        };
        assert!(inspect(|o| o[1].outcome_index = 0).is_err());
        assert!(inspect(|o| o[1].version = MarketVersion::Ctf).is_err());
        assert!(inspect(|o| {
            let mut other = [0; 32];
            other[0] = 2;
            o[1].condition = format!("{:#x}", B256::from(other));
            other[31] = 1;
            o[1].asset_id = U256::from_be_bytes(other).to_string();
        }).is_err());
        assert_eq!(inspect(|o| o.reverse()).unwrap(), inspect(|_| {}).unwrap());
    }

    #[test]
    fn reads_finalized_fractional_and_zero_outcome_payouts() {
        for (version, denominator) in [(MarketVersion::Ctf, 4), (MarketVersion::PositionManager, 1_000_000)] {
            let partial = observe(version, [denominator / 4, denominator * 3 / 4], denominator).unwrap();
            assert_eq!(partial.str_field("status").unwrap(), "PAYOUT_DETERMINED");
            let partial_outcomes = partial.get("outcomes").unwrap().as_array().unwrap();
            assert_eq!(partial_outcomes[0].str_field("payout_numerator").unwrap(), (denominator / 4).to_string());
            assert_eq!(partial_outcomes[0].str_field("wallet_balance_1e6").unwrap(), "1000000");
            let zero = observe(version, [0, denominator], denominator).unwrap();
            assert_eq!(zero.str_field("status").unwrap(), "PAYOUT_DETERMINED");
            assert_eq!(zero.get("outcomes").unwrap().as_array().unwrap()[0].str_field("payout_numerator").unwrap(), "0");
            assert!(observe(version, [1, denominator], denominator).is_err());
        }
        assert_eq!(observe(MarketVersion::Ctf, [0, 0], 0).unwrap().str_field("status").unwrap(), "UNRESOLVED");
        assert_eq!(observe(MarketVersion::PositionManager, [0, 0], 1_000_000).unwrap()
            .str_field("status").unwrap(), "UNRESOLVED");
    }
}
