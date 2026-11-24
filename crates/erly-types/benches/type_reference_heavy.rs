#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use erly_symbols::{Atom, ModuleRef};
use erly_syntax::erl_ast::{Anno, TypeExpr};
use erly_types::TypeCtx;
use erly_types::spec_lower::{TypeParamScope, lower_type_expr_in_module};

fn builtin(name: &'static str) -> TypeExpr {
    TypeExpr::Call {
        module: None,
        name: Atom::known(name),
        args: Vec::new(),
        anno: Anno::default(),
    }
}

fn bench_module_aware_builtin_references(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    let scope = TypeParamScope::new();
    let module = ModuleRef::elixir(&["Deeply", "Nested", "Type", "Reference", "Heavy", "Module"]);
    let names = [
        "any",
        "atom",
        "binary",
        "boolean",
        "integer",
        "list",
        "map",
        "non_neg_integer",
        "pid",
        "reference",
        "tuple",
    ];
    let expressions: Vec<_> = names.into_iter().cycle().take(1_024).map(builtin).collect();

    c.bench_function("module_aware_builtin_references/1024", |b| {
        b.iter(|| {
            for expression in &expressions {
                black_box(lower_type_expr_in_module(&ctx, expression, &scope, &module));
            }
        });
    });
}

criterion_group!(benches, bench_module_aware_builtin_references);
criterion_main!(benches);
