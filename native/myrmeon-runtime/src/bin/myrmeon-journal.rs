//! myrmeon-journal

use std::path::PathBuf;

fn main() {
    if myrmeon_runtime::cli::print_info(env!("CARGO_BIN_NAME"), "--config FILE") {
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
        eprintln!("usage: myrmeon-journal --config <json>");
        std::process::exit(2);
    };
    myrmeon_runtime::installed_selection::require_writer();
    let run = myrmeon_runtime::cpu_affinity::child_startup(
        myrmeon_runtime::cpu_affinity::Role::Backend, &config,
    ).and_then(|()| myrmeon_runtime::journal::run(&config));
    if let Err(err) = run {
        myrmeon_runtime::faults::terminal("JOURNAL", &config, &err);
        eprintln!("myrmeon-journal failed: {err}");
        std::process::exit(1);
    }
}
