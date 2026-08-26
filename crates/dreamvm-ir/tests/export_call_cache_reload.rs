//! Real-`.beam` regression: the per-callsite export cache must invalidate on a
//! hot code reload of the target module.
//!
//! `xcache_caller:call_target/0` makes one cross-module `call_ext` into
//! `xcache_target:val/0`. The two committed target generations resolve `val/0`
//! to DIFFERENT entry offsets -- generation 2 exports `pad/0` ahead of `val/0`,
//! shifting it -- so a cache that failed to invalidate on reload would hand the
//! interpreter the stale generation-1 offset: a misdispatch, the exact
//! stale-dispatch class this guards (there is prior history of a
//! `code:delete`/`purge` dispatch-invalidation bug).
//!
//! The cache stores only that entry offset plus the `(code-load epoch,
//! module-table snapshot id)` it was resolved under. A reload of `xcache_target`
//! changes BOTH keys (a new dispatch-table `Arc` and the owning VM's epoch in
//! `ModuleRegistry::register`), so the stale entry must miss on either axis and
//! re-resolution must serve the new generation's offset. This drives the public
//! cache API with the real offsets a reload produces, against real fixtures
//! lowered from the mise-pinned OTP.

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_loader::parse_beam;
use erly_symbols::Atom;

fn load(name: &str) -> DreamModule {
    let bytes = dreamvm_test_fixtures::fixture_bytes(name);
    let repr = parse_beam(bytes).unwrap_or_else(|e| panic!("parse {name}.beam: {e:?}"));
    lower(&repr, &BifTable::new()).unwrap_or_else(|e| panic!("lower {name}: {e:?}"))
}

/// The instruction offset of `xcache_caller`'s `call_ext` into
/// `xcache_target:val/0` -- the callsite whose cache slot the reload invalidates.
fn call_target_site(caller: &DreamModule, target: &Atom, val: &Atom) -> usize {
    caller
        .instructions
        .iter()
        .position(|i| match i {
            Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => {
                caller.atom(dest.module) == Some(target)
                    && caller.atom(dest.function) == Some(val)
                    && dest.arity == 0
            }
            _ => false,
        })
        .expect("xcache_caller must call xcache_target:val/0 via call_ext")
}

#[test]
fn export_cache_invalidates_on_target_reload() {
    let caller = load("xcache_caller");
    let gen1 = load("xcache_target_gen1");
    let gen2 = load("xcache_target_gen2");

    let val = "val".parse::<Atom>().expect("valid function atom");
    let target = "xcache_target".parse::<Atom>().expect("valid module atom");

    // Real export offsets: generation 2's `pad/0` shifts `val/0`, so the two
    // differ -- that difference is what makes a stale hit observable rather than
    // an accidental pass.
    let off1 = gen1.resolve_exported_function(&val, 0).expect("gen1 val/0");
    let off2 = gen2.resolve_exported_function(&val, 0).expect("gen2 val/0");
    assert_ne!(
        off1, off2,
        "the two generations must resolve val/0 to different offsets for this test to discriminate"
    );

    let site = call_target_site(&caller, &target, &val);

    // First resolution, under (epoch 1, module-table snapshot 0xA1).
    assert_eq!(
        caller.export_call_cache_get(site, 1, 0xA1),
        None,
        "a cold slot misses"
    );
    caller.export_call_cache_put(site, 1, 0xA1, off1);
    assert_eq!(
        caller.export_call_cache_get(site, 1, 0xA1),
        Some(off1),
        "the resolved generation-1 offset is served back"
    );

    // Hot reload of xcache_target: the new generation bumps the global code-load
    // epoch AND swaps the caller's module-table snapshot. The stale generation-1
    // entry must be rejected on either axis -- never served.
    assert_eq!(
        caller.export_call_cache_get(site, 2, 0xB2),
        None,
        "epoch + module-table both changed: stale entry must miss"
    );
    assert_eq!(
        caller.export_call_cache_get(site, 2, 0xA1),
        None,
        "code-load epoch change alone must miss"
    );
    assert_eq!(
        caller.export_call_cache_get(site, 1, 0xB2),
        None,
        "module-table snapshot change alone must miss"
    );

    // Re-resolution installs and serves the new generation's offset.
    caller.export_call_cache_put(site, 2, 0xB2, off2);
    assert_eq!(
        caller.export_call_cache_get(site, 2, 0xB2),
        Some(off2),
        "after reload the callsite serves the new generation's offset"
    );
}
