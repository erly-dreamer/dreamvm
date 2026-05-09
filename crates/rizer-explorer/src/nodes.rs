//! `nodes` subcommand: EPMD names request, no cluster connection needed.

use std::io::Write;

use rizer_epmd_blocking::ConnectOptions;

use crate::args::NodesArgs;
use crate::connect::parse_epmd_addr;
use crate::error::{EXIT_IO, EXIT_SUCCESS, EXIT_USAGE};
use crate::render::Tabular;

/// Run `rizer-explorer nodes`.
///
/// Queries the EPMD daemon via `rizer_epmd_blocking::names` and prints
/// one `name  port` row per registered node.
pub fn run_nodes(args: &NodesArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    let (host, port) = match parse_epmd_addr(&args.epmd) {
        Ok(p) => p,
        Err(e) => {
            writeln!(stderr, "error: {e}").ok();
            return EXIT_USAGE;
        }
    };

    // Pre-resolve the host as an IP literal when possible. A non-literal
    // host (e.g. a DNS name) leaves `address: None` so the EPMD adapter
    // performs DNS resolution itself rather than silently coercing to
    // localhost on parse failure.
    let opts = ConnectOptions {
        port,
        address: host.parse::<std::net::IpAddr>().ok(),
        ..ConnectOptions::default()
    };

    let response = match rizer_epmd_blocking::names(&host, &opts) {
        Ok(r) => r,
        Err(e) => {
            writeln!(stderr, "error: could not query EPMD at {host}:{port}: {e}").ok();
            return EXIT_IO;
        }
    };

    let mut table = Tabular::new(vec!["name".to_owned(), "port".to_owned()]);
    for entry in &response.entries {
        table.push_row(vec![entry.name.clone(), entry.port.to_string()]);
    }
    table.render(stdout).ok();

    EXIT_SUCCESS
}
