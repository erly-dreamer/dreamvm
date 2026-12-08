//! A native function inspects terms with `TermView` and reads and builds maps with an
//! `AtomMapSchema`, called in a running VM through the public `dreamvm` facade.

#![cfg(all(feature = "actors", feature = "beam-core"))]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use dreamvm::bif::{AtomMapSchema, BifEnv, BifErr, BifRet, BifVal, TermView, bif};
use dreamvm::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(10);

static POINT: OnceLock<AtomMapSchema> = OnceLock::new();

fn swapped<'call>(
    env: &mut BifEnv<'_, 'call, '_>,
    point: BifVal<'call>,
) -> Result<BifVal<'call>, BifErr> {
    let schema = match POINT.get() {
        Some(schema) => schema,
        None => {
            let schema = env.pin_atom_map_schema(&[atom("x"), atom("y")])?;
            POINT.get_or_init(|| schema)
        }
    };
    let mut values = [None; 2];
    env.extract_schema_values(point, schema, &mut values)?;
    let [Some(x), Some(y)] = values else {
        return Err(BifErr::BadArg);
    };
    let swapped = env.alloc_map_with_schema_input_order(schema, &[y, x])?;
    // The map is readable in the call that built it.
    let TermView::Map(view) = env.view(swapped) else {
        return Err(BifErr::BadMap);
    };
    assert_eq!(view.get_atom("x"), Some(y));
    assert!(view.values_for_descriptor(schema).is_some());
    Ok(swapped)
}

/// `swap(Point)` for `#{x => X, y => Y}`.
#[bif(module = "term_view_bif", arity = 1)]
fn swap<'ctx, 'call, 'vm>(
    env: &mut BifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match swapped(env, args[0]) {
        Ok(term) => BifRet::ok(term),
        Err(err) => BifRet::err(err),
    }
}

#[test]
fn schema_maps_leave_the_function_as_ordinary_maps() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start VM");
    let node = vm.node();
    let swap = |point: OwnedTerm| -> Result<OwnedTerm, _> {
        node.eval_blocking("term_view_bif", "swap", &[point], TIMEOUT)
    };
    let point = |pairs: &[(&'static str, i64)]| {
        let pairs: BTreeMap<Atom, i64> = pairs.iter().map(|&(k, v)| (atom(k), v)).collect();
        OwnedTerm::encode(&pairs).expect("encode point")
    };
    let mut term = point(&[("x", 1), ("y", 2)]);
    // Each call runs in its own process, so the map crosses heaps between calls.
    for (x, y) in [(2, 1), (1, 2), (2, 1)] {
        term = swap(term).expect("swap");
        assert_eq!(term, point(&[("x", x), ("y", y)]));
    }
    assert!(swap(point(&[("x", 1)])).is_err());
    assert!(swap(point(&[("x", 1), ("y", 2), ("z", 3)])).is_err());
    let _ = vm.stop_blocking();
}
