//! Bounded discovery by exchange and indexed wallet. This is a
//! second index into the same canonical receipts, never a settlement source.
use super::*;
use crate::polymarket::receipt::{self, NativeLog, OrderFilled};
use alloy_sol_types::SolEvent;

const BLOCKS: u64 = 2048;

#[derive(PartialEq, Eq)]
struct Indexed {
    tx: B256,
    block: B256,
    log: NativeLog,
}

type Rows = BTreeMap<ChainPosition, Indexed>;

pub(super) struct Window {
    from: u64,
    through: u64,
    hash: B256,
    filter: Json,
    rows: Rows,
    indexed: bool,
    checked: usize,
    missing_from_logs: usize,
    missing_from_trades: usize,
}

fn anchor(value: &Json) -> Result<(u64, B256)> {
    let height = receipt::number(value, "number")?;
    let hash = receipt::hash(value, "hash")?;
    if hash == B256::ZERO || height == 0 {
        return Err(gap());
    }
    Ok((height, hash))
}

fn finalized(rpc: &Polygon<'_>) -> Result<Json> {
    rpc.cancel_observation(
        "eth_getBlockByNumber",
        vec![Json::str("finalized"), Json::Bool(false)],
    )
}

fn parse(
    rows: &Json,
    from: u64,
    through: u64,
    hash: B256,
    wallet: Address,
    exchanges: &BTreeSet<Address>,
) -> Result<Rows> {
    let rows = rows.as_array().ok_or_else(gap)?;
    if rows.len() > MAX_FILLS {
        return Err(gap());
    }
    let mut found = Rows::new();
    for raw in rows {
        let height = receipt::number(raw, "blockNumber")?;
        let block = receipt::hash(raw, "blockHash")?;
        let tx = receipt::hash(raw, "transactionHash")?;
        if !(from..=through).contains(&height)
            || height == 0
            || block == B256::ZERO
            || tx == B256::ZERO
            || (height == through && block != hash)
        {
            return Err(gap());
        }
        let log = NativeLog::parse(raw, tx, block, height)?;
        if !exchanges.contains(&log.emitter)
            || log.topics.first() != Some(&OrderFilled::SIGNATURE_HASH)
        {
            return Err(gap());
        }
        let fill = receipt::decode::<OrderFilled>(&log.topics, &log.data)?;
        if fill.maker != wallet
            || fill.orderHash == B256::ZERO
            || found
                .insert((height, log.index), Indexed { tx, block, log })
                .is_some()
        {
            return Err(gap());
        }
    }
    Ok(found)
}

// A provider may only accept a smaller block range. Read contiguous
// chunks under the original finalized head with a finite request budget.
// A partially observed window must never degrade to an unavailable index.
fn chunks(
    from: u64,
    through: u64,
    initial: u64,
    mut read: impl FnMut(u64, u64) -> Result<Json>,
) -> Result<Json> {
    let mut logs = Vec::new();
    let mut cursor = from;
    let mut width = initial;
    for _ in 0..40 {
        let last = through.min(cursor.saturating_add(width - 1));
        let chunk = match read(cursor, last) {
            Err(e) if e == invalid("LOG_RANGE_LIMIT") && width > 64 => {
                width /= 2;
                continue;
            }
            Err(e) if cursor != from && e == invalid("LOG_METHOD_UNAVAILABLE") => return Err(gap()),
            result => result?,
        };
        for row in chunk.as_array().ok_or_else(gap)? {
            if logs.len() >= MAX_FILLS || !(cursor..=last).contains(&receipt::number(row, "blockNumber")?) {
                return Err(gap());
            }
            logs.push(row.clone());
        }
        if last == through {
            return Ok(Json::array(logs));
        }
        cursor = last + 1;
    }
    Err(gap())
}

fn scan(
    client: &Client,
    rpc: &Polygon<'_>,
    filter: &Json,
    exchanges: &BTreeSet<Address>,
    from: u64,
    through: u64,
    hash: B256,
) -> Result<Rows> {
    let maker = client.wallet.funder;
    let logs = chunks(from, through, if client.live { 512 } else { BLOCKS }, |start, last| {
        if client.live {
            rpc.production_fill_logs(start, last, exchanges, maker)
        } else {
            rpc.controlled_logs(filter.clone()
                .set("fromBlock", Json::str(format!("0x{start:x}")))
                .set("toBlock", Json::str(format!("0x{last:x}"))))
        }
    })?;
    parse(&logs, from, through, hash, maker, exchanges)
}

impl Window {
    pub(super) fn begin(
        client: &Client,
        exchanges: &BTreeSet<Address>,
        cache: &mut WitnessCache,
        reserved_review: bool,
    ) -> Result<Self> {
        if exchanges.is_empty() || client.wallet.funder == Address::ZERO {
            return Err(gap());
        }
        let rpc = Polygon {
            agent: &client.rpc,
            url: &client.rpc_url,
        };
        let chain = rpc.cancel_observation("eth_chainId", vec![])?;
        if chain.as_str() != Some("0x89") {
            return Err(gap());
        }
        let head = finalized(&rpc)?;
        let (through, hash) = anchor(&head)?;
        let from = through.saturating_sub(BLOCKS - 1);
        let filter = Json::object()
            .set("fromBlock", Json::str(format!("0x{from:x}")))
            .set("toBlock", Json::str(format!("0x{through:x}")))
            .set(
                "address",
                Json::array(
                    exchanges
                        .iter()
                        .map(|a| Json::str(format!("{a:#x}")))
                        .collect(),
                ),
            )
            .set(
                "topics",
                Json::array(vec![
                    Json::str(format!("{:#x}", OrderFilled::SIGNATURE_HASH)),
                    Json::Null,
                    Json::str(format!("{:#x}", client.wallet.funder.into_word())),
                ]),
            );
        let (rows, indexed) = match scan(client, &rpc, &filter, exchanges, from, through, hash) {
            Ok(rows) => (rows, true),
            Err(e) if reserved_review && e == invalid("LOG_METHOD_UNAVAILABLE") => (Rows::new(), false),
            Err(e) => return Err(e),
        };
        cache.chain = Some(chain);
        cache.finalized = Some(head);
        Ok(Self {
            from,
            through,
            hash,
            filter,
            rows,
            indexed,
            checked: 0,
            missing_from_logs: 0,
            missing_from_trades: 0,
        })
    }

    pub(super) fn indexed(&self) -> bool {
        self.indexed
    }

    pub(super) fn height(&self) -> u64 {
        self.through
    }

    pub(super) fn include(&self, discovery: &mut Discovery) -> Result<()> {
        for row in self.rows.values() {
            discovery.transactions.entry(row.tx).or_default();
            if discovery.transactions.len() > 128 {
                return Err(gap());
            }
        }
        Ok(())
    }

    // Compare parsed bytes, including topics and amounts, only after observe()
    // established the wallet, route, order, canonical block and finality.
    pub(super) fn check(
        &mut self,
        tx: B256,
        position: ClaimPosition,
        witness: &Json,
        listed: bool,
    ) -> Result<()> {
        if !listed {
            self.missing_from_trades += 1;
        }
        if position.height < self.from {
            return Ok(());
        }
        if position.height > self.through {
            return Err(gap());
        }
        if !self.indexed {
            return Ok(());
        }
        let Some(expected) = self.rows.get(&(position.height, position.log_index)) else {
            self.missing_from_logs += 1;
            return Ok(());
        };
        if expected.tx != tx || expected.block != B256::from_slice(position.block_hash.as_bytes()) {
            return Err(gap());
        }
        let body = receipt::field(witness, "receipt")?;
        let raw = array(body, "logs")?
            .iter()
            .find(|l| receipt::number(l, "logIndex").ok() == Some(position.log_index))
            .ok_or_else(gap)?;
        if NativeLog::parse(raw, tx, expected.block, position.height)? != expected.log {
            return Err(gap());
        }
        self.checked += 1;
        Ok(())
    }

    pub(super) fn finish(
        self,
        client: &Client,
        exchanges: &BTreeSet<Address>,
    ) -> Result<(Json, bool)> {
        if self.checked != self.rows.len() {
            return Err(gap());
        }
        let rpc = Polygon {
            agent: &client.rpc,
            url: &client.rpc_url,
        };
        if self.indexed
            && scan(client, &rpc, &self.filter, exchanges, self.from, self.through, self.hash)? != self.rows
        {
            return Err(gap());
        }
        let head = anchor(&finalized(&rpc)?)?;
        if head.0 < self.through {
            return Err(gap());
        }
        // A new finalized head is normal during a long scan. Pin the
        // original height, rejecting a rollback or changed block hash.
        let pinned = if head.0 > self.through && client.live {
            anchor(&rpc.cancel_observation(
                "eth_getBlockByNumber",
                vec![Json::str(format!("0x{:x}", self.through)), Json::Bool(false)],
            )?)?
        } else {
            head
        };
        if pinned != (self.through, self.hash) { return Err(gap()); }
        if !self.indexed {
            if self.missing_from_trades != 0 || self.checked != 0 {
                return Err(gap());
            }
            return Ok((Json::object()
                .set("status", Json::str("LOG_METHOD_UNAVAILABLE"))
                .set("finalized_block", Json::str(self.through.to_string()))
                .set("block_hash", Json::str(format!("{:#x}", self.hash))), false));
        }
        let mismatch = self.missing_from_logs != 0 || self.missing_from_trades != 0;
        let doc = Json::object()
            .set(
                "status",
                Json::str(if mismatch { "DISAGREEMENT" } else { "MATCHED" }),
            )
            .set("from_block", Json::str(self.from.to_string()))
            .set("through_block", Json::str(self.through.to_string()))
            .set("block_hash", Json::str(format!("{:#x}", self.hash)))
            .set("log_count", Json::int(self.checked as i64))
            .set(
                "missing_from_trades",
                Json::int(self.missing_from_trades as i64),
            )
            .set(
                "missing_from_logs",
                Json::int(self.missing_from_logs as i64),
            );
        Ok((doc, mismatch))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallet_history_log_range_retries_keep_the_complete_cut() {
        let mut spans = Vec::new();
        chunks(100, 2147, 512, |start, last| {
            if last - start >= 64 {
                return Err(invalid("LOG_RANGE_LIMIT"));
            }
            spans.push((start, last));
            Ok(Json::array(vec![]))
        }).unwrap();
        assert_eq!(spans, (0..32).map(|i| (100 + i * 64, 163 + i * 64)).collect::<Vec<_>>());
        let interrupted = chunks(1, 1024, 512, |start, _| {
            if start == 1 { Ok(Json::array(vec![])) } else { Err(invalid("LOG_METHOD_UNAVAILABLE")) }
        });
        assert_eq!(interrupted, Err(gap()));
        assert!(chunks(100, 120, 512, |_, _| {
            Ok(Json::array(vec![Json::object().set("blockNumber", Json::str("0x63"))]))
        }).is_err());
        assert!(chunks(1, 1024, 512, |_, _| Err(invalid("LOG_RANGE_LIMIT"))).is_err());
    }

    #[test]
    fn wallet_history_production_log_bounds_reject_loopback_and_unbounded_filters() {
        let agent = ureq::Agent::new_with_defaults();
        let local = Polygon { agent: &agent, url: "http://127.0.0.1:1/" };
        let maker = Address::from([1; 20]);
        let exchanges = BTreeSet::from([Address::from([2; 20])]);
        assert!(local.production_fill_logs(1, 512, &exchanges, maker).is_err());
        let live = Polygon::production(&agent, "https://example.invalid/").unwrap();
        assert!(live.production_fill_logs(1, 513, &exchanges, maker).is_err());
        assert!(live.production_fill_logs(2, 1, &exchanges, maker).is_err());
        assert!(live.production_fill_logs(1, 512, &exchanges, Address::ZERO).is_err());
        assert!(live.production_fill_logs(1, 512, &BTreeSet::new(), maker).is_err());
        assert!(live.controlled_logs(Json::object()).is_err());
    }

    #[test]
    fn wallet_history_rejects_mixed_or_duplicate_chain_logs() {
        let wallet = Address::from([3u8; 20]);
        let exchange = Address::from([7u8; 20]);
        let exchanges = BTreeSet::from([exchange]);
        let block = B256::from([8u8; 32]);
        let tx = B256::from([9u8; 32]);
        let row = Json::object()
            .set("address", Json::str(format!("{exchange:#x}")))
            .set("blockHash", Json::str(format!("{block:#x}")))
            .set("transactionHash", Json::str(format!("{tx:#x}")))
            .set("blockNumber", Json::str("0x64"))
            .set("logIndex", Json::str("0x5"))
            .set("removed", Json::Bool(false))
            .set(
                "topics",
                Json::array(vec![
                    Json::str(format!("{:#x}", OrderFilled::SIGNATURE_HASH)),
                    Json::str(format!("{:#x}", B256::from([6u8; 32]))),
                    Json::str(format!("{:#x}", wallet.into_word())),
                    Json::str(format!("{:#x}", exchange.into_word())),
                ]),
            )
            .set(
                "data",
                Json::str(format!(
                    "0x{}",
                    [0, 512, 2_000_000, 4_000_000, 80_000, 0, 99]
                        .iter()
                        .map(|n| format!("{n:064x}"))
                        .collect::<String>()
                )),
            );
        let check = |rows| parse(&Json::array(rows), 99, 100, block, wallet, &exchanges);
        assert_eq!(check(vec![row.clone()]).unwrap().len(), 1);
        assert!(check(vec![row.clone(), row.clone()]).is_err());
        assert!(check(vec![row.clone().set("removed", Json::Bool(true))]).is_err());
        for (key, value) in [
            ("blockNumber", "0x62".to_owned()),
            ("blockNumber", "0x65".to_owned()),
            ("blockHash", format!("{tx:#x}")),
            ("transactionHash", format!("{:#x}", B256::ZERO)),
            ("address", format!("{wallet:#x}")),
            ("data", "0x01".to_owned()),
        ] {
            assert!(check(vec![row.clone().set(key, Json::str(value))]).is_err());
        }
        assert!(parse(
            &Json::array(vec![row]),
            99,
            100,
            block,
            exchange,
            &exchanges
        )
        .is_err());
    }
}
