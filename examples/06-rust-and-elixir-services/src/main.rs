//! A Rust program that embeds DREAM and runs an Elixir application next to a
//! Rust service.
//!
//! `main` runs the four steps described in `README.md`. Each step is a small
//! function so the walkthrough reads top to bottom.

mod tax_import;

use std::collections::HashMap;
use std::time::Duration;

use dreamvm::imports::ImportError;
use dreamvm::prelude::*;
use dreamvm::resources::Resource;
use rust_and_elixir_services::catalog_resource::CatalogIndex;
use rust_and_elixir_services::stock_service::{Price, UnitPrice};
use tax_import::tax_policy;

type Error = Box<dyn std::error::Error + Send + Sync>;

/// How long Rust waits for one call into the VM.
const TIMEOUT: Duration = Duration::from_secs(30);

const CHECKOUT: &str = "Elixir.Fulfillment.Checkout";

/// An order summary from `Fulfillment.Checkout.place_order/3`. A struct with
/// named fields decodes from an Elixir map with the same atom keys.
#[derive(Debug, PartialEq, Eq, Decode)]
struct OrderSummary {
    remaining: u32,
    subtotal_cents: i64,
    tax_cents: i64,
}

/// What the walkthrough observed, so the test below can check it.
// `main` only checks the shutdown; the test reads the rest.
#[allow(dead_code)]
#[derive(Debug)]
struct Report {
    order: OrderSummary,
    german_tax: i64,
    unknown_region_error: String,
    catalog_lookups: u64,
    cache_state: HashMap<Atom, OwnedTerm>,
    reload: Reload,
    shutdown: ShutdownOutcome,
}

fn main() -> Result<(), Error> {
    let report = run()?;
    if report.shutdown != ShutdownOutcome::Drained {
        return Err(format!("DREAM stopped without draining: {:?}", report.shutdown).into());
    }
    Ok(())
}

fn run() -> Result<Report, Error> {
    // Step 1: Boot DREAM from dreamvm.toml. Starting the `fulfillment`
    // application starts the Rust inventory cache under its supervisor.
    let vm = Vm::start_blocking(VmConfig::from_project()?)?;
    let node = vm.node();
    let order = step_1_place_order(node)?;

    // Step 2: Rust prices a poster with the cache, then asks Elixir's
    // TaxPolicy for the tax through a typed import.
    let cache = node
        .whereis("inventory_cache")
        .ok_or("the fulfillment application did not start :inventory_cache")?;
    let poster = Price {
        sku: "poster".to_owned(),
    };
    let UnitPrice::UnitPrice(poster) = cache.call_blocking(poster, TIMEOUT)? else {
        return Err("the catalog has no poster".into());
    };
    let german_tax = tax_policy::calculate_blocking(node, "DE".to_owned(), poster, TIMEOUT)?;
    println!("Step 2: a {poster} cent poster has {german_tax} cents of German tax");
    let unknown_region_error = step_2_unknown_region(node, poster)?;

    // Step 3: Get the shared catalog back from Elixir and inspect the cache.
    let (catalog_lookups, cache_state) = step_3_share_and_inspect(node)?;

    // Step 4: Replace TaxPolicy with a new version while the Rust service
    // keeps running.
    let reload = step_4_reload(node, &cache, poster)?;

    let shutdown = vm.stop_blocking();
    Ok(Report {
        order,
        german_tax,
        unknown_region_error,
        catalog_lookups,
        cache_state,
        reload,
        shutdown,
    })
}

/// Elixir's `Checkout.place_order("mug", 2, "US-CA")`, which prices and
/// reserves the order through the Rust cache.
fn step_1_place_order(node: &Node) -> Result<OrderSummary, Error> {
    // Arguments of different Rust types are encoded to `OwnedTerm` first.
    let args = [
        OwnedTerm::encode(&"mug".to_owned())?,
        OwnedTerm::encode(&2_i64)?,
        OwnedTerm::encode(&"US-CA".to_owned())?,
    ];
    let order: Result<OrderSummary, OwnedTerm> =
        node.eval_blocking(CHECKOUT, "place_order", &args, TIMEOUT)?;
    let order = order.map_err(|reason| format!("place_order failed: {reason:?}"))?;
    println!("Step 1: Elixir placed an order through the Rust cache: {order:?}");
    Ok(order)
}

/// TaxPolicy raises for a region it has no rate for. The raise reaches Rust
/// as `ImportError::Raised`, carrying the Elixir exception.
fn step_2_unknown_region(node: &Node, subtotal: i64) -> Result<String, Error> {
    match tax_policy::calculate_blocking(node, "Atlantis".to_owned(), subtotal, TIMEOUT) {
        Err(ImportError::Raised(exception)) => {
            let message: String =
                node.eval_blocking("Elixir.Exception", "message", &[exception.reason], TIMEOUT)?;
            println!("Step 2: Atlantis -> ImportError::Raised: {message}");
            Ok(message)
        }
        other => Err(format!("expected TaxPolicy to raise, got {other:?}").into()),
    }
}

/// Reads the catalog through the reference Elixir holds, then shows the
/// cache's state as `:dreamvm_native.inspect_state/1` reports it.
fn step_3_share_and_inspect(node: &Node) -> Result<(u64, HashMap<Atom, OwnedTerm>), Error> {
    let catalog: Resource<CatalogIndex> = call_checkout(node, "catalog")?;
    let lookups = catalog.with_value(CatalogIndex::lookups)?;
    println!("Step 3: the catalog handle Elixir holds has served {lookups} lookups");

    let state: OwnedTerm = call_checkout(node, "cache_state")?;
    let shown: String = node.eval_blocking(
        "Elixir.Kernel",
        "inspect",
        std::slice::from_ref(&state),
        TIMEOUT,
    )?;
    println!("Step 3: cache state seen from Elixir: {shown}");
    Ok((lookups, state.decode()?))
}

/// The next version of `TaxPolicy`, which Step 4 loads into the running VM.
const TAX_POLICY_UPDATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/beam/updates/tax_policy.ex");

/// What Step 4 observed after replacing `TaxPolicy`, read by the test below.
#[allow(dead_code)]
#[derive(Debug)]
struct Reload {
    german_tax: i64,
    same_cache_pid: bool,
    reservations: u32,
}

/// Compiles the updated `TaxPolicy` into the running VM, prices the poster
/// again, and checks that the cache is the same process with the same
/// reservations.
fn step_4_reload(node: &Node, cache: &ProcessHandle, poster: i64) -> Result<Reload, Error> {
    // `Code.compile_file/1` compiles and loads the module, replacing the
    // version Mix built. Elixir prints a "redefining module" warning.
    let _: OwnedTerm = node.eval_blocking(
        "Elixir.Code",
        "compile_file",
        &[TAX_POLICY_UPDATE.to_owned()],
        TIMEOUT,
    )?;
    let german_tax = tax_policy::calculate_blocking(node, "DE".to_owned(), poster, TIMEOUT)?;
    let same_cache_pid = node.whereis("inventory_cache").map(|c| c.pid()) == Some(cache.pid());
    let state: HashMap<Atom, OwnedTerm> = call_checkout(node, "cache_state")?;
    let reservations = reservations(&state)?;
    println!(
        "Step 4: after the TaxPolicy update the poster has {german_tax} cents of German tax; \
         same cache process: {same_cache_pid}, reservations kept: {reservations}"
    );
    Ok(Reload {
        german_tax,
        same_cache_pid,
        reservations,
    })
}

/// Calls a zero-argument function of `Fulfillment.Checkout`.
fn call_checkout<T: for<'a> Decode<'a>>(node: &Node, function: &str) -> Result<T, Error> {
    Ok(node.eval_blocking(CHECKOUT, function, &[] as &[i64], TIMEOUT)?)
}

fn reservations(state: &HashMap<Atom, OwnedTerm>) -> Result<u32, Error> {
    let field = state
        .get(&atom("reservations"))
        .ok_or("no reservations field")?;
    Ok(field.decode()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walkthrough_shares_state_between_rust_and_elixir() {
        let report = run().expect("walkthrough runs");

        // 2 mugs at 12.00 with 7.25% California tax; 5 - 2 mugs remain.
        assert_eq!(
            report.order,
            OrderSummary {
                remaining: 3,
                subtotal_cents: 2_400,
                tax_cents: 174,
            }
        );
        // 19% German tax on a 25.00 poster.
        assert_eq!(report.german_tax, 475);
        assert_eq!(
            report.unknown_region_error,
            "no tax rate for region \"Atlantis\""
        );
        // Every lookup went through one shared catalog: the mug order and the
        // poster price.
        assert_eq!(report.catalog_lookups, 2);

        assert_eq!(reservations(&report.cache_state).unwrap(), 1);
        assert_eq!(
            report.cache_state[&atom("warehouse_api_key")]
                .decode::<Atom>()
                .unwrap(),
            atom("$redacted")
        );
        assert!(!report.cache_state.contains_key(&atom("catalog")));

        // The updated TaxPolicy charges 20% in Germany; the cache is the same
        // process and still holds the mug reservation.
        assert_eq!(report.reload.german_tax, 500);
        assert!(report.reload.same_cache_pid);
        assert_eq!(report.reload.reservations, 1);
        assert_eq!(report.shutdown, ShutdownOutcome::Drained);
    }
}
