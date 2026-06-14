use std::env;

use udp_multiplexer::helpers::app_config::AppConfig;
use udp_multiplexer::models::input::Input;
use udp_multiplexer::models::output::Output;
use udp_multiplexer::{run_multiplexer, set_debug};

struct Args {
    config_path: String,
    debug: bool,
}

fn parse_args() -> Args {
    let mut config_path: Option<String> = None;
    let mut debug = false;
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" => config_path = Some(args.next().expect("--config requires a path")),
            "-d" | "--debug" => debug = true,
            "-h" | "--help" => {
                println!("usage: udp_multiplexer [--config PATH] [--debug]");
                println!("  --config PATH   config file to load (default: config.toml)");
                println!("  -d, --debug     log every packet received and forwarded to the CLI");
                println!("  env: ROVE_CONFIG=PATH overrides the default config path");
                println!("  env: ROVE_DEBUG=1   enables --debug");
                std::process::exit(0);
            }
            other => {
                eprintln!("unknown argument: {}", other);
                std::process::exit(2);
            }
        }
    }

    let config_path = config_path
        .or_else(|| env::var("ROVE_CONFIG").ok())
        .unwrap_or_else(|| "config.toml".to_string());

    if !debug {
        debug = matches!(
            env::var("ROVE_DEBUG").ok().as_deref(),
            Some("1") | Some("true") | Some("TRUE")
        );
    }

    Args { config_path, debug }
}

fn main() {
    let Args { config_path, debug } = parse_args();
    set_debug(debug);

    let app = match AppConfig::new(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "CRITICAL: Failed to load configuration from '{}': {}",
                config_path, e
            );
            std::process::exit(1);
        }
    };

    println!("Using config: {}", config_path);
    println!("Debug logging: {}", if debug { "ON (per-packet)" } else { "off" });
    println!("Scanning Protobuf path: {}", app.path_to_protobuf);
    println!(
        "Loaded {} layer(s). global emit_interval={:?} staleness={:?}",
        app.layers.len(),
        app.emit_interval,
        app.staleness,
    );
    for layer in &app.layers {
        println!(
            "  Layer '{}' [emit={:?} staleness={:?}]",
            layer.name, layer.emit_interval, layer.staleness
        );
        for input in &layer.inputs {
            let kind = match input {
                Input::Udp { .. } => "UDP",
                Input::Http { .. } => "HTTP",
            };
            println!(
                "    input  [{}] {} prio={} proto={}",
                kind,
                input.describe(),
                input.priority(),
                input.protobuf()
            );
        }
        for output in &layer.outputs {
            let kind = match output {
                Output::Udp { .. } => "UDP",
                Output::Http { .. } => "HTTP",
            };
            println!(
                "    output [{}] {} proto={}",
                kind,
                output.describe(),
                output.protobuf()
            );
        }
    }

    run_multiplexer(app);
}
