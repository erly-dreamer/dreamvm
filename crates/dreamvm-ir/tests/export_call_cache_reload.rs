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
//! bumps BOTH keys (a new dispatch-table `Arc` and `bump_code_load_epoch()` in
//! `ModuleRegistry::register`), so the stale entry must miss on either axis and
//! re-resolution must serve the new generation's offset. This drives the public
//! cache API with the real offsets a reload produces, against real fixtures
//! lowered from the mise-pinned OTP.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, Instruction, lower};
use dreamvm_loader::parse_beam;
use dreamvm_term::AtomIndex;
use erly_symbols::Atom;

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("atom table cap exceeded")
    }
}

fn load(table: &AtomTable, name: &str) -> DreamModule {
    let bytes = dreamvm_test_fixtures::fixture_bytes(name);
    let repr = parse_beam(bytes).unwrap_or_else(|e| panic!("parse {name}.beam: {e:?}"));
    lower(&repr, &TableLowerer(table), &BifTable::new())
        .unwrap_or_else(|e| panic!("lower {name}: {e:?}"))
}

/// The instruction offset of `xcache_caller`'s `call_ext` into
/// `xcache_target:val/0` -- the callsite whose cache slot the reload invalidates.
fn call_target_site(caller: &DreamModule, target: &AtomIndex, val: &AtomIndex) -> usize {
    caller
        .instructions
        .iter()
        .position(|i| match i {
            Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => {
                dest.module == *target && dest.function == *val && dest.arity == 0
            }
            _ => false,
        })
        .expect("xcache_caller must call xcache_target:val/0 via call_ext")
}

#[test]
fn export_cache_invalidates_on_target_reload() {
    let table = AtomTable::default();
    let caller = load(&table, "xcache_caller");
    let gen1 = load(&table, "xcache_target_gen1");
    let gen2 = load(&table, "xcache_target_gen2");

    let val = table.intern("val").expect("intern val");
    let target = table.intern("xcache_target").expect("intern xcache_target");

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
