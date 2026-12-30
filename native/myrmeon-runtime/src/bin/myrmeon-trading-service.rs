//! myrmeon-trading-service: Economic Core + Gateway in one trusted process.

use std::path::PathBuf;

fn main() {
    if myrmeon_runtime::cli::print_info(
        env!("CARGO_BIN_NAME"),
        concat!(
            "--config FILE | --local-covered-paper WORKSPACE LANE WORKER_SHA256 HEADER_SHA256 HEAD_SHA256",
            " | --local-cash-paper REQUEST_SHA256 THROUGH [PRIOR_SHA256 [PAGE_SHA256]]"
        ),
    ) {
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--local-cash-paper")) {
        let args: Vec<_> = std::env::args().skip(2).collect();
        let usage = || -> ! {
            eprintln!("usage: --local-cash-paper REQUEST_SHA256 THROUGH [PRIOR_SHA256 [PAGE_SHA256]]");
            std::process::exit(2);
        };
        let [pin, count, rest @ ..] = args.as_slice() else { usage() };
        if rest.len() > 2 { usage() }
        let through = count.parse::<usize>().unwrap_or_else(|_| usage());
        match myrmeon_runtime::local_depth::run_cash_paper(
            std::io::stdin().lock(), pin, through, rest.first().map(String::as_str),
            rest.get(1).map(String::as_str),
        ) {
            Ok(report) => println!("{}", report.canonical_string()),
            Err(error) => {
                eprintln!("LOCAL_CASH_PAPER_REFUSED {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    #[cfg(feature = "local-covered-journal")]
    if let Some(command @ ("--inspect-covered-custody" | "--recover-covered-custody")) =
        std::env::args().nth(1).as_deref()
    {
        let args: Vec<_> = std::env::args().skip(2).collect();
        let (pin, target) = match (command, args.as_slice()) {
            ("--inspect-covered-custody", [pin]) => (pin, None),
            ("--recover-covered-custody", [pin, target]) => (pin, Some(target.as_str())),
            _ => {
                eprintln!("COVERED_CUSTODY_REFUSED arguments");
                std::process::exit(2);
            }
        };
        if let Err(err) = myrmeon_runtime::service::covered_paper::recover_custody(pin, target) {
            eprintln!("COVERED_CUSTODY_REFUSED {err}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures",
        feature = "local-covered-journal"
    ))]
    if let Some(profile @ ("--inspect-covered-archive" | "--inspect-covered-journal")) =
        std::env::args_os()
            .nth(1)
            .as_deref()
            .and_then(|s| s.to_str())
    {
        let args: Vec<_> = std::env::args().skip(2).collect();
        let [pin] = args.as_slice() else {
            eprintln!("usage: <controlled inspection profile> WITNESS_SHA256");
            std::process::exit(2);
        };
        if let Err(err) = myrmeon_runtime::service::covered_paper::inspect_publication(
            pin,
            profile == "--inspect-covered-journal",
        ) {
            eprintln!("COVERED_INSPECTION_REFUSED {err}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    if let Some(run) = match std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(|s| s.to_str())
    {
        Some("--covered-paper") => {
            Some(myrmeon_runtime::service::covered_paper::run as fn(&str, &str, &str, &str) -> _)
        }
        #[cfg(feature = "local-covered-journal")]
        Some("--replace-covered-journal") => Some(
            myrmeon_runtime::service::covered_paper::replace_journal
                as fn(&str, &str, &str, &str) -> _,
        ),
        #[cfg(feature = "local-covered-journal")]
        Some("--covered-paper-journal") => Some(
            myrmeon_runtime::service::covered_paper::run_journal as fn(&str, &str, &str, &str) -> _,
        ),
        _ => None,
    } {
        let args: Vec<_> = std::env::args().skip(2).collect();
        let [lane, worker, header, head] = args.as_slice() else {
            eprintln!(
                "usage: <controlled PAPER profile> LANE WORKER_SHA256 HEADER_SHA256 HEAD_SHA256"
            );
            std::process::exit(2);
        };
        if let Err(err) = run(lane, worker, header, head) {
            eprintln!("COVERED_PAPER_REFUSED {err}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--local-covered-paper")) {
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        let [workspace, lane, worker, header, head] = args.as_slice() else {
            eprintln!("usage: --local-covered-paper WORKSPACE LANE WORKER_SHA256 HEADER_SHA256 HEAD_SHA256");
            std::process::exit(2);
        };
        myrmeon_runtime::installed_selection::require_writer();
        if let Err(err) = myrmeon_runtime::service::run_local_covered_paper(
            std::path::Path::new(workspace),
            lane.to_str().unwrap_or_default(),
            worker.to_str().unwrap_or_default(),
            header.to_str().unwrap_or_default(),
            head.to_str().unwrap_or_default(),
        ) {
            eprintln!("LOCAL_COVERED_PAPER_REFUSED {err}");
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
        eprintln!("usage: myrmeon-trading-service --config <service.json>");
        std::process::exit(2);
    };
    myrmeon_runtime::installed_selection::require_writer();
    let run = myrmeon_runtime::cpu_affinity::child_startup(
        myrmeon_runtime::cpu_affinity::Role::Backend,
        &config,
    )
    .and_then(|()| myrmeon_runtime::service::run(&config));
    if let Err(err) = run {
        myrmeon_runtime::faults::terminal("TRADING_SERVICE", &config, &err);
        eprintln!("trading service failed: {err}");
        std::process::exit(1);
    }
}
