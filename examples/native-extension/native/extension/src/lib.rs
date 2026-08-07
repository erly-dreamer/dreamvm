//! BEAM-callable Rust functions backed by a shared, opaque resource.
//!
//! The DREAM-native authoring path: Rust exposed as ordinary
//! `module:function/arity` calls. `#[bif]` publishes `new/1`, `add/2`, and
//! `value/1` on the module `native_extension` with signatures naming `u64`
//! and `Resource<Counter>` directly, so bodies never unpack raw terms.
//! `#[resource]` gives `Counter` an opaque, reference-counted BEAM handle
//! that keeps Rust state across calls. `#[app_env]` generates the
//! `increment_scale` reader over the live OTP application environment,
//! re-read every call, which is why `add/2` takes an `EnvOps` context.
//!
//! See `README.md` and `docs/reference/rust-sdk/native-functions.md`.

use dreamvm_native::bif::{Exception, Term, bif};
use dreamvm_native::config::{AppEnvError, app_env};
use dreamvm_native::env::EnvOps;
use dreamvm_native::process::atom;
use dreamvm_native::resources::{Resource, resource};

#[app_env("native_extension_demo")]
mod config {
    /// Read `increment_scale` from the application's live OTP environment.
    #[env]
    pub fn increment_scale() -> u64;
}

/// State kept in Rust and represented in BEAM as an opaque resource term.
#[resource(name = "native_extension_counter")]
struct Counter {
    value: u64,
}

fn app_env_exception(error: AppEnvError) -> Exception {
    let reason = match error {
        AppEnvError::Undefined { .. } => "missing_increment_scale",
        AppEnvError::Decode { .. } => "invalid_increment_scale",
        AppEnvError::Lookup { .. } => "application_environment_unavailable",
    };
    Exception::error(Term::atom(atom(reason)))
}

/// Create a counter resource. The returned term can be retained by BEAM code
/// and passed to the other functions in this module.
#[bif(module = "native_extension", name = "new", arity = 1, cost = 5)]
fn new_counter(initial: u64) -> Resource<Counter> {
    Resource::new(Counter { value: initial })
}

/// Add `units * increment_scale` and return the new value.
///
/// Reading application configuration needs the caller's non-suspending BIF
/// environment. This function remains short and performs no blocking work.
#[bif(
    module = "native_extension",
    name = "add",
    arity = 2,
    cost = 5,
    wants_env = true
)]
fn add(env: &mut dyn EnvOps, counter: Resource<Counter>, units: u64) -> Result<u64, Exception> {
    let scale = config::increment_scale(env).map_err(app_env_exception)?;
    let increment = units
        .checked_mul(scale)
        .ok_or_else(Exception::badarg_no_interner)?;
    let value = counter
        .with_value_mut(|counter| {
            counter.value = counter
                .value
                .checked_add(increment)
                .ok_or_else(Exception::badarg_no_interner)?;
            Ok::<_, Exception>(counter.value)
        })
        .map_err(|_| Exception::badarg_no_interner())??;
    Ok(value)
}

/// Read the value stored in the shared resource.
#[bif(module = "native_extension", name = "value", arity = 1, cost = 2)]
fn value(counter: Resource<Counter>) -> Result<u64, Exception> {
    let value = counter
        .with_value(|counter| counter.value)
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(value)
}
