//! myrmeon-reader

use std::path::PathBuf;

fn main() {
    if myrmeon_runtime::cli::print_info(env!("CARGO_BIN_NAME"), "--config FILE | --public-stream | --market-catalog | --stream-local-market HEADER_SHA256 | --custom-binding | --polymarket-claims | --polymarket-receipt | --polymarket-resolution | --polymarket-redemption-receipt") {
        return;
    }
    let mut args = std::env::args().skip(1);
    let mut config: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--stream-local-market" => {
                let Some(pin) = args.next().filter(|_| config.is_none() && args.next().is_none()) else {
                    eprintln!("usage: myrmeon-reader --stream-local-market HEADER_SHA256");
                    std::process::exit(2);
                };
                if let Err(error) = myrmeon_runtime::local_depth::market_table::observe(
                    std::io::stdin().lock(), std::io::stdout().lock(), &pin,
                ) {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
                return;
            }
            "--custom-binding" => {
                use myrmeon_core::{error::EconError, json::Json};
                use myrmeon_runtime::custom_source::MAX_LINE;
                use std::io::Read;
                let mut text = String::new();
                let result = std::io::stdin().take(MAX_LINE as u64 + 1)
                    .read_to_string(&mut text)
                    .map_err(|e| EconError::InvalidInput(e.to_string()))
                    .and_then(|size| {
                        if size > MAX_LINE || args.next().is_some() || config.is_some() {
                            return Err(EconError::InvalidInput("expected only a CUSTOM binding on stdin".into()));
                        }
                        myrmeon_runtime::reader::custom_binding(&Json::parse(&text)?)
                    });
                match result {
                    Ok(binding) => println!("{}", binding.to_json().canonical_string()),
                    Err(error) => {
                        eprintln!("{error}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--polymarket-claims" | "--polymarket-receipt" | "--polymarket-resolution" | "--polymarket-redemption-receipt" => {
                use std::io::Read;
                let mut text = String::new();
                let result = std::io::stdin()
                    .read_to_string(&mut text)
                    .map_err(|e| myrmeon_core::error::EconError::InvalidInput(e.to_string()))
                    .and_then(|_| myrmeon_core::json::Json::parse(&text))
                    .and_then(|input| {
                        if arg == "--polymarket-claims" {
                            return myrmeon_runtime::polymarket::describe_markets(&input);
                        }
                        #[cfg(feature = "polymarket-native")]
                        {
                            match arg.as_str() {
                                "--polymarket-resolution" => myrmeon_runtime::polymarket::positions::inspect_redemption(&input),
                                "--polymarket-redemption-receipt" => myrmeon_runtime::polymarket::positions::inspect_redemption_transaction(&input),
                                _ => myrmeon_runtime::polymarket::receipt::describe(&input),
                            }
                        }
                        #[cfg(not(feature = "polymarket-native"))]
                        {
                            Err(myrmeon_core::error::EconError::Unsupported(
                                "Polymarket native support is not included in this build",
                            ))
                        }
                    });
                match result {
                    Ok(summary) => println!("{}", summary.canonical_string()),
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--public-stream" if config.is_none() && args.next().is_none() => {
                if myrmeon_runtime::reader::public_stream().is_err() {
                    eprintln!("PUBLIC_STREAM_UNAVAILABLE");
                    std::process::exit(1);
                }
                return;
            }
            "--market-catalog" => {
                let wire =
                    myrmeon_core::wire_capabilities::wire_catalog().expect("registered adapters");
                let result = myrmeon_core::json::Json::object()
                    .set(
                        "schema",
                        myrmeon_core::json::Json::str("myrmeon-reader-catalog/1"),
                    )
                    .set("wire", wire);
                println!("{}", result.canonical_string());
                return;
            }
            "--config" => config = args.next().map(PathBuf::from),
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let Some(config) = config else {
        eprintln!("usage: myrmeon-reader --config <json>");
        std::process::exit(2);
    };
    myrmeon_runtime::installed_selection::require_writer();
    let run = myrmeon_runtime::cpu_affinity::child_startup(
        myrmeon_runtime::cpu_affinity::Role::Backend, &config,
    ).and_then(|()| myrmeon_runtime::reader::run(&config));
    if let Err(err) = run {
        myrmeon_runtime::faults::terminal("READER", &config, &err);
        eprintln!("myrmeon-reader failed: {err}");
        std::process::exit(1);
    }
}
