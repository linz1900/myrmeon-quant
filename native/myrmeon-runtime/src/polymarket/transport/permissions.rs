//! Read-only exchange allowance checks and controlled Polygon/CLOB evidence.
//! No approval writes, permission cache, account grants or LIVE policy selection.
use super::*;
use crate::polymarket::{
    route::{Route, COLLATERAL},
    wallet::parse_address,
    MarketVersion,
};
use alloy_primitives::U256;
use alloy_sol_types::{sol, SolCall};

sol! {
    function allowance(address account, address spender) external view returns (uint256);
    function isApprovedForAll(address account, address operator) external view returns (bool);
}

#[derive(Clone, Copy)]
enum Policy {
    Finite,
    Maximum,
    Unconfirmed,
}

impl Policy {
    fn controlled() -> Self {
        // Exercise the historical finite regime only in the existing
        // controlled fixture build. The normal local path cannot opt in.
        if cfg!(feature = "capital-controlled-fixtures") {
            match std::env::var("MYRMEON_LOOPBACK_PUSD_POLICY").as_deref() {
                Ok("finite") => return Self::Finite,
                Ok("maximum") => return Self::Maximum,
                _ => {}
            }
        }
        Self::Unconfirmed
    }

    fn require(self, units: U256, required: u128, shortfall: PlacementRefusal) -> PreparationResult<()> {
        if units < U256::from(required) {
            return Err(shortfall.into());
        }
        if units != U256::MAX && !matches!(self, Self::Finite) {
            // A finite amount can cover this order even when its permission
            // regime is unconfirmed. Never describe this as a shortfall.
            return Err(PlacementRefusal::AllowancePolicyUnmet.into());
        }
        Ok(())
    }
}

/// LIVE checks only the routed exchange. Never infer a shortfall from a
/// missing, malformed or ambiguously duplicated response.
pub(super) fn verify_exchange(snapshot: &Json, exchange: &str, required: u128) -> PreparationResult<()> {
    let allowances = field(snapshot, "allowances")?.as_object().ok_or_else(|| invalid("invalid CLOB allowances"))?;
    let mut entries = allowances.iter().filter(|(address, _)| address.eq_ignore_ascii_case(exchange));
    let value = entries.next().and_then(|(_, value)| value.as_str())
        .ok_or_else(|| invalid("exchange allowance missing"))?;
    if entries.next().is_some() || value.is_empty() || !value.bytes().all(|c| c.is_ascii_digit()) {
        return Err(invalid("invalid CLOB allowance").into());
    }
    let allowance = U256::from_str_radix(value, 10).map_err(|_| invalid("invalid CLOB allowance"))?;
    if allowance < U256::from(required) {
        return Err(PlacementRefusal::ExchangeAllowanceInsufficient.into());
    }
    Ok(())
}

fn units(value: &Json) -> Result<U256> {
    let invalid_units = || invalid("invalid local CLOB base units");
    let decimal = value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 78
                && (s.len() == 1 || !s.starts_with('0'))
                && s.bytes().all(|b| b.is_ascii_digit())
        })
        .ok_or_else(invalid_units)?;
    U256::from_str_radix(decimal, 10).map_err(|_| invalid_units())
}

struct Check {
    owner: Address,
    exchange: Address,
    adapter: Option<Address>,
    ledger: Address,
}

impl Check {
    fn new(owner: Address, claim: &OutcomeAsset, route: &Route) -> Result<Self> {
        // The synthetic CTF peer uses its registered split/merge adapter.
        // The V2 position router and legacy redemption holder are not spenders.
        let negative_ctf = claim.version == MarketVersion::Ctf && claim.negative_risk == Some(true);
        Ok(Self {
            owner,
            exchange: parse_address(route.exchange)?,
            adapter: negative_ctf
                .then(|| parse_address(route.position_operations))
                .transpose()?,
            ledger: parse_address(route.ledger)?,
        })
    }

    fn verify(
        &self,
        side: Side,
        required: u128,
        policy: Policy,
        snapshot: &Json,
        mut read: impl FnMut(Address, Vec<u8>) -> Result<U256>,
    ) -> PreparationResult<()> {
        snapshot.config_fields("local CLOB balance-allowance", &["balance", "allowances"])?;
        // Balances belong to the separate resource check. They cannot prove
        // a permission. A case alias must not choose the first of two values.
        let _balance = units(field(snapshot, "balance")?)?;
        let mut amounts = BTreeMap::new();
        for (address, value) in field(snapshot, "allowances")?
            .as_object()
            .ok_or_else(|| invalid("invalid local CLOB allowances"))?
        {
            if amounts
                .insert(parse_address(address)?, units(value)?)
                .is_some()
            {
                return Err(invalid("ambiguous local CLOB allowance").into());
            }
        }
        if required == 0 {
            return Err(invalid("empty controlled order").into());
        }
        match side {
            Side::Buy => {
                let exchange = amounts
                    .get(&self.exchange)
                    .ok_or_else(|| invalid("exchange allowance missing"))?;
                policy.require(*exchange, required, PlacementRefusal::ExchangeAllowanceInsufficient)?;
                if let Some(spender) = self.adapter {
                    let approved = match amounts.get(&spender) {
                        Some(value) => *value,
                        None => read(
                            parse_address(COLLATERAL)?,
                            allowanceCall {
                                account: self.owner,
                                spender,
                            }
                            .abi_encode(),
                        )?,
                    };
                    policy.require(approved, required, PlacementRefusal::AdapterAllowanceInsufficient)?;
                }
            }
            Side::Sell => {
                for operator in [Some(self.exchange), self.adapter].into_iter().flatten() {
                    // A numerical amount is never ERC-1155 operator evidence.
                    // An explicit denial cannot be repaired by a second read.
                    if amounts.get(&operator) == Some(&U256::ZERO) {
                        return Err(PlacementRefusal::OutcomeOperatorNotApproved.into());
                    }
                    let approved = read(
                        self.ledger,
                        isApprovedForAllCall {
                            account: self.owner,
                            operator,
                        }
                        .abi_encode(),
                    )?;
                    if approved == U256::ZERO {
                        return Err(PlacementRefusal::OutcomeOperatorNotApproved.into());
                    }
                    if approved != U256::ONE {
                        return Err(invalid("invalid operator approval").into());
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) fn verify(
    client: &Client,
    claim: &OutcomeAsset,
    route: &Route,
    side: Side,
    required: u128,
    snapshot: &Json,
) -> PreparationResult<()> {
    if client.live {
        return Err(invalid("controlled permission check outside loopback").into());
    }
    let polygon = Polygon {
        agent: &client.rpc,
        url: &client.rpc_url,
    };
    Check::new(client.wallet.funder, claim, route)?.verify(
        side,
        required,
        Policy::controlled(),
        snapshot,
        |to, data| polygon.controlled_permission(to, data),
    )
}

#[cfg(test)]
mod tests {
    use super::super::tests::claim;
    use super::*;

    fn snapshot(rows: Json) -> Json {
        Json::object()
            .set("balance", Json::str("900000000"))
            .set("allowances", rows)
    }

    fn refusal(result: PreparationResult<()>) -> Option<PlacementRefusal> {
        result.unwrap_err().0.get_ref()?.downcast_ref::<PlacementRefusal>().copied()
    }

    #[test]
    fn placement_refusal_requires_an_unambiguous_exchange_amount() {
        let exchange = claim(true).route().unwrap().exchange;
        let row = |value| Json::object().set(exchange, Json::str(value));
        let check = |rows| verify_exchange(&snapshot(rows), exchange, 10);
        assert!(check(row("10")).is_ok());
        assert_eq!(refusal(check(row("9"))), Some(PlacementRefusal::ExchangeAllowanceInsufficient));
        for rows in [Json::object(), row(""), row("invalid"), row("0").set(exchange.to_ascii_lowercase(), Json::str("10"))] {
            assert_eq!(refusal(check(rows)), None);
        }
    }

    #[test]
    fn controlled_permission_requires_the_exact_spender_and_policy() {
        let mut asset = claim(true);
        let funder = Address::repeat_byte(0x55);
        let route = asset.route().unwrap();
        let check = Check::new(funder, &asset, &route).unwrap();
        let verify = |rows, policy| {
            check.verify(Side::Buy, 5_500_000, policy, &snapshot(rows), |_, _| {
                panic!("standard CTF needs no adapter")
            })
        };
        let entry = |amount: &str| Json::object().set(route.exchange, Json::str(amount));
        let max = U256::MAX.to_string();
        assert!(verify(entry("5500000"), Policy::Finite).is_ok());
        assert_eq!(refusal(verify(entry("5499999"), Policy::Finite)), Some(PlacementRefusal::ExchangeAllowanceInsufficient));
        assert_eq!(refusal(verify(entry("0"), Policy::Unconfirmed)), Some(PlacementRefusal::ExchangeAllowanceInsufficient));
        assert_eq!(refusal(verify(entry("5500000"), Policy::Unconfirmed)), Some(PlacementRefusal::AllowancePolicyUnmet));
        assert!(verify(entry("5500000"), Policy::Maximum).is_err());
        assert!(verify(entry(&max), Policy::Maximum).is_ok());
        assert!(verify(entry(&max), Policy::Unconfirmed).is_ok());
        assert_eq!(refusal(verify(Json::object(), Policy::Finite)), None);
        assert!(verify(
            entry(&max).set(route.exchange.to_ascii_lowercase(), Json::str("0")),
            Policy::Maximum
        )
        .is_err());
        for value in [
            "",
            "0x55",
            "1e8",
            "+5500000",
            "05500000",
            &format!("{max}0"),
        ] {
            assert_eq!(refusal(verify(entry(value), Policy::Finite)), None);
        }

        asset.negative_risk = None;
        assert!(asset.route().is_err());
        asset.negative_risk = Some(true);
        let route = asset.route().unwrap();
        let check = Check::new(funder, &asset, &route).unwrap();
        let rows = Json::object().set(route.exchange, Json::str(&max));
        for approved in [U256::ZERO, U256::MAX] {
            let result = check.verify(
                Side::Buy,
                5_500_000,
                Policy::Unconfirmed,
                &snapshot(rows.clone()),
                |to, data| {
                    assert_eq!(to, parse_address(COLLATERAL).unwrap());
                    assert_eq!(
                        data,
                        allowanceCall {
                            account: funder,
                            spender: parse_address(route.position_operations).unwrap()
                        }
                        .abi_encode()
                    );
                    Ok(approved)
                },
            );
            if approved == U256::MAX {
                assert!(result.is_ok());
            } else {
                assert_eq!(refusal(result), Some(PlacementRefusal::AdapterAllowanceInsufficient));
            }
        }
        let denied = snapshot(rows.set(route.position_operations, Json::str("0")));
        assert!(check
            .verify(Side::Buy, 1, Policy::Finite, &denied, |_, _| panic!(
                "never override denial"
            ))
            .is_err());
    }

    #[test]
    fn controlled_permission_rechecks_each_outcome_operator_after_revocation() {
        let owner = Address::repeat_byte(0x22);
        for (ctf, negative) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut asset = claim(ctf);
            asset.negative_risk = Some(negative);
            let route = asset.route().unwrap();
            let check = Check::new(owner, &asset, &route).unwrap();
            let value =
                snapshot(Json::object().set(route.exchange, Json::str(U256::MAX.to_string())));
            let mut operators = vec![parse_address(route.exchange).unwrap()];
            if ctf && negative {
                operators.push(parse_address(route.position_operations).unwrap());
            }
            for denied in [None, Some(0), Some(operators.len() - 1)] {
                let mut index = 0;
                let result = check.verify(
                    Side::Sell,
                    10_000_000,
                    Policy::Unconfirmed,
                    &value,
                    |ledger, data| {
                        assert_eq!(
                            ledger,
                            parse_address(asset.version.position_ledger()).unwrap()
                        );
                        assert_eq!(
                            data,
                            isApprovedForAllCall {
                                account: owner,
                                operator: operators[index]
                            }
                            .abi_encode()
                        );
                        index += 1;
                        Ok(if Some(index - 1) == denied {
                            U256::ZERO
                        } else {
                            U256::ONE
                        })
                    },
                );
                assert_eq!(index, denied.map_or(operators.len(), |i| i + 1));
                if denied.is_none() {
                    assert!(result.is_ok());
                } else {
                    assert_eq!(refusal(result), Some(PlacementRefusal::OutcomeOperatorNotApproved));
                }
            }
            assert_eq!(refusal(check.verify(Side::Sell, 1, Policy::Finite, &value, |_, _| Ok(U256::MAX))), None);
            assert!(check
                .verify(Side::Sell, 1, Policy::Finite, &value, |_, _| Err(invalid(
                    "stale peer"
                )))
                .is_err());
        }
    }
}
