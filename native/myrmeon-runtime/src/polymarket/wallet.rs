use alloy_primitives::{address, b256, keccak256, Address, B256, U256};
use alloy_sol_types::{sol, SolCall};
use myrmeon_core::{error::Result, json::Json};
use std::time::Duration;
use super::invalid;

const PROXY_FACTORY: Address = address!("ab45c5a4b0c941a2f231c04c3f49182e1a254052");
const PROXY_IMPLEMENTATION: Address = address!("44e999d5c2f66ef0861317f9a4805ac2e90aeb4f");
const SAFE_FACTORY: Address = address!("aacfeea03eb1561c4e67d661e40682bd20e3541b");
const SAFE_INIT: B256 = b256!("2bce2127ff07fb632d16c8347c4ebf501f4841168bed00d9e6ef715ddb6fcecf");
const DEPOSIT_FACTORY: Address = address!("00000000000fb5c9adea0298d729a0cb3823cc07");
const DEPOSIT_IMPLEMENTATION: Address = address!("58ca52ebe0dadfdf531cde7062e76746de4db1eb");
const DEPOSIT_BEACON: Address = address!("7a18edfe055488a3128f01f563e5b479d92ffc3a");
const DEFAULT_RPC: &str = "https://polygon.drpc.org";

sol! {
    function owner() returns (address);
    function getOwners() returns (address[]);
    function getThreshold() returns (uint256);
    interface Erc20 {
        function balanceOf(address account) returns (uint256);
    }
    interface Erc1155 {
        function balanceOf(address account, uint256 id) returns (uint256);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind { Eoa = 0, Proxy = 1, Safe = 2, Deposit = 3 }

impl Kind {
    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "EOA" => Ok(Self::Eoa),
            "POLY_PROXY" => Ok(Self::Proxy),
            "GNOSIS_SAFE" => Ok(Self::Safe),
            "POLY_1271" => Ok(Self::Deposit),
            _ => Err(invalid("UNSUPPORTED_POLYMARKET_WALLET_TYPE")),
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Eoa => "EOA",
            Self::Proxy => "POLY_PROXY",
            Self::Safe => "GNOSIS_SAFE",
            Self::Deposit => "POLY_1271",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wallet {
    pub signer: Address,
    pub funder: Address,
    pub kind: Kind,
}

impl Wallet {
    pub(crate) fn eoa(signer: Address) -> Self {
        Self { signer, funder: signer, kind: Kind::Eoa }
    }

    pub(crate) fn bind(signer: Address, funder: Address) -> Result<Self> {
        if signer == funder { return Ok(Self::eoa(signer)); }
        candidates(signer).into_iter().find(|wallet| wallet.funder == funder)
            .ok_or_else(|| invalid("POLYMARKET_WALLET_NOT_DERIVED_FROM_SIGNER"))
    }

    pub(crate) fn configured(binding: &Json) -> Result<Self> {
        let funder = parse_address(binding.str_field("account_scope")?)?;
        let signer = binding.get("signer_address").and_then(Json::as_str)
            .map(parse_address).transpose()?.unwrap_or(funder);
        let wallet = Self::bind(signer, funder)?;
        if wallet.kind != Kind::parse(binding.str_field("signature_type")?)? {
            return Err(invalid("POLYMARKET_WALLET_TYPE_MISMATCH"));
        }
        Ok(wallet)
    }

    pub(crate) fn order_signer(self) -> Address {
        if self.kind == Kind::Deposit { self.funder } else { self.signer }
    }

    pub(crate) fn balance_path(self, asset: &str, token: Option<&str>) -> String {
        let mut path = format!("/balance-allowance?asset_type={asset}&signature_type={}", self.kind as u8);
        if let Some(token) = token { path += &format!("&token_id={token}"); }
        path
    }

    pub(crate) fn to_json(self) -> Json {
        Json::object().set("signer_address", Json::str(format!("{:#x}", self.signer)))
            .set("funder_address", Json::str(format!("{:#x}", self.funder)))
            .set("signature_type", Json::str(self.kind.name()))
    }
}

pub(crate) fn parse_address(text: &str) -> Result<Address> {
    text.strip_prefix("0x").filter(|hex| hex.len() == 40)
        .and_then(|_| text.parse::<Address>().ok()).filter(|address| *address != Address::ZERO)
        .ok_or_else(|| invalid("INVALID_POLYMARKET_WALLET_ADDRESS"))
}

fn decode(hex: &str) -> Vec<u8> {
    alloy_primitives::hex::decode(hex).expect("fixed official Polymarket bytecode")
}

fn create2(factory: Address, salt: B256, init: B256) -> Address {
    let bytes = [&[0xff][..], factory.as_slice(), salt.as_slice(), init.as_slice()].concat();
    Address::from_slice(&keccak256(bytes)[12..])
}

fn address_word(address: Address) -> [u8; 32] {
    let mut word = [0; 32];
    word[12..].copy_from_slice(address.as_slice());
    word
}

fn proxy_runtime() -> Vec<u8> {
    [decode("363d3d373d3d3d363d73"), PROXY_IMPLEMENTATION.to_vec(), decode("5af43d82803e903d91602b57fd5bf3")].concat()
}

fn candidates(signer: Address) -> [Wallet; 4] {
    // Constants and constructor layouts match Polymarket/py-sdk environments.py and wallet.py.
    let proxy_init = [decode("3d3d606380380380913d393d73"), PROXY_FACTORY.to_vec(),
        decode("5af4602a57600080fd5b602d8060366000396000f3"), proxy_runtime(),
        decode("52e831dd"), U256::from(32).to_be_bytes::<32>().to_vec(), vec![0; 32]].concat();
    let proxy = create2(PROXY_FACTORY, keccak256(signer), keccak256(proxy_init));
    let safe = create2(SAFE_FACTORY, keccak256(address_word(signer)), SAFE_INIT);
    let args = [address_word(DEPOSIT_FACTORY), address_word(signer)].concat();
    let salt = keccak256(&args);
    let uups = [
        decode("61007d3d8160233d3973"), DEPOSIT_IMPLEMENTATION.to_vec(), decode("6009"),
        decode("5155f3363d3d373d3d363d7f360894a13ba1a3210667c828492db98dca3e2076"),
        decode("cc3735a920a3ca505d382bbc545af43d6000803e6038573d6000fd5b3d6000f3"),
        args.clone(),
    ].concat();
    let beacon = [
        decode("6100923d8160233d3973"), DEPOSIT_BEACON.to_vec(),
        decode("60195155f3363d3d373d3d363d602036600436635c60da"),
        decode("1b60e01b36527fa3f0ad74e5423aebfd80d3ef4346578335a9a72aeaee59ff6c"),
        decode("b3582b35133d50545afa5036515af43d6000803e604d573d6000fd5b3d6000f3"),
        args,
    ].concat();
    [(proxy, Kind::Proxy), (safe, Kind::Safe),
     (create2(DEPOSIT_FACTORY, salt, keccak256(uups)), Kind::Deposit),
     (create2(DEPOSIT_FACTORY, salt, keccak256(beacon)), Kind::Deposit)]
        .map(|(funder, kind)| Wallet { signer, funder, kind })
}

pub(crate) fn public_agent(timeout: Duration) -> Result<ureq::Agent> {
    Ok(ureq::Agent::new_with_config(ureq::config::Config::builder()
        .proxy(crate::exchange_network::http_proxy().map_err(|_| invalid("invalid exchange proxy"))?)
        .max_redirects(0).timeout_global(Some(timeout)).build()))
}

pub(crate) struct Polygon<'a> {
    pub agent: &'a ureq::Agent,
    pub url: &'a str,
}

impl<'a> Polygon<'a> {
    pub(crate) fn production(agent: &'a ureq::Agent, url: &'a str) -> Result<Self> {
        let uri = url.parse::<ureq_proto::http::Uri>().map_err(|_| invalid("INVALID_POLYGON_READ_RPC"))?;
        if uri.scheme_str() != Some("https") || uri.authority().is_none_or(|a| a.as_str().contains('@')) {
            return Err(invalid("HTTPS_POLYGON_READ_RPC_REQUIRED"));
        }
        Ok(Self { agent, url })
    }

    pub(crate) fn default_url() -> String {
        std::env::var("MYRMEON_POLYGON_READ_RPC").unwrap_or_else(|_| DEFAULT_RPC.into())
    }

    pub(crate) fn request(&self, method: &str, params: Vec<Json>) -> Result<Json> {
        self.read(method, params, false)
    }

    pub(super) fn cancel_observation(&self, method: &str, params: Vec<Json>) -> Result<Json> {
        self.read(method, params, true)
    }

    fn read(&self, method: &str, params: Vec<Json>, strict: bool) -> Result<Json> {
        // The only POSTs here are bounded read-only JSON-RPC calls.
        if !matches!(method, "eth_chainId" | "eth_getCode" | "eth_call" | "eth_getTransactionReceipt" | "eth_getBlockByNumber") {
            return Err(invalid("read-only Polygon RPC"));
        }
        self.query(method, params, strict)
    }

    fn is_controlled_endpoint(&self) -> bool {
        self.url.strip_prefix("http://").and_then(|s| s.strip_suffix('/'))
            .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
            .is_some_and(|a| a.ip().is_loopback() && a.port() != 0)
    }

    // Synthetic peer only. A strict read cannot accept an RPC error beside
    // a result, a different chain or an ABI value of the wrong width.
    pub(super) fn controlled_permission(&self, to: Address, data: Vec<u8>) -> Result<U256> {
        if !self.is_controlled_endpoint()
            || self.read("eth_chainId", vec![], true)?.as_str() != Some("0x89")
        {
            return Err(invalid("controlled permission requires local Polygon peer"));
        }
        let call = Json::object().set("to", Json::str(format!("{to:#x}")))
            .set("data", Json::str(format!("0x{}", alloy_primitives::hex::encode(data))));
        let word = self.read("eth_call", vec![call, Json::str("latest")], true)?;
        let bytes = word.as_str().and_then(|s| s.strip_prefix("0x"))
            .filter(|hex| hex.len() == 64)
            .and_then(|hex| alloy_primitives::hex::decode(hex).ok())
            .ok_or_else(|| invalid("invalid local permission result"))?;
        Ok(U256::from_be_slice(&bytes))
    }

    /// A separate loopback-only operation. Production and general purpose
    /// callers retain the existing set of allowed read methods.
    pub(super) fn controlled_logs(&self, filter: Json) -> Result<Json> {
        if !self.is_controlled_endpoint() { return Err(invalid("controlled Polygon logs require loopback")); }
        self.query("eth_getLogs", vec![filter], true)
    }

    /// Fixed event, indexed maker and bounded range. General RPC callers
    /// cannot supply an arbitrary production log filter through this path.
    pub(super) fn production_fill_logs(
        &self, from: u64, through: u64, exchanges: &std::collections::BTreeSet<Address>, maker: Address,
    ) -> Result<Json> {
        use alloy_sol_types::SolEvent;
        let rpc = Self::production(self.agent, self.url)?;
        if through < from || through - from >= 512 || maker == Address::ZERO
            || exchanges.is_empty() || exchanges.len() > 4 || exchanges.contains(&Address::ZERO)
        {
            return Err(invalid("invalid production Polygon fill window"));
        }
        let filter = Json::object()
            .set("fromBlock", Json::str(format!("0x{from:x}")))
            .set("toBlock", Json::str(format!("0x{through:x}")))
            .set("address", Json::array(exchanges.iter().map(|a| Json::str(format!("{a:#x}"))).collect()))
            .set("topics", Json::array(vec![
                Json::str(format!("{:#x}", super::receipt::OrderFilled::SIGNATURE_HASH)),
                Json::Null,
                Json::str(format!("{:#x}", maker.into_word())),
            ]));
        rpc.query("eth_getLogs", vec![filter], true)
    }

    fn query(&self, method: &str, params: Vec<Json>, strict: bool) -> Result<Json> {
        let body = Json::object().set("jsonrpc", Json::str("2.0")).set("id", Json::int(1))
            .set("method", Json::str(method)).set("params", Json::array(params));
        let mut response = self.agent.post(self.url).header("Content-Type", "application/json")
            .send(body.canonical_string().as_bytes())
            .map_err(|_| invalid("POLYGON_READ_RPC_UNAVAILABLE"))?;
        if strict && response.status().as_u16() != 200 {
            return Err(invalid("UNBOUND_POLYGON_RESPONSE"));
        }
        let text = response.body_mut().with_config().limit(1_048_576).read_to_string()
            .map_err(|_| invalid("POLYGON_READ_RPC_UNAVAILABLE"))?;
        let reply = Json::parse(&text)?;
        // Only a bound, error-only log response can describe a provider
        // capability. Never turn a malformed reply or a timeout into absence.
        if let Some(error) = reply.get("error").filter(|_| method == "eth_getLogs" && strict) {
            reply.config_fields("log RPC failure", &["jsonrpc", "id", "error"])?;
            if reply.int_field("id")? != 1 || reply.str_field("jsonrpc")? != "2.0" {
                return Err(invalid("UNBOUND_POLYGON_RESPONSE"));
            }
            let message = error.str_field("message")?.to_ascii_lowercase();
            return Err(invalid(match error.int_field("code")? {
                -32601 | -32004 if !message.trim().is_empty() => "LOG_METHOD_UNAVAILABLE",
                -32602 | -32005 | -32000 if ["block range", "block limit", "too many blocks", "too many results"]
                    .iter().any(|word| message.contains(word)) => "LOG_RANGE_LIMIT",
                _ => "POLYGON_READ_REJECTED",
            }));
        }
        if strict {
            reply.config_fields("cancel receipt", &["jsonrpc", "id", "result"])?;
        }
        if reply.int_field("id")? != 1 || reply.str_field("jsonrpc")? != "2.0" {
            return Err(invalid("UNBOUND_POLYGON_RESPONSE"));
        }
        reply.get("result").cloned().ok_or_else(|| invalid("POLYGON_READ_REJECTED"))
    }

    pub(crate) fn check_chain(&self) -> Result<()> {
        if self.request("eth_chainId", vec![])?.as_str() != Some("0x89") {
            return Err(invalid("POLYGON_MAINNET_REQUIRED"));
        }
        Ok(())
    }

    fn call(&self, to: Address, data: Vec<u8>) -> Result<Vec<u8>> {
        let query = Json::object().set("to", Json::str(format!("{to:#x}")))
            .set("data", Json::str(format!("0x{}", alloy_primitives::hex::encode(data))));
        self.hex_request("eth_call", query)
    }

    fn hex_request(&self, method: &str, query: Json) -> Result<Vec<u8>> {
        let value = self.request(method, vec![query, Json::str("latest")])?;
        value.as_str().and_then(|data| data.strip_prefix("0x"))
            .and_then(|hex| alloy_primitives::hex::decode(hex).ok())
            .ok_or_else(|| invalid("INVALID_POLYGON_HEX_RESULT"))
    }

    fn deployed_and_authorized(&self, wallet: Wallet) -> Result<bool> {
        let code = self.hex_request("eth_getCode", Json::str(format!("{:#x}", wallet.funder)))?;
        if code.is_empty() { return Ok(false); }
        let allowed = match wallet.kind {
            Kind::Eoa => false,
            Kind::Proxy => code == proxy_runtime(),
            Kind::Safe => {
                let owners = self.call(wallet.funder, getOwnersCall {}.abi_encode())?;
                let threshold = self.call(wallet.funder, getThresholdCall {}.abi_encode())?;
                getOwnersCall::abi_decode_returns_validate(&owners).ok().as_deref() == Some(&[wallet.signer])
                    && getThresholdCall::abi_decode_returns_validate(&threshold).ok() == Some(U256::ONE)
            }
            Kind::Deposit => {
                let owner = self.call(wallet.funder, ownerCall {}.abi_encode())?;
                ownerCall::abi_decode_returns_validate(&owner).ok() == Some(wallet.signer)
            }
        };
        if !allowed { return Err(invalid("POLYMARKET_WALLET_AUTHORITY_UNVERIFIED")); }
        Ok(true)
    }

    pub(crate) fn verify(&self, wallet: Wallet) -> Result<()> {
        if wallet.kind != Kind::Eoa {
            self.check_chain()?;
            if !self.deployed_and_authorized(wallet)? {
                return Err(invalid("POLYMARKET_WALLET_NOT_DEPLOYED"));
            }
        }
        Ok(())
    }

    pub(crate) fn discover(&self, signer: Address) -> Result<Wallet> {
        self.check_chain()?;
        let mut active = Vec::new();
        for wallet in candidates(signer) {
            if self.deployed_and_authorized(wallet)? { active.push(wallet); }
        }
        match active.as_slice() {
            [] => Ok(Wallet::eoa(signer)),
            [wallet] => Ok(*wallet),
            _ => Err(invalid("POLYMARKET_FUNDING_WALLET_SELECTION_REQUIRED")),
        }
    }

    pub(crate) fn finalized_units(&self,wallet: Wallet,asset:Option<&super::OutcomeAsset>,block:&str)->Result<U256>{
        let (to,data)=if let Some(asset)=asset{
            let id=asset.asset_id.parse::<U256>().map_err(|_| invalid("invalid asset id"))?;
            (parse_address(asset.version.position_ledger())?,Erc1155::balanceOfCall{account:wallet.funder,id}.abi_encode())
        }else{(parse_address(super::route::COLLATERAL)?,Erc20::balanceOfCall{account:wallet.funder}.abi_encode())};
        let query=Json::object().set("to",Json::str(format!("{to:#x}"))).set("data",Json::str(format!("0x{}",alloy_primitives::hex::encode(data))));
        let value=self.read("eth_call",vec![query,Json::str(block)],true)?;
        value.as_str().filter(|v|v.len()==66 && v.starts_with("0x")).and_then(|v|v.parse::<U256>().ok()).ok_or_else(||invalid("unverified token balance"))
    }

    pub(crate) fn collateral(&self, wallet: Wallet) -> Result<U256> {
        let token = parse_address(super::route::COLLATERAL)?;
        let bytes = self.call(token, Erc20::balanceOfCall { account: wallet.funder }.abi_encode())?;
        Erc20::balanceOfCall::abi_decode_returns_validate(&bytes).map_err(|_| invalid("INVALID_POLYGON_COLLATERAL_BALANCE"))
    }

    pub(crate) fn position(&self, wallet: Wallet, asset: &super::OutcomeAsset) -> Result<U256> {
        let id = asset.asset_id.parse::<U256>().map_err(|_| invalid("invalid claim asset id"))?;
        let contract = parse_address(asset.version.position_ledger())?;
        let bytes = self.call(contract, Erc1155::balanceOfCall { account: wallet.funder, id }.abi_encode())?;
        Erc1155::balanceOfCall::abi_decode_returns_validate(&bytes).map_err(|_| invalid("INVALID_POLYGON_OUTCOME_BALANCE"))
    }
}
