//! Closed-world pure leaf recognition keeps every width of the descriptors it reads.

#![forbid(unsafe_code)]

use dreamvm_core_code::{FunctionDesc, Op16, TaggedTupleDesc};
use dreamvm_core_heap::{Code, OriginAlloc};

use super::*;

/// `f(X0) -> element(1, X0)`, guarded by one tagged-tuple test of `tuple_arity`.
fn tagged_tuple_projection(tuple_arity: u32) -> CodeModule {
    let atom = dreamvm_core_word::ATOM_OK;
    let insns = [
        // The test fails to the second return.
        Insn::pack_ri32(Opcode::BIsTaggedTuple, 0, Op16::x_reg(0).0, 0),
        Insn::pack_rrr(Opcode::BGetTupleElem, 0, Reg16::x(0).0, Op16::x_reg(0).0, 0),
        Insn::pack_rrr(Opcode::BReturn, 0, 0, 0, 0),
        Insn::pack_rrr(Opcode::BReturn, 0, 0, 0, 0),
    ];
    let mut module = CodeModule::new(atom, &insns, [], &[], 0);
    let mut functions = Vec::with_capacity_in(1, OriginAlloc::<Code>::new());
    functions.push(FunctionDesc {
        fun_atom: atom,
        arity: 1,
        is_exported: true,
        func_info_pc: 0,
        entry_pc: 0,
    });
    module.functions = functions.into_boxed_slice();
    let mut tagged = Vec::with_capacity_in(1, OriginAlloc::<Code>::new());
    tagged.push(TaggedTupleDesc {
        fail_pc: 3,
        arity: tuple_arity,
        tag_atom: atom,
    });
    module.tagged_tuples = tagged.into_boxed_slice();
    module
}

#[test]
fn a_tagged_tuple_leaf_keeps_its_arity_or_is_not_a_leaf() {
    let leaf = detect_closed_pure_leaf(&tagged_tuple_projection(2), 0, None, None);
    assert!(
        matches!(
            leaf,
            Some(ClosedPureLeaf::TupleElem {
                exact_arity: Some(2),
                min_arity: 2,
                ..
            })
        ),
        "{leaf:?}"
    );
    // The leaf records arities in 16 bits; one that wraps to `2` must not match a pair.
    let wrapping = u32::from(u16::MAX) + 3;
    assert!(detect_closed_pure_leaf(&tagged_tuple_projection(wrapping), 0, None, None).is_none());
}
