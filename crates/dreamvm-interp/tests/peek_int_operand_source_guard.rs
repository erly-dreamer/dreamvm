//! Structural guard for the small-integer operand fast path.

use std::fs;
use std::path::Path;

#[test]
fn integer_peek_is_lexical_and_preserves_the_generic_fallback() {
    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"))
        .expect("interpreter source");
    let helper = source
        .split_once("fn peek_int_operand<P: SchedulingPolicy>(")
        .expect("small-integer operand helper")
        .1
        .split_once("// store_register")
        .expect("small-integer helper remains locally bounded")
        .0;
    let literal_match = helper
        .split_once("return match value.as_ref() {")
        .expect("literal classification remains direct")
        .1
        .split_once("};")
        .expect("literal classification remains locally bounded")
        .0;

    assert!(helper.contains("dreamvm_ir::ModuleValue::Small(value) => Some(*value)"));
    assert!(literal_match.contains("dreamvm_ir::ModuleValue::Atom(_)"));
    assert!(literal_match.contains("dreamvm_ir::ModuleValue::Nil"));
    assert!(literal_match.contains("dreamvm_ir::ModuleValue::Image(_) => None"));
    assert!(
        !literal_match.contains("_ =>"),
        "module literal classification must reject every non-small variant explicitly",
    );
    assert!(helper.contains("process.x_regs.get(*idx as usize)?"));
    assert!(helper.contains("if idx < y_top {"));
    assert!(helper.contains("&process.y_stack[y_top - 1 - idx]"));
    assert!(helper.contains("} else {\n                return None;\n            }"));
    assert!(helper.contains("execution_word_proof()"));
    assert!(helper.contains(".classify(*resident)"));
    assert!(helper.contains("DecodedExecutionWord::Small(value) => Some(value)"));
    assert!(helper.contains("resident.as_int()"));

    for forbidden in [
        ".as_term()",
        ".as_small()",
        "execution_bits",
        "eval_operand",
        "peek_operand",
        "-> Option<Term>",
        "-> Option<ExecutionWord>",
    ] {
        assert!(
            !helper.contains(forbidden),
            "integer peek must not recover generic or raw value authority: {forbidden}",
        );
    }

    let production = source
        .split_once("\n#[cfg(test)]\nmod tests {")
        .expect("interpreter unit-test boundary")
        .0;
    let caller_count = production
        .match_indices("peek_int_operand(")
        .filter(|(offset, _)| {
            !production[..*offset]
                .rsplit_once('\n')
                .map(|(_, line)| line.trim_start().starts_with("fn "))
                .unwrap_or(false)
        })
        .count();
    assert_eq!(
        caller_count, 13,
        "every production fast-path caller must preserve its generic fallback",
    );

    for (name, expected_peek_fallbacks) in [
        ("fn op_is_eq_exact_local(", 2),
        ("fn op_is_ne_exact_local(", 2),
        ("fn op_is_ge_local(", 2),
        ("fn op_is_lt_local(", 2),
        ("fn op_is_integer_local(", 1),
    ] {
        let body = production
            .split_once(name)
            .unwrap_or_else(|| panic!("missing fast-path caller: {name}"))
            .1
            .split_once("\n    #[inline(always)]")
            .unwrap_or_else(|| panic!("fast-path caller remains locally bounded: {name}"))
            .0;
        assert_eq!(
            body.matches("peek_operand(").count(),
            expected_peek_fallbacks,
            "guard fast path must retain every generic operand fallback: {name}",
        );
    }

    for name in ["fn op_gc_bif2(", "fn op_bif2("] {
        let body = production
            .split_once(name)
            .unwrap_or_else(|| panic!("missing fast-path caller: {name}"))
            .1
            .split_once("\n    ///")
            .unwrap_or_else(|| panic!("fast-path caller remains locally bounded: {name}"))
            .0;
        assert_eq!(
            body.matches("eval_operand(").count(),
            2,
            "BIF fast path must retain both generic operand evaluations: {name}",
        );
        assert!(
            body.contains("let dispatch_result = self.dispatch_bif(*bif, &bif_args);"),
            "BIF fast path must retain generic dispatch: {name}",
        );
    }
}
