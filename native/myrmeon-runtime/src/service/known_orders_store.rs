//! A bounded, negative-only memory of open exchange orders. This file can
//! veto a refresh. It cannot establish history coverage or restore a permit.
use super::{denied, observed, History, KnownOrders, Terminal};
use crate::jsonutil;
use crate::service::Runtime;
use myrmeon_core::{error::Result, ids::Digest, json::Json};
use std::io::{ErrorKind, Read};
use std::path::PathBuf;

const LIMIT: usize = 1 << 20;
const SCHEMA: &str = "myrmeon-controlled-open-orders/2";
const PINNED: &str = "myrmeon-controlled-open-orders/3";
const LEGACY: &str = "myrmeon-controlled-open-orders/1";

pub(in crate::service::independent_spot) struct Store {
    path: PathBuf,
    commitment: PathBuf,
    scope: Digest,
    epoch: u64,
    sequence: u64,
    head: Digest,
}

impl Store {
    pub(in crate::service::independent_spot) fn current(rt: &Runtime) -> Result<Self> {
        if rt.restore.epoch != rt.journal.epoch() || rt.journal.epoch() != rt.core().stream_epoch()
        {
            return Err(denied());
        }
        Self::at_prefix(
            &rt.config,
            rt.core(),
            rt.restore.epoch,
            rt.journal.durable_prefix(),
            rt.journal.durable_digest(),
        )
    }

    pub(in crate::service::independent_spot) fn at_prefix(
        cfg: &crate::service::ServiceConfig,
        core: &myrmeon_core::core::EconomicCore,
        epoch: u64,
        sequence: u64,
        head: Digest,
    ) -> Result<Self> {
        if epoch == 0 || sequence != core.seq() || Some(head) != core.last_event_id() {
            return Err(denied());
        }
        let grant = core.capital().confirmed_grant().ok_or_else(denied)?;
        let scope = Json::object()
            .set("origin", Json::str(cfg.account_origin.hex()))
            .set("account", Json::str(&cfg.account))
            .set("venue", Json::str(&cfg.venue_name))
            .set("domain", Json::str(&cfg.domain_id))
            .set("timeline", Json::str(&cfg.timeline))
            .set("logical_run", Json::str(&cfg.logical_run))
            .set(
                "symbols",
                Json::array(
                    grant
                        .instruments
                        .iter()
                        .map(|s| Json::str(s.as_str()))
                        .collect(),
                ),
            );
        Ok(Self {
            path: cfg.status_file.with_extension("spot-orders.json"),
            commitment: cfg.stop_file.with_extension("spot-orders-head"),
            scope: Digest::of_json(&scope),
            epoch,
            sequence,
            head,
        })
    }

    fn bytes(&self, known: &KnownOrders) -> Result<Vec<u8>> {
        self.encode(
            known,
            if known.archive.is_some() {
                PINNED
            } else {
                SCHEMA
            },
        )
    }

    fn encode(&self, known: &KnownOrders, schema: &str) -> Result<Vec<u8>> {
        let (binding, uid) = known.binding.ok_or_else(denied)?;
        let orders = known
            .open
            .iter()
            .map(|((symbol, id), order)| {
                let row = Json::object()
                    .set("symbol", Json::str(symbol))
                    .set("orderId", Json::int(*id))
                    .set("side", Json::str(&order.side))
                    .set("type", Json::str("LIMIT"))
                    .set("timeInForce", Json::str("GTC"))
                    .set("orderListId", Json::int(-1))
                    .set("price", Json::str(order.price.to_canonical()))
                    .set("origQty", Json::str(order.quantity.to_canonical()))
                    .set("executedQty", Json::str(order.filled.to_canonical()))
                    .set(
                        "status",
                        Json::str(if order.filled.is_zero() {
                            "NEW"
                        } else {
                            "PARTIALLY_FILLED"
                        }),
                    )
                    .set("firstUpdate", Json::int(order.first_update))
                    .set("updateTime", Json::int(order.updated));
                if let Some(created) = order.created {
                    row.set("time", Json::int(created))
                } else {
                    row
                }
            })
            .collect();
        let record = Json::object()
            .set("schema", Json::str(schema))
            .set("scope", Json::str(self.scope.hex()))
            .set(
                "epoch",
                Json::int(i64::try_from(self.epoch).map_err(|_| denied())?),
            )
            .set(
                "sequence",
                Json::int(i64::try_from(self.sequence).map_err(|_| denied())?),
            )
            .set("head", Json::str(self.head.hex()))
            .set("binding", Json::str(binding.hex()))
            .set("uid", Json::int(uid))
            .set("observed_ms", Json::int(known.at))
            .set("orders", Json::array(orders))
            .set(
                "closed",
                Json::array(
                    known
                        .closed
                        .iter()
                        .map(|((symbol, id), facts)| {
                            Json::object()
                                .set("symbol", Json::str(symbol))
                                .set("orderId", Json::int(*id))
                                .set("order", Json::str(facts.order.hex()))
                                .set("trades", Json::str(facts.trades.hex()))
                        })
                        .collect(),
                ),
            );
        let record = match known.archive {
            Some(pin) => record.set("required_archive", Json::str(pin.hex())),
            None => record,
        };
        let seal = Digest::of_json(&record);
        let bytes = record
            .set("digest", Json::str(seal.hex()))
            .canonical_bytes();
        if bytes.len() > LIMIT {
            return Err(denied());
        }
        Ok(bytes)
    }

    fn read(path: &std::path::Path, limit: usize) -> Result<Option<Vec<u8>>> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(denied()),
        };
        let mut bytes = Vec::new();
        file.take((limit + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| denied())?;
        if bytes.len() > limit {
            return Err(denied());
        }
        Ok(Some(bytes))
    }

    fn requirement(&self, expected: Digest) -> String {
        Digest::of_json(
            &Json::object()
                .set("scope", Json::str(self.scope.hex()))
                .set("required_archive", Json::str(expected.hex())),
        )
        .hex()
    }

    fn load(&self, pin: Option<Digest>) -> Result<KnownOrders> {
        // Two refreshes may have the same Journal head. Keep a separate
        // commitment beside the STOP file so moving or rolling back just the
        // status snapshot cannot turn a recovered owner into a first observer.
        let snapshot = Self::read(&self.path, LIMIT)?;
        let latest = Self::read(&self.commitment, 64)?;
        let required = Self::read(&self.commitment.with_extension("spot-archive"), 64)?;
        let bytes = match (snapshot, latest) {
            (None, None) if self.epoch == 1 && pin.is_none() && required.is_none() => {
                return Ok(KnownOrders::default())
            }
            (Some(bytes), Some(latest)) if Digest::of(&bytes).hex().as_bytes() == latest => bytes,
            _ => return Err(denied()),
        };
        if pin.is_some_and(|d| d != Digest::of(&bytes)) {
            return Err(denied());
        }
        let record = Json::parse(std::str::from_utf8(&bytes).map_err(|_| denied())?)?;
        let prior = Self {
            path: self.path.clone(),
            commitment: self.commitment.clone(),
            scope: self.scope,
            epoch: record.uint_field("epoch")?,
            sequence: record.uint_field("sequence")?,
            head: Digest::parse_hex(record.str_field("head")?)?,
        };
        if prior.epoch == 0
            || prior.epoch > self.epoch
            || prior.sequence > self.sequence
            || (prior.sequence == self.sequence && prior.head != self.head)
        {
            return Err(denied());
        }
        let at = record.int_field("observed_ms")?;
        let uid = record.int_field("uid")?;
        let archive = match record.str_field("schema")? {
            PINNED => Some(Digest::parse_hex(record.str_field("required_archive")?)?),
            _ => None,
        };
        if required != archive.map(|pin| self.requirement(pin).into_bytes())
            || at < 0
            || (at == 0 && archive.is_none())
            || uid <= 0
        {
            return Err(denied());
        }
        let binding = Digest::parse_hex(record.str_field("binding")?)?;
        let mut known = KnownOrders {
            archive,
            binding: Some((binding, uid)),
            at,
            ..KnownOrders::default()
        };
        for row in record
            .get("orders")
            .and_then(Json::as_array)
            .ok_or_else(denied)?
        {
            let mut order = observed(row, None, at)?;
            order.first_update = row.int_field("firstUpdate")?;
            if !(1..=order.updated).contains(&order.first_update)
                || order.created.is_some_and(|time| time > order.first_update)
                || known.open.insert(super::key(row)?, order).is_some()
            {
                return Err(denied());
            }
        }
        for row in record
            .get("closed")
            .and_then(Json::as_array)
            .ok_or_else(denied)?
        {
            let key = super::key(row)?;
            let facts = Terminal {
                order: Digest::parse_hex(row.str_field("order")?)?,
                trades: Digest::parse_hex(row.str_field("trades")?)?,
            };
            if known.open.contains_key(&key) || known.closed.insert(key, facts).is_some() {
                return Err(denied());
            }
        }
        // Rebuild from validated fields and the current lane identity. This
        // also rejects foreign schemas, noncanonical values and extra keys.
        // An old ID alone cannot authenticate the first new facts seen for it.
        // Only an empty legacy terminal set can migrate on the next publish.
        let schema = match record.str_field("schema")? {
            PINNED if at > 0 || (known.open.is_empty() && known.closed.is_empty()) => PINNED,
            LEGACY if known.closed.is_empty() => LEGACY,
            SCHEMA => SCHEMA,
            _ => return Err(denied()),
        };
        if prior.encode(&known, schema)? != bytes {
            return Err(denied());
        }
        Ok(known)
    }

    // Install the obligation BEFORE any HTTP read, including the very first
    // failed attempt. A zero timestamp means there is no observation yet.
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    pub(in crate::service::independent_spot) fn require_archive(
        &self,
        pin: &mut Option<Digest>,
        binding: Digest,
        expected: Digest,
    ) -> Result<()> {
        let mut prior = self.load(*pin)?;
        let identity = (binding, 7819);
        if binding != super::super::fixture_binding(identity.1)
            || prior.binding.is_some_and(|old| old != identity)
            || prior.archive.is_some_and(|old| old != expected)
        {
            return Err(denied());
        }
        if prior.archive.is_none() {
            // The mutable snapshot and its matching head may be restored
            // together. Keep the selected requirement outside that pair.
            // An interrupted installation must deny even an old valid pair.
            use std::io::Write;
            let path = self.commitment.with_extension("spot-archive");
            let mut file = std::fs::File::create_new(&path).map_err(|_| denied())?;
            let bytes = self.requirement(expected).into_bytes();
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| denied())?;
            drop(file);
            #[cfg(unix)]
            std::fs::File::open(path.parent().ok_or_else(denied)?)
                .and_then(|parent| parent.sync_all())
                .map_err(|_| denied())?;
            if Self::read(&path, 64)? != Some(bytes) {
                return Err(denied());
            }
            prior.archive = Some(expected);
            prior.binding = Some(identity);
            self.save(pin, &prior)?;
        }
        Ok(())
    }

    pub(in crate::service::independent_spot) fn archive(
        &self,
        pin: Option<Digest>,
        counted_ms: i64,
    ) -> Result<Option<Digest>> {
        let known = self.load(pin)?;
        if counted_ms < known.at {
            return Err(denied());
        }
        Ok(known.archive)
    }

    #[cfg(all(test, feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    pub(in crate::service::independent_spot) fn compare_counted(
        &self,
        pin: Digest,
        binding: Digest,
        uid: i64,
        at: i64,
        orders: &[Json],
        trades: &[Json],
    ) -> Result<()> {
        let mut prior = self.load(Some(pin))?;
        prior.compare_trades(trades)?;
        prior.observe(binding, uid, at, orders, None)
    }

    pub(in crate::service::independent_spot) fn publish(
        &self,
        pin: &mut Option<Digest>,
        binding: Digest,
        uid: i64,
        at: i64,
        orders: &[Json],
        history: History<'_>,
    ) -> Result<()> {
        let mut next = self.load(*pin)?;
        let history = match history {
            History::Ordinary(symbols) => {
                if let Some(expected) = next.archive {
                    super::super::check_archive(expected, uid, symbols)?;
                }
                Some(symbols)
            }
            History::Counted(trades) => {
                if next.archive.is_some() {
                    return Err(denied());
                }
                next.compare_trades(trades)?;
                None
            }
        };
        next.observe(binding, uid, at, orders, history)
            .map_err(|error| match error {
                myrmeon_core::error::EconError::Conflict {
                    what: super::super::IDENTITY_CONFLICT,
                } => error,
                _ => myrmeon_core::error::EconError::Conflict {
                    what: super::super::INVALID_OBSERVATION,
                },
            })?;
        self.save(pin, &next)
    }

    fn save(&self, pin: &mut Option<Digest>, next: &KnownOrders) -> Result<()> {
        let bytes = self.bytes(next)?;
        let digest = Digest::of(&bytes);
        jsonutil::save_bytes_durable(&self.path, &bytes)?;
        jsonutil::save_bytes_durable(&self.commitment, digest.hex().as_bytes())?;
        *pin = Some(digest);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture(path: PathBuf, epoch: u64) -> Store {
        Store {
            commitment: path.with_file_name("stop.spot-orders-head"),
            path,
            scope: Digest::of(b"account-scope"),
            epoch,
            sequence: 7,
            head: Digest::of(b"prefix"),
        }
    }

    fn bid(id: i64, update: i64) -> Json {
        Json::parse(
            r#"{"symbol":"BTCUSDT","side":"BUY","price":"100","origQty":"0.1",
        "executedQty":"0","type":"LIMIT","timeInForce":"GTC","orderListId":-1,"status":"NEW"}"#,
        )
        .unwrap()
        .set("orderId", Json::int(id))
        .set("updateTime", Json::int(update))
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "myrmeon-rc4-orders-{}-{}",
            std::process::id(),
            jsonutil::now_ns()
        ));
        fs::create_dir(&dir).unwrap();
        dir.join("status.spot-orders.json")
    }

    #[test]
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    fn rc4_archive_rejects_an_older_counted_cut_and_pre_pin_pair_on_restart() {
        let store = fixture(scratch(), 1);
        let binding = super::super::super::fixture_binding(7819);
        let mut pin = None;
        store
            .publish(
                &mut pin,
                binding,
                7819,
                32,
                &[bid(701, 30)],
                History::Counted(&[]),
            )
            .unwrap();
        let legacy = fs::read(&store.path).unwrap();
        let legacy_head = fs::read(&store.commitment).unwrap();
        let expected = Digest::of(b"separate statement");
        store.require_archive(&mut pin, binding, expected).unwrap();
        let cold = fixture(store.path.clone(), 2);
        assert_eq!(cold.archive(None, 32).unwrap(), Some(expected));
        assert!(cold.archive(None, 31).is_err());
        let witness = cold.commitment.with_extension("spot-archive");
        let required = fs::read(&witness).unwrap();
        fs::remove_file(&witness).unwrap();
        assert!(cold.load(None).is_err());
        fs::write(&witness, required).unwrap();
        fs::write(&store.path, legacy).unwrap();
        fs::write(&store.commitment, legacy_head).unwrap();
        assert!(cold.load(None).is_err());
        assert!(cold
            .require_archive(&mut None, binding, Digest::ZERO)
            .is_err());
        fs::remove_dir_all(store.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn rc4_known_orders_reopen_in_fresh_process_without_a_memory_pin() {
        const INPUT: &str = "MYRMEON_RC4_TEST_OPEN_ORDERS_INPUT";
        let binding = Digest::of(b"revision");
        if let Some(path) = std::env::var_os(INPUT) {
            let store = fixture(path.into(), 2);
            let mut reopened = store.load(None).unwrap();
            assert_eq!(reopened.at, 32);
            assert!(reopened
                .observe(binding, 19, 33, &[bid(702, 32)], None)
                .is_err());
            assert!(reopened
                .observe(
                    binding,
                    19,
                    33,
                    &[bid(701, 32).set("time", Json::int(21))],
                    None
                )
                .is_err());
            reopened
                .observe(
                    binding,
                    19,
                    33,
                    &[bid(701, 32).set("time", Json::int(20))],
                    None,
                )
                .unwrap();
            println!("RC4_REOPEN_VERIFIED");
            return;
        }
        let store = fixture(scratch(), 1);
        let mut pin = None;
        store
            .publish(
                &mut pin,
                binding,
                19,
                21,
                &[bid(701, 20)],
                History::Counted(&[]),
            )
            .unwrap();
        store
            .publish(
                &mut pin,
                binding,
                19,
                32,
                &[bid(701, 30)],
                History::Counted(&[]),
            )
            .unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(INPUT, &store.path)
            .output()
            .unwrap();
        assert!(
            child.status.success()
                && String::from_utf8_lossy(&child.stdout).contains("RC4_REOPEN_VERIFIED"),
            "{child:?}"
        );
        fs::remove_dir_all(store.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn rc4_known_orders_bind_same_order_and_trade_ids_to_each_symbol() {
        let store = fixture(scratch(), 1);
        let binding = Digest::of(b"revision");
        let trade = |symbol: &str, time| {
            Json::object()
                .set("symbol", Json::str(symbol))
                .set("orderId", Json::int(701))
                .set("id", Json::int(800))
                .set("time", Json::int(time))
        };
        let pages = |symbol: &str, time| {
            let terminal = bid(701, 20)
                .set("symbol", Json::str(symbol))
                .set("executedQty", Json::str("0.1"))
                .set("status", Json::str("FILLED"));
            Json::object()
                .set("allOrders", Json::array(vec![Json::array(vec![terminal])]))
                .set(
                    "myTrades",
                    Json::array(vec![Json::array(vec![trade(symbol, time)])]),
                )
        };
        let ordinary = |time| {
            Json::object()
                .set("BTCUSDT", pages("BTCUSDT", 18))
                .set("ETHUSDT", pages("ETHUSDT", time))
        };
        let counted = |time| {
            ["BTCUSDT", "ETHUSDT"].map(|symbol| {
                let at = if symbol == "ETHUSDT" { time } else { 18 };
                Json::object()
                    .set("symbol", Json::str(symbol))
                    .set("trades", Json::array(vec![trade(symbol, at)]))
            })
        };
        store
            .publish(
                &mut None,
                binding,
                19,
                21,
                &[],
                History::Ordinary(&ordinary(19)),
            )
            .unwrap();
        let next = fixture(store.path.clone(), 2);
        assert_eq!(next.load(None).unwrap().closed.len(), 2);
        let before = fs::read(&next.path).unwrap();
        let head = fs::read(&next.commitment).unwrap();
        for changed in [
            History::Ordinary(&ordinary(18)),
            History::Counted(&counted(18)),
        ] {
            assert!(matches!(
                next.publish(&mut None, binding, 19, 22, &[], changed),
                Err(myrmeon_core::error::EconError::Conflict {
                    what: "SPOT_HISTORY_IDENTITY_CONFLICT"
                })
            ));
            assert_eq!(fs::read(&next.path).unwrap(), before);
            assert_eq!(fs::read(&next.commitment).unwrap(), head);
        }
        next.publish(
            &mut None,
            binding,
            19,
            22,
            &[],
            History::Counted(&counted(19)),
        )
        .unwrap();
        assert_eq!(next.load(None).unwrap().closed.len(), 2);
        fs::remove_dir_all(store.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn rc4_known_orders_rechecks_trade_facts_across_pages_and_restarts() {
        let store = fixture(scratch(), 1);
        let binding = Digest::of(b"revision");
        let terminal = bid(701, 20)
            .set("executedQty", Json::str("0.1"))
            .set("status", Json::str("FILLED"));
        let trade = |id| {
            Json::object()
                .set("symbol", Json::str("BTCUSDT"))
                .set("orderId", Json::int(701))
                .set("id", Json::int(id))
                .set("qty", Json::str("0.05"))
                .set("commission", Json::str("0.005"))
                .set("time", Json::int(19))
        };
        let history = |pages| {
            Json::object().set(
                "BTCUSDT",
                Json::object()
                    .set(
                        "allOrders",
                        Json::array(vec![Json::array(vec![terminal.clone()])]),
                    )
                    .set("myTrades", Json::array(pages)),
            )
        };
        let split = history(vec![
            Json::array(vec![trade(4)]),
            Json::array(vec![trade(5)]),
        ]);
        store
            .publish(&mut None, binding, 19, 21, &[], History::Ordinary(&split))
            .unwrap();
        let next = fixture(store.path.clone(), 2);
        let saved = fs::read(&next.path).unwrap();
        let commitment = fs::read(&next.commitment).unwrap();
        for rows in [
            vec![trade(4)],
            vec![trade(4), trade(6)],
            vec![trade(4), trade(5).set("time", Json::int(20))],
            vec![trade(4).set("commission", Json::str("0.003")), trade(5)],
        ] {
            let changed = history(vec![Json::array(rows)]);
            assert!(matches!(
                next.publish(&mut None, binding, 19, 22, &[], History::Ordinary(&changed)),
                Err(myrmeon_core::error::EconError::Conflict {
                    what: "SPOT_HISTORY_IDENTITY_CONFLICT"
                })
            ));
            assert_eq!(fs::read(&next.path).unwrap(), saved);
            assert_eq!(fs::read(&next.commitment).unwrap(), commitment);
        }
        let intact = history(vec![Json::array(vec![trade(4), trade(5)])]);
        next.publish(&mut None, binding, 19, 22, &[], History::Ordinary(&intact))
            .unwrap();
        fs::remove_dir_all(store.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn rc4_known_orders_migrate_only_empty_legacy_terminal_sets() {
        let store = fixture(scratch(), 1);
        let binding = Digest::of(b"revision");
        let mut known = KnownOrders::default();
        known
            .observe(binding, 19, 21, &[bid(701, 20)], None)
            .unwrap();
        let old = store.encode(&known, LEGACY).unwrap();
        let write = |bytes: &[u8]| {
            fs::write(&store.path, bytes).unwrap();
            fs::write(&store.commitment, Digest::of(bytes).hex()).unwrap();
        };
        let mut fields = Json::parse(std::str::from_utf8(&old).unwrap())
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        fields.remove("digest");
        let record = Json::Object(fields).set(
            "closed",
            Json::array(vec![Json::object()
                .set("symbol", Json::str("BTCUSDT"))
                .set("orderId", Json::int(702))]),
        );
        let seal = Digest::of_json(&record);
        let unproven = record
            .set("digest", Json::str(seal.hex()))
            .canonical_bytes();
        let next = fixture(store.path.clone(), 2);
        write(&unproven);
        assert!(next
            .publish(
                &mut None,
                binding,
                19,
                22,
                &[bid(701, 20)],
                History::Counted(&[])
            )
            .is_err());
        assert_eq!(fs::read(&store.path).unwrap(), unproven);
        write(&old);
        next.publish(
            &mut None,
            binding,
            19,
            22,
            &[bid(701, 20)],
            History::Counted(&[]),
        )
        .unwrap();
        let saved = Json::parse(&fs::read_to_string(&store.path).unwrap()).unwrap();
        assert_eq!(saved.str_field("schema").unwrap(), SCHEMA);
        assert_eq!(next.load(None).unwrap().open.len(), 1);
        fs::remove_dir_all(store.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn rc4_known_orders_cold_history_cannot_omit_a_prior_terminal() {
        let store = fixture(scratch(), 1);
        let binding = Digest::of(b"revision");
        let closed = |id| bid(id, 20).set("status", Json::str("CANCELED"));
        let history = |rows| {
            Json::object().set(
                "BTCUSDT",
                Json::object()
                    .set("myTrades", Json::array(vec![Json::array(vec![])]))
                    .set("allOrders", Json::array(vec![Json::array(rows)])),
            )
        };
        let complete = history(vec![closed(701), closed(702)]);
        let mut pin = None;
        store
            .publish(&mut pin, binding, 19, 21, &[], History::Ordinary(&complete))
            .unwrap();
        // A counted inventory carries no terminal rows. It cannot erase them.
        store
            .publish(&mut pin, binding, 19, 22, &[], History::Counted(&[]))
            .unwrap();
        let next = fixture(store.path.clone(), 2);
        let saved = fs::read(&next.path).unwrap();
        let commitment = fs::read(&next.commitment).unwrap();
        let mut cold_pin = None;
        for rows in [
            vec![],
            vec![closed(702)],
            vec![closed(702), closed(703)],
            vec![closed(701).set("updateTime", Json::int(21)), closed(702)],
            vec![closed(701), closed(702).set("status", Json::str("EXPIRED"))],
        ] {
            let result = next.publish(
                &mut cold_pin,
                binding,
                19,
                23,
                &[],
                History::Ordinary(&history(rows)),
            );
            assert!(matches!(
                result,
                Err(myrmeon_core::error::EconError::Conflict {
                    what: "SPOT_HISTORY_IDENTITY_CONFLICT"
                })
            ));
            assert!(cold_pin.is_none());
            assert_eq!(fs::read(&next.path).unwrap(), saved);
            assert_eq!(fs::read(&next.commitment).unwrap(), commitment);
        }
        next.publish(
            &mut cold_pin,
            binding,
            19,
            24,
            &[],
            History::Ordinary(&complete),
        )
        .unwrap();
        assert_eq!(next.load(cold_pin).unwrap().closed.len(), 2);
        fs::remove_dir_all(store.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn rc4_known_orders_terminal_veto_survives_cold_load_and_same_head_rollback() {
        let binding = Digest::of(b"revision");
        let store = fixture(scratch(), 1);
        let mut pin = None;
        store
            .publish(
                &mut pin,
                binding,
                19,
                21,
                &[bid(701, 20)],
                History::Counted(&[]),
            )
            .unwrap();
        let old = fs::read(&store.path).unwrap();
        let old_commitment = fs::read(&store.commitment).unwrap();
        let terminal = bid(701, 22).set("status", Json::str("CANCELED"));
        let history = Json::object().set(
            "BTCUSDT",
            Json::object()
                .set("myTrades", Json::array(vec![Json::array(vec![])]))
                .set("allOrders", Json::array(vec![Json::array(vec![terminal])])),
        );
        store
            .publish(&mut pin, binding, 19, 23, &[], History::Ordinary(&history))
            .unwrap();
        let current = fs::read(&store.path).unwrap();
        let next = fixture(store.path.clone(), 2);
        assert!(next.load(None).unwrap().open.is_empty());
        assert!(next
            .publish(
                &mut None,
                binding,
                19,
                24,
                &[bid(701, 23)],
                History::Counted(&[])
            )
            .is_err());
        assert_eq!(fs::read(&next.path).unwrap(), current);
        let latest = fs::read(&next.commitment).unwrap();
        fs::write(&next.commitment, old_commitment).unwrap();
        assert!(next.load(None).is_err());
        fs::write(&next.commitment, latest).unwrap();
        fs::write(&next.path, old).unwrap();
        assert!(next.load(None).is_err());
        fs::remove_file(&next.path).unwrap();
        assert!(store.load(None).is_err());
        fs::write(&next.path, current).unwrap();
        fs::remove_file(&next.commitment).unwrap();
        assert!(store.load(None).is_err());
        fs::remove_dir_all(store.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn rc4_known_orders_reject_missing_corrupt_foreign_or_rolled_back_records() {
        let mut store = fixture(scratch(), 1);
        let binding = Digest::of(b"revision");
        let mut pin = None;
        let mut next = fixture(store.path.clone(), 2);
        assert!(next.load(None).is_err());
        store
            .publish(
                &mut pin,
                binding,
                19,
                21,
                &[bid(701, 20)],
                History::Counted(&[]),
            )
            .unwrap();
        let old = fs::read(&store.path).unwrap();
        next.publish(
            &mut None,
            binding,
            19,
            32,
            &[bid(701, 30)],
            History::Counted(&[]),
        )
        .unwrap();
        let saved = fs::read(&store.path).unwrap();
        assert!(store.load(None).is_err()); // future epoch
        assert!(next.load(pin).is_err());
        assert!(next
            .publish(
                &mut None,
                binding,
                20,
                33,
                &[bid(701, 30)],
                History::Counted(&[])
            )
            .is_err());
        assert!(next
            .publish(
                &mut None,
                Digest::ZERO,
                19,
                33,
                &[bid(701, 30)],
                History::Counted(&[])
            )
            .is_err());
        assert_eq!(fs::read(&store.path).unwrap(), saved);
        store.epoch = 3;
        store.scope = Digest::ZERO;
        assert!(store.load(None).is_err());
        next.sequence -= 1;
        assert!(next.load(None).is_err());
        next.sequence += 1;
        next.head = Digest::ZERO;
        assert!(next.load(None).is_err());
        let next = fixture(store.path.clone(), 3);
        fs::write(&next.path, old).unwrap();
        assert!(next.load(None).is_err());
        assert!(next.load(Some(Digest::of(&saved))).is_err());
        let mut changed = String::from_utf8(saved).unwrap();
        changed = changed.replace("BTCUSDT", "ETHUSDT");
        fs::write(&next.path, changed).unwrap();
        assert!(next.load(None).is_err());
        fs::write(&next.path, vec![b' '; LIMIT + 1]).unwrap();
        assert!(next.load(None).is_err());
        fs::remove_dir_all(store.path.parent().unwrap()).unwrap();
    }
}
