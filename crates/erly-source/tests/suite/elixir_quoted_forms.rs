//! Tests for form recognition -- which constructs are surfaced and which are not.

use erly_source::elixir_quoted::{FunctionKind, Visibility, extract, probe};

// ---------------------------------------------------------------------------
// Empty source
// ---------------------------------------------------------------------------

#[test]
fn empty_source_yields_empty_result() {
    let result = extract("");
    assert!(
        result.modules.is_empty(),
        "expected no modules; got {:?}",
        result.modules
    );
    assert!(
        result.top_level.is_empty(),
        "expected no top_level; got {:?}",
        result.top_level
    );
}

// ---------------------------------------------------------------------------
// Single minimal defmodule
// ---------------------------------------------------------------------------

#[test]
fn single_defmodule_produces_one_module() {
    let src = "defmodule A do\nend";
    let result = extract(src);
    assert_eq!(result.modules.len(), 1, "expected 1 module");
    assert!(result.top_level.is_empty());
    let m = &result.modules[0];
    assert_eq!(m.name.parts, ["A"]);
    assert!(m.functions.is_empty());
    assert!(m.use_calls.is_empty());
    assert!(m.import_calls.is_empty());
    assert!(m.alias_calls.is_empty());
    assert!(m.require_calls.is_empty());
    assert!(m.nested.is_empty());
}

// ---------------------------------------------------------------------------
// Dotted module name
// ---------------------------------------------------------------------------

#[test]
fn dotted_module_name_splits_parts() {
    let src = "defmodule A.B.C do\nend";
    let result = extract(src);
    assert_eq!(result.modules.len(), 1);
    assert_eq!(result.modules[0].name.parts, ["A", "B", "C"]);
}

#[test]
fn two_part_module_name_splits_correctly() {
    let src = "defmodule Foo.Bar do\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].name.parts, ["Foo", "Bar"]);
}

// ---------------------------------------------------------------------------
// Short-form defmodule (`defmodule Foo, do: body`)
// ---------------------------------------------------------------------------

#[test]
fn short_form_defmodule_is_captured() {
    let src = "defmodule Foo.Bar, do: :ok";
    let result = extract(src);
    assert_eq!(
        result.modules.len(),
        1,
        "short-form module must be captured"
    );
    assert_eq!(result.modules[0].name.parts, ["Foo", "Bar"]);
}

#[test]
fn short_form_defmodule_body_span_covers_value() {
    let src = "defmodule Foo, do: :ok";
    let result = extract(src);
    let m = &result.modules[0];
    let body = &src[m.body_span.start as usize..m.body_span.end as usize];
    assert_eq!(body, ":ok", "body_span should cover the do: value");
}

#[test]
fn short_form_defmodule_block_body_surfaces_nested_forms() {
    // Parenthesised block body with multiple forms.
    let src = "defmodule Foo, do: (use X\n  def a(), do: 1\n  alias Y)";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(m.use_calls.len(), 1, "expected use X");
    assert_eq!(m.use_calls[0].module.parts, ["X"]);
    assert_eq!(m.functions.len(), 1, "expected def a");
    assert_eq!(m.functions[0].name, "a");
    assert_eq!(m.alias_calls.len(), 1, "expected alias Y");
    assert_eq!(m.alias_calls[0].module.parts, ["Y"]);
}

#[test]
fn short_form_defmodule_nested_module_surfaces() {
    let src = "defmodule Outer, do: (defmodule Inner, do: :ok)";
    let result = extract(src);
    let outer = &result.modules[0];
    assert_eq!(outer.name.parts, ["Outer"]);
    assert_eq!(outer.nested.len(), 1, "expected nested Inner");
    assert_eq!(outer.nested[0].name.parts, ["Inner"]);
}

#[test]
fn long_form_defmodule_still_captured() {
    // Regression guard: the long-form path must keep working.
    let src = "defmodule Foo do\n  def a(), do: 1\nend";
    let result = extract(src);
    assert_eq!(result.modules.len(), 1);
    assert_eq!(result.modules[0].functions.len(), 1);
}

// ---------------------------------------------------------------------------
// Nested defmodule
// ---------------------------------------------------------------------------

#[test]
fn nested_defmodule_populates_nested_not_flattened() {
    let src = "defmodule Outer do\n  defmodule Inner do\n  end\nend";
    let result = extract(src);
    assert_eq!(result.modules.len(), 1, "expected 1 top-level module");
    let outer = &result.modules[0];
    assert_eq!(outer.name.parts, ["Outer"]);
    assert_eq!(outer.nested.len(), 1, "expected 1 nested module");
    let inner = &outer.nested[0];
    assert_eq!(inner.name.parts, ["Inner"]);
}

#[test]
fn nested_module_name_is_not_qualified() {
    // Inner module name is ["X"], not ["Outer", "X"]
    let src = "defmodule Outer do\n  defmodule X do\n  end\nend";
    let result = extract(src);
    let inner = &result.modules[0].nested[0];
    assert_eq!(inner.name.parts, ["X"]);
}

// ---------------------------------------------------------------------------
// Function kinds: def, defp, defmacro, defmacrop, defguard, defguardp
// ---------------------------------------------------------------------------

#[test]
fn def_produces_public_def_kind() {
    let src = "defmodule M do\n  def foo(), do: :ok\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "foo");
    assert_eq!(f.kind, FunctionKind::Def);
    assert_eq!(f.visibility, Visibility::Public);
}

#[test]
fn defp_produces_private_def_kind() {
    let src = "defmodule M do\n  defp bar(), do: :ok\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "bar");
    assert_eq!(f.kind, FunctionKind::Def);
    assert_eq!(f.visibility, Visibility::Private);
}

#[test]
fn defmacro_produces_public_defmacro_kind() {
    let src = "defmodule M do\n  defmacro my_macro(x), do: x\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "my_macro");
    assert_eq!(f.arity, 1);
    assert_eq!(f.kind, FunctionKind::Defmacro);
    assert_eq!(f.visibility, Visibility::Public);
}

#[test]
fn defmacrop_produces_private_defmacro_kind() {
    let src = "defmodule M do\n  defmacrop private_macro(x), do: x\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "private_macro");
    assert_eq!(f.arity, 1);
    assert_eq!(f.kind, FunctionKind::Defmacro);
    assert_eq!(f.visibility, Visibility::Private);
}

#[test]
fn defguard_produces_public_defguard_kind() {
    let src = "defmodule M do\n  defguard is_pos(x) when x > 0\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "is_pos");
    assert_eq!(f.arity, 1);
    assert_eq!(f.kind, FunctionKind::Defguard);
    assert_eq!(f.visibility, Visibility::Public);
}

#[test]
fn defguardp_produces_private_defguard_kind() {
    let src = "defmodule M do\n  defguardp is_neg(x) when x < 0\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "is_neg");
    assert_eq!(f.arity, 1);
    assert_eq!(f.kind, FunctionKind::Defguard);
    assert_eq!(f.visibility, Visibility::Private);
}

// ---------------------------------------------------------------------------
// do: short-form vs do...end long-form (body_span)
// ---------------------------------------------------------------------------

#[test]
fn short_form_def_has_no_body_span() {
    let src = "defmodule M do\n  def foo(x), do: x + 1\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert!(
        f.body_span.is_none(),
        "short-form def: expected body_span=None; got {:?}",
        f.body_span
    );
}

#[test]
fn long_form_def_has_body_span() {
    let src = "defmodule M do\n  def foo(x) do\n    x + 1\n  end\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert!(
        f.body_span.is_some(),
        "long-form def: expected body_span=Some(...); got None"
    );
}

#[test]
fn defguard_with_when_has_no_body_span() {
    let src = "defmodule M do\n  defguard is_pos(x) when x > 0\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert!(
        f.body_span.is_none(),
        "defguard with when: expected body_span=None; got {:?}",
        f.body_span
    );
}

// ---------------------------------------------------------------------------
// Bare-name arity-0 short-form (`def a, do: 1` / `defp b, do: :ok`)
//
// Tree-sitter parses `def a, do: 1` as:
//   call(identifier="def", arguments(identifier="a", keywords(do: 1)))
// The head is a plain `identifier`, not a `call`, so the function is arity 0.
// ---------------------------------------------------------------------------

#[test]
fn bare_name_def_short_form_is_captured() {
    let src = "defmodule M do\n  def a, do: 1\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].functions.len(),
        1,
        "bare-name def should be captured; got {:?}",
        result.modules[0].functions
    );
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "a");
    assert_eq!(f.arity, 0);
    assert_eq!(f.kind, FunctionKind::Def);
    assert_eq!(f.visibility, Visibility::Public);
    assert!(
        f.body_span.is_none(),
        "short-form: expected body_span=None; got {:?}",
        f.body_span
    );
}

#[test]
fn bare_name_defp_short_form_is_captured() {
    let src = "defmodule M do\n  defp b, do: :ok\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].functions.len(),
        1,
        "bare-name defp should be captured; got {:?}",
        result.modules[0].functions
    );
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "b");
    assert_eq!(f.arity, 0);
    assert_eq!(f.kind, FunctionKind::Def);
    assert_eq!(f.visibility, Visibility::Private);
}

#[test]
fn bare_name_short_form_does_not_affect_parens_forms() {
    // Regression guard: with-parens short-form must keep working alongside
    // the bare-name path.
    let src = "defmodule M do\n  def a, do: 1\n  def c(), do: 2\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].functions.len(),
        2,
        "expected both bare-name and with-parens forms; got {:?}",
        result.modules[0].functions
    );
    let names: Vec<_> = result.modules[0]
        .functions
        .iter()
        .map(|f| &f.name)
        .collect();
    assert!(names.contains(&&"a".to_owned()), "missing bare-name def a");
    assert!(names.contains(&&"c".to_owned()), "missing parens def c");
}

// ---------------------------------------------------------------------------
// Default argument arity (syntactic)
// ---------------------------------------------------------------------------

#[test]
fn default_arg_counts_as_one_parameter() {
    // def f(a, b \\ 0) has arity 2 (syntactic)
    let src = "defmodule M do\n  def f(a, b \\\\ 0), do: a + b\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.arity, 2, "default arg: expected arity=2; got {}", f.arity);
}

#[test]
fn zero_arg_function_has_arity_zero() {
    let src = "defmodule M do\n  def foo(), do: :ok\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.arity, 0);
}

#[test]
fn two_arg_function_has_arity_two() {
    let src = "defmodule M do\n  def add(a, b) do\n    a + b\n  end\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.arity, 2);
}

// ---------------------------------------------------------------------------
// Comments inside a parameter list are not parameters
//
// Comments are named grammar extras; a comment inside the parenthesised
// argument list must not change the reported arity.
// ---------------------------------------------------------------------------

#[test]
fn comment_before_first_parameter_does_not_inflate_arity() {
    let src = "defmodule M do\n  def f(\n    # head comment\n    a, b\n  ), do: :ok\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "f");
    assert_eq!(
        f.arity, 2,
        "a comment in the parameter list is not a parameter"
    );
}

#[test]
fn comment_between_parameters_does_not_inflate_arity() {
    let src = "defmodule M do\n  def f(a, # mid\n  b) do\n    a\n  end\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(
        f.arity, 2,
        "a comment in the parameter list is not a parameter"
    );
}

// ---------------------------------------------------------------------------
// `when` guard recognition
//
// Only `when` wraps a definition head. A bare name may carry a guard
// (`defguard g when guard`) and stays an arity-0 head; any other operator
// before or after a call is not a definition head.
// ---------------------------------------------------------------------------

#[test]
fn bare_name_guard_is_captured_as_zero_arity_head() {
    let src = "defmodule M do\n  defguard g when x > 0\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].functions.len(),
        1,
        "bare guarded defguard must be captured; got {:?}",
        result.modules[0].functions
    );
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "g");
    assert_eq!(f.arity, 0);
    assert_eq!(f.kind, FunctionKind::Defguard);
    assert_eq!(f.visibility, Visibility::Public);
    assert!(f.body_span.is_none());
    // head_span covers the whole `g when x > 0` head expression.
    let head = &src[f.head_span.start as usize..f.head_span.end as usize];
    assert_eq!(head, "g when x > 0");
}

#[test]
fn bare_name_defguardp_long_form_is_captured() {
    let src = "defmodule M do\n  defguardp p when ok?\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    assert_eq!(f.name, "p");
    assert_eq!(f.visibility, Visibility::Private);
}

#[test]
fn non_when_operator_is_not_a_definition_head() {
    // `f(a) ++ x` parses cleanly as binary_operator(call, ++, x); the ++
    // operator does not make a function head.
    let src = "defmodule M do\n  def f(a) ++ x, do: :ok\nend";
    let result = extract(src);
    assert!(
        result.modules[0].functions.is_empty(),
        "a non-when operator must not be projected as a function head; got {:?}",
        result.modules[0].functions
    );
}

// ---------------------------------------------------------------------------
// Module-relationship calls: use, import, alias, require
// ---------------------------------------------------------------------------

#[test]
fn use_call_is_recognised() {
    let src = "defmodule M do\n  use Foo\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(m.use_calls.len(), 1);
    assert_eq!(m.use_calls[0].module.parts, ["Foo"]);
}

#[test]
fn import_call_is_recognised() {
    let src = "defmodule M do\n  import Foo.Bar\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(m.import_calls.len(), 1);
    assert_eq!(m.import_calls[0].module.parts, ["Foo", "Bar"]);
}

#[test]
fn alias_simple_is_recognised() {
    let src = "defmodule M do\n  alias Foo.Bar\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(m.alias_calls.len(), 1);
    assert_eq!(m.alias_calls[0].module.parts, ["Foo", "Bar"]);
    assert!(m.alias_calls[0].as_alias.is_none());
}

#[test]
fn alias_multi_expands_to_multiple_entries() {
    let src = "defmodule M do\n  alias Foo.{Bar, Baz}\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(
        m.alias_calls.len(),
        2,
        "expected 2 alias entries from Foo.{{Bar, Baz}}; got {:?}",
        m.alias_calls
    );
    let paths: Vec<_> = m
        .alias_calls
        .iter()
        .map(|a| a.module.parts.clone())
        .collect();
    assert!(paths.contains(&vec!["Foo".to_owned(), "Bar".to_owned()]));
    assert!(paths.contains(&vec!["Foo".to_owned(), "Baz".to_owned()]));
}

#[test]
fn alias_with_as_has_as_alias() {
    let src = "defmodule M do\n  alias Foo, as: F\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(m.alias_calls.len(), 1);
    assert_eq!(m.alias_calls[0].module.parts, ["Foo"]);
    let as_alias = m.alias_calls[0]
        .as_alias
        .as_ref()
        .expect("expected as_alias");
    assert_eq!(as_alias.parts, ["F"]);
}

#[test]
fn require_call_is_recognised() {
    let src = "defmodule M do\n  require Foo\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(m.require_calls.len(), 1);
    assert_eq!(m.require_calls[0].module.parts, ["Foo"]);
}

// ---------------------------------------------------------------------------
// Atom-style Erlang module names in use/import/alias/require
// ---------------------------------------------------------------------------

#[test]
fn use_erlang_atom_module_is_recognised() {
    let src = "defmodule M do\n  use :gen_server\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(
        m.use_calls.len(),
        1,
        "expected 1 use call; got {:?}",
        m.use_calls
    );
    assert_eq!(
        m.use_calls[0].module.parts,
        ["gen_server"],
        "use :gen_server -> parts=[\"gen_server\"]; got {:?}",
        m.use_calls[0].module.parts
    );
}

#[test]
fn import_erlang_atom_module_is_recognised() {
    let src = "defmodule M do\n  import :lists\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(
        m.import_calls.len(),
        1,
        "expected 1 import call; got {:?}",
        m.import_calls
    );
    assert_eq!(
        m.import_calls[0].module.parts,
        ["lists"],
        "import :lists -> parts=[\"lists\"]; got {:?}",
        m.import_calls[0].module.parts
    );
}

#[test]
fn alias_erlang_atom_module_is_recognised() {
    let src = "defmodule M do\n  alias :math\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(
        m.alias_calls.len(),
        1,
        "expected 1 alias call; got {:?}",
        m.alias_calls
    );
    assert_eq!(
        m.alias_calls[0].module.parts,
        ["math"],
        "alias :math -> parts=[\"math\"]; got {:?}",
        m.alias_calls[0].module.parts
    );
}

#[test]
fn require_erlang_atom_module_is_recognised() {
    let src = "defmodule M do\n  require :calendar\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(
        m.require_calls.len(),
        1,
        "expected 1 require call; got {:?}",
        m.require_calls
    );
    assert_eq!(
        m.require_calls[0].module.parts,
        ["calendar"],
        "require :calendar -> parts=[\"calendar\"]; got {:?}",
        m.require_calls[0].module.parts
    );
}

// ---------------------------------------------------------------------------
// require with as: alias
// ---------------------------------------------------------------------------

#[test]
fn require_with_as_has_as_alias() {
    // `require Foo, as: Bar`: Elixir allows the `as:` option on require,
    // same as alias; the compiler routes require through its alias
    // expansion, which accepts the rename.
    let src = "defmodule M do\n  require Foo, as: Bar\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(
        m.require_calls.len(),
        1,
        "expected 1 require call; got {:?}",
        m.require_calls
    );
    assert_eq!(m.require_calls[0].module.parts, ["Foo"]);
    let as_alias = m.require_calls[0]
        .as_alias
        .as_ref()
        .expect("require Foo, as: Bar should populate as_alias");
    assert_eq!(as_alias.parts, ["Bar"]);
}

// ---------------------------------------------------------------------------
// import / require brace expansion
// ---------------------------------------------------------------------------

#[test]
fn import_brace_expansion_yields_multiple_entries() {
    // `import Foo.{Bar, Baz}` -- elixir_expand.erl:62-69 routes all three of
    // alias/require/import through expand_multi_alias_call for this form.
    let src = "defmodule M do\n  import Foo.{Bar, Baz}\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(
        m.import_calls.len(),
        2,
        "expected 2 import entries from Foo.{{Bar, Baz}}; got {:?}",
        m.import_calls
    );
    let paths: Vec<_> = m
        .import_calls
        .iter()
        .map(|i| i.module.parts.clone())
        .collect();
    assert!(
        paths.contains(&vec!["Foo".to_owned(), "Bar".to_owned()]),
        "missing Foo.Bar; got {:?}",
        paths
    );
    assert!(
        paths.contains(&vec!["Foo".to_owned(), "Baz".to_owned()]),
        "missing Foo.Baz; got {:?}",
        paths
    );
}

#[test]
fn require_brace_expansion_yields_multiple_entries() {
    // `require Foo.{Bar, Baz}` -- same routing as import brace expansion.
    let src = "defmodule M do\n  require Foo.{Bar, Baz}\nend";
    let result = extract(src);
    let m = &result.modules[0];
    assert_eq!(
        m.require_calls.len(),
        2,
        "expected 2 require entries from Foo.{{Bar, Baz}}; got {:?}",
        m.require_calls
    );
    let paths: Vec<_> = m
        .require_calls
        .iter()
        .map(|r| r.module.parts.clone())
        .collect();
    assert!(
        paths.contains(&vec!["Foo".to_owned(), "Bar".to_owned()]),
        "missing Foo.Bar; got {:?}",
        paths
    );
    assert!(
        paths.contains(&vec!["Foo".to_owned(), "Baz".to_owned()]),
        "missing Foo.Baz; got {:?}",
        paths
    );
}

// ---------------------------------------------------------------------------
// Non-literal-dotted-path arguments are silently skipped
// ---------------------------------------------------------------------------

#[test]
fn alias_with_non_literal_argument_is_skipped() {
    // `alias __MODULE__.Sub`: the dot node's prefix is the `__MODULE__`
    // identifier, not an alias token
    let src = "defmodule M do\n  alias __MODULE__.Sub\nend";
    let result = extract(src);
    // __MODULE__ is an identifier, so the dot node's prefix is not an alias node.
    // Should be silently skipped.
    assert!(
        result.modules[0].alias_calls.is_empty(),
        "non-literal alias should be skipped; got {:?}",
        result.modules[0].alias_calls
    );
}

#[test]
fn defmodule_with_non_literal_name_is_skipped() {
    // `defmodule my_var do end` -- name is an identifier, not an alias
    let src = "defmodule my_var do\nend";
    let result = extract(src);
    assert!(
        result.modules.is_empty(),
        "non-literal defmodule should be skipped; got {:?}",
        result.modules
    );
    // It should appear as a top-level expression instead.
    assert_eq!(result.top_level.len(), 1);
}

// ---------------------------------------------------------------------------
// Top-level expression in .exs script
// ---------------------------------------------------------------------------

#[test]
fn top_level_expression_produces_top_level_entry() {
    let src = "1 + 2";
    let result = extract(src);
    assert!(result.modules.is_empty());
    assert_eq!(result.top_level.len(), 1);
    let form = &result.top_level[0];
    use erly_source::elixir_quoted::TopLevelForm;
    let TopLevelForm::Expression {
        kind_string,
        start_line,
        end_line,
        ..
    } = form;
    assert_eq!(*start_line, 1);
    assert_eq!(*end_line, 1);
    // `1 + 2` is a binary_operator in the tree-sitter-elixir grammar.
    assert_eq!(kind_string, "binary_operator");
}

#[test]
fn defmodule_is_not_a_top_level_expression() {
    let src = "defmodule Foo do\nend";
    let result = extract(src);
    assert_eq!(result.modules.len(), 1);
    assert!(result.top_level.is_empty());
}

// ---------------------------------------------------------------------------
// Syntax error resilience
// ---------------------------------------------------------------------------

#[test]
fn broken_top_level_form_does_not_prevent_valid_module_from_being_extracted() {
    // `x = = 1` produces a genuine ERROR node at the top level; tree-sitter
    // keeps the recovery local, leaving defmodule Good as the next top-level
    // sibling. The diagnostic lives on the crate's parse result (extract
    // surfaces structural records only), so the recovery premise is
    // asserted there.
    let src = "x = = 1\ndefmodule Good do\n  def foo(), do: :ok\nend";
    let parsed = erly_source::parse(erly_source::Language::Elixir, src);
    assert!(
        !parsed.errors.is_empty(),
        "fixture must be genuinely broken; got {:?}",
        parsed.errors
    );
    let result = extract(src);
    // The Good module should still be extracted.
    assert!(
        result.modules.iter().any(|m| m.name.parts == ["Good"]),
        "Good module should be extracted despite broken sibling; got {:?}",
        result.modules
    );
}

// ---------------------------------------------------------------------------
// probe()
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_true_for_source_with_defmodule() {
    assert!(probe("defmodule Foo do\nend"));
}

#[test]
fn probe_returns_true_for_nested_defmodule() {
    assert!(probe(
        "defmodule Outer do\n  defmodule Inner do\n  end\nend"
    ));
}

#[test]
fn probe_returns_false_for_empty_source() {
    assert!(!probe(""));
}

#[test]
fn probe_returns_false_for_source_without_defmodule() {
    assert!(!probe("1 + 2\n:ok"));
}

#[test]
fn probe_rejects_defmodule_spelling_in_comments_and_strings() {
    assert!(!probe("# defmodule Commented do\n# end"));
    assert!(!probe(r#""defmodule StringValue do end""#));
}

#[test]
fn probe_returns_false_for_non_literal_defmodule() {
    assert!(!probe("defmodule my_var do\nend"));
}
