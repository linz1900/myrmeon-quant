//! myrmeon-strategy-worker

use std::path::PathBuf;

fn main() {
    if myrmeon_runtime::cli::print_info(env!("CARGO_BIN_NAME"), "--config FILE") {
        return;
    }
    #[cfg(feature = "interval")]
    if std::env::args().nth(1).as_deref() == Some("--interval-series-plan") {
        if let Err(err) = myrmeon_runtime::interval_rollover::prepare() {
            eprintln!("series plan: {err}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "interval")]
    if std::env::args().nth(1).as_deref() == Some("--interval-series") {
        if let Err(err) = myrmeon_runtime::interval_rollover::run_series() {
            eprintln!("interval series: {err}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "interval")]
    if let Some(mode @ ("--interval-rollover-recorded" | "--interval-rollover-shadow")) =
        std::env::args().nth(1).as_deref()
    {
        if let Err(err) = myrmeon_runtime::interval_rollover::worker(mode.ends_with("-shadow")) {
            eprintln!("interval rollover Worker: {err}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "interval")]
    if let Some(mode @ ("--interval-shadow" | "--interval-recorded")) = std::env::args().nth(1).as_deref() {
        if let Err(err) = myrmeon_runtime::backtest::interval::worker(mode == "--interval-shadow") {
            eprintln!("interval Worker: {err}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "interval")]
    if std::env::args().nth(1).as_deref()  .is_some_and(|arg| matches!(arg, "--interval-paper" | "--interval-paper-manifest" | "--interval-live" | "--interval-live-manifest")) {
        if let Err(err) = myrmeon_runtime::interval_paper::worker() {
            eprintln!("interval Paper Worker: {err}");
            std::process::exit(1);
        }
        return;
    }
    let mut args = std::env::args().skip(1);
    let mut config: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => config = args.next().map(PathBuf::from),
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let Some(config) = config else {
        eprintln!("usage: myrmeon-strategy-worker --config <json>");
        std::process::exit(2);
    };
    let run = myrmeon_runtime::cpu_affinity::child_startup(
        myrmeon_runtime::cpu_affinity::Role::Backend, &config,
    ).and_then(|()| myrmeon_runtime::worker::run(&config));
    if let Err(err) = run {
        myrmeon_runtime::faults::terminal("WORKER", &config, &err);
        eprintln!("myrmeon-strategy-worker failed: {err}");
        std::process::exit(1);
    }
}
