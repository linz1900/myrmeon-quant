//! myrmeon-supervisor

use std::path::PathBuf;
use std::process::{Command, Stdio};

fn main() {
    if myrmeon_runtime::cli::print_info(env!("CARGO_BIN_NAME"), "--config FILE | --backtest-service PYTHON MCP_ENTRYPOINT | --cpu-topology | --cpu-plan FILE | --cpu-ui FILE PYTHON DASHBOARD PORT") {
        return;
    }
    let explicit: Vec<_> = std::env::args_os().skip(1).collect();
    if let [action, python, entrypoint] = explicit.as_slice() {
        if action == "--backtest-service" {
            let status = Command::new(python)
                .arg(entrypoint)
                .arg("--backtest-service")
                .stdin(Stdio::null())
                .status();
            match status {
                Ok(status) if status.success() => return,
                Ok(status) => std::process::exit(status.code().unwrap_or(1)),
                Err(error) => {
                    eprintln!("could not start Myrmeon backtest service: {error}");
                    std::process::exit(1);
                }
            }
        }
    }
    if let [action, config, python, dashboard, port] = explicit.as_slice() {
        if action == "--cpu-ui" {
            use std::path::Path;
            let Some(port) = port.to_str().and_then(|port| port.parse::<u16>().ok()) else {
                eprintln!("CPU_AFFINITY_UI_INVALID_PORT");
                std::process::exit(2);
            };
            if let Err(error) = myrmeon_runtime::cpu_affinity::launch_ui(
                Path::new(config), Path::new(python), Path::new(dashboard), port,
            ) {
                eprintln!("{error}");
                std::process::exit(2);
            }
            return;
        }
    }
    let diagnostics = match explicit.as_slice() {
        [action] if action == "--cpu-topology" => Some(myrmeon_runtime::cpu_affinity::topology()),
        [action, path] if action == "--cpu-plan" => Some(myrmeon_runtime::cpu_affinity::preview(std::path::Path::new(path))),
        _ => None,
    };
    if let Some(result) = diagnostics {
        match result {
            Ok(output) => println!("{}", output.canonical_string()),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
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
        eprintln!("usage: myrmeon-supervisor --config <json>");
        std::process::exit(2);
    };
    if let Err(err) = myrmeon_runtime::supervisor::run(&config) {
        myrmeon_runtime::faults::terminal("SUPERVISOR", &config, &err);
        eprintln!("myrmeon-supervisor failed: {err}");
        std::process::exit(1);
    }
}
