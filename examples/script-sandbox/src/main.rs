#![forbid(unsafe_code)]

//! Synchronous, Tokio-free BEAM rule evaluation inside `ScriptSandbox` using only
//! `dreamvm = { default-features = false, features = ["beam-core"] }`.

use dreamvm::codec::Bytes;
use dreamvm::prelude::Atom;
use dreamvm::sandbox::{
    ExhaustionPolicy, IsolateMemoryQuota, SandboxSurface, ScriptEvalError, ScriptSandbox,
};

const PRICING_RULES_BEAM: &[u8] = include_bytes!("../fixtures/pricing_rules.beam");

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::PureScript)
        .with_memory_quota(IsolateMemoryQuota {
            max_total_bytes: 2 * 1024 * 1024,
            max_binary_bytes: 256 * 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::default()
        })
        .with_beam_module(PRICING_RULES_BEAM)
        .build()?;

    let (tag, net, fee, total): (Atom, i64, i64, i64) =
        sandbox.eval_call("pricing_rules", "quote", (120_i64, 20_i64), 50_000)?;
    println!("quote: tag={tag} net={net} fee={fee} total={total}");

    let fib20: i64 = sandbox.eval_call("pricing_rules", "fib", (20_i64,), 50_000)?;
    println!("fib(20): {fib20}");

    let os_blocked =
        sandbox.eval_call::<(), String>("pricing_rules", "try_forbidden_os", (), 50_000);
    println!(
        "os:cmd blocked: {}",
        matches!(os_blocked, Err(ScriptEvalError::Exception { .. }))
    );

    let self_blocked =
        sandbox.eval_call::<(), Atom>("pricing_rules", "try_forbidden_self", (), 50_000);
    println!(
        "self() blocked: {}",
        matches!(self_blocked, Err(ScriptEvalError::Exception { .. }))
    );

    let direct_self = sandbox.eval_call::<(), Atom>("erlang", "self", (), 50_000);
    println!(
        "direct erlang:self blocked: {}",
        matches!(direct_self, Err(ScriptEvalError::Undef { .. }))
    );

    let fuel_hit = sandbox.eval_call::<(i64,), i64>("pricing_rules", "spin", (0_i64,), 2_000);
    println!(
        "infinite loop bounded: {}",
        matches!(
            fuel_hit,
            Err(ScriptEvalError::FuelExhausted { budget_reds: 2_000 })
        )
    );

    let mem_hit = sandbox.eval_call::<(i64,), Bytes>(
        "pricing_rules",
        "try_binary_bomb",
        (1_048_576_i64,),
        50_000,
    );
    println!(
        "binary bomb bounded: {}",
        matches!(mem_hit, Err(ScriptEvalError::MemoryQuotaExceeded))
    );

    Ok(())
}
