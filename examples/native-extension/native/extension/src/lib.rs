//! BEAM-callable functions backed by a shared Rust resource.

use dreamvm_native::prelude::*;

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
    Exception::error(Term::atom(Atom::known(reason)))
}

/// Create a counter resource. The returned term can be retained by BEAM code
/// and passed to the other functions in this module.
#[bif(module = "native_extension", name = "new", arity = 1, cost = 5)]
fn new_counter(initial: Term) -> Result<Term, Exception> {
    let initial: u64 = decode_arg(&initial)?;
    Ok(encode_return(Resource::new_nif(Counter { value: initial })))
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
fn add(env: &mut dyn EnvOps, counter: Term, units: Term) -> Result<Term, Exception> {
    let counter: Resource<Counter> = decode_arg(&counter)?;
    let units: u64 = decode_arg(&units)?;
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
    Ok(encode_return(value))
}

/// Read the value stored in the shared resource.
#[bif(module = "native_extension", name = "value", arity = 1, cost = 2)]
fn value(counter: Term) -> Result<Term, Exception> {
    let counter: Resource<Counter> = decode_arg(&counter)?;
    let value = counter
        .with_value(|counter| counter.value)
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(encode_return(value))
}
