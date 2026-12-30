//! myrmeon-strategy-worker

use std::path::PathBuf;

fn main() {
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(myrmeon_runtime::worker::fill_history::FLAG))
    {
        if std::env::args_os().len() != 2 || myrmeon_runtime::worker::fill_history::serve().is_err() {
            std::process::exit(1);
        }
        return;
    }
    if myrmeon_runtime::cli::print_info(env!("CARGO_BIN_NAME"), "--config FILE") {
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--local-depth-worker")) {
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        let [pin] = args.as_slice() else {
            eprintln!("usage: --local-depth-worker INSTALL_SHA256");
            std::process::exit(2);
        };
        myrmeon_runtime::installed_selection::require_writer();
        if let Err(e) = myrmeon_runtime::worker::covered::run(pin.to_str().unwrap_or_default()) {
            eprintln!("LOCAL_WORKER_REFUSED {e}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--recover-paper-rejection")) {
        let args: Vec<_> = std::env::args().skip(2).collect();
        match myrmeon_runtime::worker::held_rejection::run(&args) {
            Ok(reply) => println!("{}", reply.canonical_string()),
            Err(err) => {
                eprintln!("read-only receipt failed: {err}");
                std::process::exit(1);
            }
        }
        return;
    }
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--paused-observations")) {
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        let (lane, digest, retry) = match args.as_slice() {
            [lane, digest] => (lane, digest, None),
            [lane, digest, flag, pin] if flag == "--read-step" => (lane, digest, Some(pin.to_string_lossy())),
            _ => {
                eprintln!("usage: --paused-observations LANE HEADER_SHA256 [--read-step FILE_SHA256]");
                std::process::exit(2);
            }
        };
        match myrmeon_runtime::worker::paused::run(std::path::Path::new(lane), &digest.to_string_lossy(), retry.as_deref()) {
            Ok(reply) => println!("{}", reply.canonical_string()),
            Err(err) => {
                eprintln!("paused observations failed: {err}");
                std::process::exit(1);
            }
        }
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
    myrmeon_runtime::installed_selection::require_writer();
    let run = myrmeon_runtime::cpu_affinity::child_startup(
        myrmeon_runtime::cpu_affinity::Role::Backend, &config,
    ).and_then(|()| myrmeon_runtime::worker::run(&config));
    if let Err(err) = run {
        myrmeon_runtime::faults::terminal("WORKER", &config, &err);
        eprintln!("myrmeon-strategy-worker failed: {err}");
        std::process::exit(1);
    }
}
