//! myrmeon-runtime: trusted services, adapters, journal, supervisor and replay driver.
//!
//! Every component builds on `myrmeon-core` (the single financial kernel) and
//! `myrmeon-platform` (IPC, clocks, processes, durability, PostgreSQL).

pub mod adapter;
pub mod backtest;
pub mod binance;
pub mod cli;
pub mod control_client;
pub mod cpu_affinity;
pub mod credentials;
pub mod faults;
pub mod gateway;
pub mod historical_adapter;
pub mod history;
pub mod installed_selection;
mod historical_parquet;
#[cfg(feature = "interval")]
pub mod interval_paper;
#[cfg(feature = "interval")]
pub mod interval_rollover;
pub mod journal;
pub mod local_depth;
#[cfg(test)]
mod local_spot_probe;
mod economic_checkpoint;
pub(crate) mod instrument_precision;
pub mod market_adapter;
mod market_publication;
pub mod jsonutil;
pub mod polymarket;
mod native_http;
mod reconciliation;
mod account_watch;
mod lag_sample;
mod exchange_network;
mod product_env;
mod perp_config;
pub mod protocol;
pub mod reader;
pub mod custom_source;
pub mod recovery;
#[cfg(windows)]
mod service_winsock_send;
pub mod service;
pub mod supervisor;
pub mod venue;
pub mod worker;
mod python_worker;
pub use python_worker::run_profile_replay;
mod worker_checkpoint;
mod worker_adoption;

pub mod research;
