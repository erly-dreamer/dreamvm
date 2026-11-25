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
    assert_eq!((tag.as_str(), net, fee, total), ("ok", 100, 10, 110));
    println!("quote: tag={tag} net={net} fee={fee} total={total}");

    let fib20: i64 = sandbox.eval_call("pricing_rules", "fib", (20_i64,), 50_000)?;
    assert_eq!(fib20, 6_765);
    println!("fib(20): {fib20}");

    for (function, label) in [
        ("try_forbidden_os", "os:cmd"),
        ("try_forbidden_self", "self()"),
    ] {
        let result = sandbox.eval_call_raw("pricing_rules", function, &[], 50_000);
        assert!(
            matches!(&result, Err(ScriptEvalError::Exception { class, reason })
                if class == "error" && reason.as_atom().is_some_and(|atom| atom.as_str() == "undef")),
            "expected error:undef from {function}, got {result:?}"
        );
        println!("{label} blocked: true");
    }

    let direct_self = sandbox.eval_call::<(), Atom>("erlang", "self", (), 50_000);
    assert!(
        matches!(&direct_self, Err(ScriptEvalError::Undef { module, function, arity: 0 })
            if module == "erlang" && function == "self"),
        "expected Undef for direct erlang:self/0, got {direct_self:?}"
    );
    println!("direct erlang:self blocked: true");

    let fuel_hit = sandbox.eval_call::<(i64,), i64>("pricing_rules", "spin", (0_i64,), 2_000);
    assert!(
        matches!(
            fuel_hit,
            Err(ScriptEvalError::FuelExhausted { budget_reds: 2_000 })
        ),
        "expected spin/1 to exhaust its reduction budget, got {fuel_hit:?}"
    );
    println!("infinite loop bounded: true");

    let mem_hit = sandbox.eval_call::<(i64,), Bytes>(
        "pricing_rules",
        "try_binary_bomb",
        (1_048_576_i64,),
        50_000,
    );
    assert!(
        matches!(mem_hit, Err(ScriptEvalError::MemoryQuotaExceeded)),
        "expected try_binary_bomb/1 to exceed its quota, got {mem_hit:?}"
    );
    println!("binary bomb bounded: true");

    Ok(())
}
