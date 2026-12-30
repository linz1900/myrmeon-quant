//! After registration ACK, publish two independent books from one public socket.
//! Only the verified asset identities and in-memory Reader credentials are used.
use super::*;
use crate::polymarket::feed::{PairInput, PairLink};
use crate::reader::{run_config, ReaderConfig};
use myrmeon_core::core::IntervalPair;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn subscribe(
    rt: &Runtime,
    addr: &str,
    pair: &IntervalPair,
    claims: &Json,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let c = &rt.config;
    let Some(src) = c
        .rolling_source
        .as_ref()
        .filter(|s| s.str_field("series_reader") == Ok("PUBLIC_READ_ONLY"))
    else {
        return Ok(());
    };
    let end_ns = pair.end_ns;
    // Restored registrations are already durable even while unrelated recovery
    // corrections await ACK. Warming a book never authorizes a placement.
    if jsonutil::now_ns() >= end_ns
        || !(rt.economic_restore_complete || rt.restore.reconciled_in_memory)
    {
        return Ok(());
    }
    if !crate::interval_paper::local(addr) {
        return Err(EconError::Unsupported(
            "managed Reader requires local Service",
        ));
    }
    let url = match (c.mode, src.get("controlled_reader_ws")) {
        (Mode::LiveControlled, Some(v)) => {
            v.as_str().ok_or(EconError::Unsupported("controlled WS"))?
        }
        (_, None) => "OFFICIAL",
        _ => return Err(EconError::Unsupported("controlled WS forbidden")),
    };
    let archive = c
        .status_file
        .with_extension("readers")
        .join(format!("{}-{}", rt.restore.epoch, pair.start_ns));
    let token = rt
        .rolling
        .as_ref()
        .and_then(|s| s.reader_token.as_ref())
        .ok_or(EconError::Unsupported("missing managed Reader identity"))?;
    let config = |i: usize| -> Result<ReaderConfig> {
        let market = claims
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|m| m.str_field("asset_id") == Ok(&pair.assets[i]))
            })
            .and_then(|m| m.get("market"))
            .ok_or(EconError::Unsupported("missing verified book"))?;
        let dir = archive.join(i.to_string());
        ReaderConfig::from_settings(
            Json::object()
                .set("service_addr", Json::str(addr))
                .set("token", Json::str(token))
                .set("boot_file", Json::str(c.boot_file.to_string_lossy()))
                .set("raw_dir", Json::str(dir.to_string_lossy()))
                .set(
                    "ready_file",
                    Json::str(dir.join("ready.json").to_string_lossy()),
                )
                .set("timeline", Json::str(&c.timeline))
                .set("venue", Json::str("polymarket"))
                .set("instrument", Json::str(pair.instruments[i].as_str()))
                .set("polymarket_market", market.clone())
                .set("wire_protocol", Json::str("polymarket"))
                .set("wire_public_ws", Json::str(url))
                .set("authorized_scope", Json::str("data:public:polymarket"))
                .set("interval_ms", Json::int(0))
                .set("publish_depth", Json::int(1)),
        )
    };
    let (mut a, mut b) = (config(0)?, config(1)?);
    if let Some(value) = src.get("max_reconnects") {
        let retries = value.as_i64().and_then(|n| u32::try_from(n).ok())
            .ok_or(EconError::Unsupported("invalid managed Reader max_reconnects"))?;
        for reader in [&mut a, &mut b] {
            reader.max_reconnects = retries;
            reader.retry_origin = "EXPLICIT";
        }
    }
    let ids = pair.assets.clone();
    let refresh = rt.rolling.as_ref().unwrap().reader_refresh.clone();
    std::thread::Builder::new()
        .name("series-books".into())
        .spawn(move || {
            let mut delay = 250;
            let mut attempts = crate::reader::ManagedAttempts::new(a.max_reconnects);
            while !cancel.load(Ordering::Acquire) && jsonutil::now_ns() < end_ns && attempts.begin() {
                let (tx, rx) = mpsc::sync_channel(128);
                let generation = refresh.load(Ordering::Acquire);
                let input = |link| {
                    Some(PairInput {
                        link,
                        end_ns,
                        cancel: cancel.clone(),
                        refresh: refresh.clone(),
                        generation,
                    })
                };
                let mirror = input(PairLink::Mirror(rx));
                let other = b.clone();
                let Ok(peer) = std::thread::Builder::new()
                    .name("series-mirror".into())
                    .spawn(move || run_config(other, mirror))
                else {
                    break;
                };
                let started = Instant::now();
                let outcome = run_config(a.clone(), input(PairLink::Socket(ids.clone(), tx)));
                let second = peer.join();
                if jsonutil::now_ns() >= end_ns || cancel.load(Ordering::Acquire) {
                    break;
                }
                let _ = jsonutil::save(
                    &archive.join("retry.json"),
                    &Json::object()
                        .set("generation", Json::int(a.source_generation as i64))
                        .set("retry_exhausted", Json::Bool(!attempts.available()))
                        .set("socket_error", Json::Bool(outcome.is_err()))
                        .set("mirror_error", Json::Bool(!matches!(second, Ok(Ok(())))))
                        .set("time_ns", Json::int(jsonutil::now_ns())),
                );
                if !attempts.available() { break; }
                a.source_generation += 1;
                b.source_generation = a.source_generation;
                if started.elapsed() >= Duration::from_secs(10) {
                    delay = 250
                }
                std::thread::sleep(Duration::from_millis(delay));
                delay = (delay * 2).min(5000);
            }
        })
        .map_err(|_| EconError::Unsupported("series Reader supervisor"))?;
    Ok(())
}
