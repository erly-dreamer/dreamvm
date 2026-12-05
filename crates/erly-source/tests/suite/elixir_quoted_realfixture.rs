//! Real-fixture tests against committed `.ex` files.
//!
//! Fixtures live under `tests/fixtures/` and are committed to the repo.
//! They are maintained manually (no gen-fixtures xtask at v0.1).
//!
//! Corpus:
//!   - `comprehensive_elixir_quoted.ex`: hand-rolled fixture exercising all six
//!     function kinds, all four module-relationship calls, nested modules, both
//!     body shapes, and default arguments.
//!   - `simple_elixir_quoted.ex`: minimal happy-path fixture.

use erly_source::elixir_quoted::{FunctionKind, Visibility, extract};

fn fixture(name: &str) -> String {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR must be set in test context");
    let path = std::path::Path::new(&manifest_dir)
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading fixture {name}: {e}"))
}

// ---------------------------------------------------------------------------
// comprehensive_elixir_quoted.ex
// ---------------------------------------------------------------------------

#[test]
fn comprehensive_has_one_top_level_module() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    assert_eq!(
        result.modules.len(),
        1,
        "expected 1 top-level module; got {}",
        result.modules.len()
    );
}

#[test]
fn comprehensive_top_level_module_name_is_correct() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    assert_eq!(result.modules[0].name.parts, ["ComprehensiveElixirQuoted"],);
}

#[test]
fn comprehensive_has_expected_function_count() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    // def + defp + defmacro + defmacrop + defguard + defguardp + with_default + add = 8
    assert_eq!(
        result.modules[0].functions.len(),
        8,
        "expected 8 functions in top-level module; got {}",
        result.modules[0].functions.len()
    );
}

#[test]
fn comprehensive_has_all_six_function_kinds() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    let fns = &result.modules[0].functions;
    let has_def_pub = fns
        .iter()
        .any(|f| f.kind == FunctionKind::Def && f.visibility == Visibility::Public);
    let has_def_priv = fns
        .iter()
        .any(|f| f.kind == FunctionKind::Def && f.visibility == Visibility::Private);
    let has_macro_pub = fns
        .iter()
        .any(|f| f.kind == FunctionKind::Defmacro && f.visibility == Visibility::Public);
    let has_macro_priv = fns
        .iter()
        .any(|f| f.kind == FunctionKind::Defmacro && f.visibility == Visibility::Private);
    let has_guard_pub = fns
        .iter()
        .any(|f| f.kind == FunctionKind::Defguard && f.visibility == Visibility::Public);
    let has_guard_priv = fns
        .iter()
        .any(|f| f.kind == FunctionKind::Defguard && f.visibility == Visibility::Private);
    assert!(has_def_pub, "expected public def");
    assert!(has_def_priv, "expected private defp");
    assert!(has_macro_pub, "expected public defmacro");
    assert!(has_macro_priv, "expected private defmacrop");
    assert!(has_guard_pub, "expected public defguard");
    assert!(has_guard_priv, "expected private defguardp");
}

#[test]
fn comprehensive_has_both_body_span_shapes() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    let fns = &result.modules[0].functions;
    let has_none = fns.iter().any(|f| f.body_span.is_none());
    let has_some = fns.iter().any(|f| f.body_span.is_some());
    assert!(
        has_none,
        "expected at least one short-form (body_span=None)"
    );
    assert!(has_some, "expected at least one long-form (body_span=Some)");
}

#[test]
fn comprehensive_default_arg_function_has_arity_two() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    let fns = &result.modules[0].functions;
    let with_default = fns
        .iter()
        .find(|f| f.name == "with_default")
        .expect("expected 'with_default' function");
    assert_eq!(
        with_default.arity, 2,
        "with_default(a, b \\\\ 0) has syntactic arity 2"
    );
}

#[test]
fn comprehensive_has_use_calls() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    assert!(
        !result.modules[0].use_calls.is_empty(),
        "expected at least 1 use call"
    );
}

#[test]
fn comprehensive_has_import_calls() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    assert!(
        !result.modules[0].import_calls.is_empty(),
        "expected at least 1 import call"
    );
}

#[test]
fn comprehensive_alias_multi_expands_correctly() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    // alias MyApp.{Repo, Schema} should produce 2 entries
    let alias_paths: Vec<_> = result.modules[0]
        .alias_calls
        .iter()
        .map(|a| a.module.parts.clone())
        .collect();
    assert!(
        alias_paths.contains(&vec!["MyApp".to_owned(), "Repo".to_owned()]),
        "expected MyApp.Repo in alias_calls; got {:?}",
        alias_paths
    );
    assert!(
        alias_paths.contains(&vec!["MyApp".to_owned(), "Schema".to_owned()]),
        "expected MyApp.Schema in alias_calls; got {:?}",
        alias_paths
    );
}

#[test]
fn comprehensive_alias_with_as_is_present() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    let has_as = result.modules[0]
        .alias_calls
        .iter()
        .any(|a| a.as_alias.is_some());
    assert!(has_as, "expected at least one alias with as: rename");
}

#[test]
fn comprehensive_has_require_calls() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    assert!(
        !result.modules[0].require_calls.is_empty(),
        "expected at least 1 require call"
    );
}

#[test]
fn comprehensive_has_nested_modules() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    assert_eq!(
        result.modules[0].nested.len(),
        2,
        "expected 2 nested modules (Helper, Types); got {}",
        result.modules[0].nested.len()
    );
}

#[test]
fn comprehensive_nested_helper_has_functions() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    let helper = result.modules[0]
        .nested
        .iter()
        .find(|m| m.name.parts == ["Helper"])
        .expect("expected Helper nested module");
    assert!(
        !helper.functions.is_empty(),
        "expected Helper to have functions; got {:?}",
        helper.functions
    );
}

#[test]
fn comprehensive_modules_in_source_order() {
    let src = fixture("comprehensive_elixir_quoted.ex");
    let result = extract(&src);
    let mut prev = 0u32;
    for m in &result.modules {
        assert!(
            m.start_line >= prev,
            "modules out of order: start_line {} after {}",
            m.start_line,
            prev
        );
        prev = m.start_line;
    }
}

// ---------------------------------------------------------------------------
// simple_elixir_quoted.ex
// ---------------------------------------------------------------------------

#[test]
fn simple_has_one_module() {
    let src = fixture("simple_elixir_quoted.ex");
    let result = extract(&src);
    assert_eq!(result.modules.len(), 1, "expected 1 module");
}

#[test]
fn simple_module_name_is_correct() {
    let src = fixture("simple_elixir_quoted.ex");
    let result = extract(&src);
    assert_eq!(result.modules[0].name.parts, ["SimpleElixirQuoted"]);
}

#[test]
fn simple_has_functions() {
    let src = fixture("simple_elixir_quoted.ex");
    let result = extract(&src);
    assert!(
        !result.modules[0].functions.is_empty(),
        "simple fixture must have functions"
    );
}

#[test]
fn simple_has_use_calls() {
    let src = fixture("simple_elixir_quoted.ex");
    let result = extract(&src);
    assert!(
        !result.modules[0].use_calls.is_empty(),
        "simple fixture must have use calls"
    );
}

#[test]
fn simple_has_import_calls() {
    let src = fixture("simple_elixir_quoted.ex");
    let result = extract(&src);
    assert!(
        !result.modules[0].import_calls.is_empty(),
        "simple fixture must have import calls"
    );
}

#[test]
fn simple_has_alias_calls() {
    let src = fixture("simple_elixir_quoted.ex");
    let result = extract(&src);
    assert!(
        !result.modules[0].alias_calls.is_empty(),
        "simple fixture must have alias calls"
    );
}

#[test]
fn simple_has_require_calls() {
    let src = fixture("simple_elixir_quoted.ex");
    let result = extract(&src);
    assert!(
        !result.modules[0].require_calls.is_empty(),
        "simple fixture must have require calls"
    );
}

// ---------------------------------------------------------------------------
// quoted-atom module references (`:"my-module"`)
// ---------------------------------------------------------------------------
// Inline source rather than a committed `tests/fixtures/*.ex`: these forms
// reference non-existent modules (`use`/`import`/`require :"my-X"`), so the
// text is valid Elixir *syntax* but would not compile. Committed fixtures
// stay compilable under the pinned Elixir toolchain; the scanner parses
// source via tree-sitter, so an inline string exercises the `quoted_atom`
// path faithfully.

#[test]
fn quoted_atom_use_import_alias_require_all_captured() {
    let src = r#"defmodule QuotedAtomModules do
  use :"my-use-module"
  import :"my-import-module"
  alias :"my-alias-module"
  require :"my-require-module"
end"#;
    let m = &extract(src).modules[0];
    assert_eq!(m.use_calls[0].module.parts, ["my-use-module"]);
    assert_eq!(m.import_calls[0].module.parts, ["my-import-module"]);
    assert_eq!(m.alias_calls[0].module.parts, ["my-alias-module"]);
    assert_eq!(m.require_calls[0].module.parts, ["my-require-module"]);
}

// ---------------------------------------------------------------------------
// short_form_module.ex -- `defmodule Foo, do: body` one-liner modules
// ---------------------------------------------------------------------------

#[test]
fn short_form_modules_are_captured() {
    let src = fixture("short_form_module.ex");
    let result = extract(&src);
    let names: Vec<_> = result
        .modules
        .iter()
        .map(|m| m.name.parts.clone())
        .collect();
    assert!(
        names.contains(&vec!["ShortForm".to_owned(), "Leaf".to_owned()]),
        "expected ShortForm.Leaf; got {:?}",
        names
    );
    let rich = result
        .modules
        .iter()
        .find(|m| m.name.parts == ["ShortForm", "Rich"])
        .expect("expected ShortForm.Rich");
    assert_eq!(rich.use_calls[0].module.parts, ["GenServer"]);
    assert_eq!(rich.functions[0].name, "init");
    assert_eq!(rich.alias_calls[0].module.parts, ["ShortForm", "Leaf"]);
}
