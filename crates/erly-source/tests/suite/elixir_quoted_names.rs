//! Tests for module name extraction correctness.

use erly_source::elixir_quoted::extract;

// ---------------------------------------------------------------------------
// Single-segment names
// ---------------------------------------------------------------------------

#[test]
fn single_segment_name_produces_one_part() {
    let src = "defmodule Foo do\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].name.parts, ["Foo"]);
}

// ---------------------------------------------------------------------------
// Multi-segment dotted names
// ---------------------------------------------------------------------------

#[test]
fn two_segment_name_splits_correctly() {
    let src = "defmodule Foo.Bar do\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].name.parts, ["Foo", "Bar"]);
}

#[test]
fn three_segment_name_splits_correctly() {
    let src = "defmodule A.B.C do\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].name.parts, ["A", "B", "C"]);
}

#[test]
fn deep_dotted_name_splits_all_segments() {
    let src = "defmodule MyApp.Web.Controllers.Foo do\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].name.parts,
        ["MyApp", "Web", "Controllers", "Foo"]
    );
}

// ---------------------------------------------------------------------------
// Function names
// ---------------------------------------------------------------------------

#[test]
fn function_name_is_captured_correctly() {
    let src = "defmodule M do\n  def my_function(), do: :ok\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].functions[0].name, "my_function");
}

#[test]
fn function_with_bang_suffix_is_captured() {
    let src = "defmodule M do\n  def fetch!(id) do\n    id\n  end\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].functions[0].name, "fetch!");
}

#[test]
fn function_with_question_mark_suffix_is_captured() {
    let src = "defmodule M do\n  def valid?(x), do: x\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].functions[0].name, "valid?");
}

// ---------------------------------------------------------------------------
// use / import / alias / require module name extraction
// ---------------------------------------------------------------------------

#[test]
fn use_dotted_module_name_splits_correctly() {
    let src = "defmodule M do\n  use Ecto.Schema\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].use_calls[0].module.parts,
        ["Ecto", "Schema"]
    );
}

#[test]
fn import_dotted_module_name_splits_correctly() {
    let src = "defmodule M do\n  import Ecto.Query\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].import_calls[0].module.parts,
        ["Ecto", "Query"]
    );
}

#[test]
fn alias_dotted_module_name_splits_correctly() {
    let src = "defmodule M do\n  alias My.Deep.Module\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].alias_calls[0].module.parts,
        ["My", "Deep", "Module"]
    );
}

#[test]
fn require_dotted_module_name_splits_correctly() {
    let src = "defmodule M do\n  require Logger\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].require_calls[0].module.parts, ["Logger"]);
}

// ---------------------------------------------------------------------------
// alias Foo.{Bar, Baz} expanded path names
// ---------------------------------------------------------------------------

#[test]
fn alias_multi_first_entry_path() {
    let src = "defmodule M do\n  alias Foo.{Alpha, Beta}\nend";
    let result = extract(src);
    let paths: Vec<_> = result.modules[0]
        .alias_calls
        .iter()
        .map(|a| a.module.parts.clone())
        .collect();
    assert!(
        paths.contains(&vec!["Foo".to_owned(), "Alpha".to_owned()]),
        "expected Foo.Alpha in {:?}",
        paths
    );
    assert!(
        paths.contains(&vec!["Foo".to_owned(), "Beta".to_owned()]),
        "expected Foo.Beta in {:?}",
        paths
    );
}

#[test]
fn alias_multi_three_entries_all_expanded() {
    let src = "defmodule M do\n  alias MyApp.{One, Two, Three}\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].alias_calls.len(),
        3,
        "expected 3 alias entries"
    );
}

// ---------------------------------------------------------------------------
// Nested module names are NOT qualified
// ---------------------------------------------------------------------------

#[test]
fn nested_module_name_is_local_not_qualified() {
    let src = "defmodule Outer.Module do\n  defmodule Helper do\n  end\nend";
    let result = extract(src);
    let inner = &result.modules[0].nested[0];
    assert_eq!(
        inner.name.parts,
        ["Helper"],
        "nested module name must not be qualified"
    );
}

// ---------------------------------------------------------------------------
// Quoted-atom module names (`:"my-module"`)
// ---------------------------------------------------------------------------

#[test]
fn alias_quoted_atom_module_is_captured() {
    let src = "defmodule M do\n  alias :\"my-module\"\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].alias_calls[0].module.parts,
        ["my-module"],
        "quoted-atom alias should yield the inner atom value"
    );
}

#[test]
fn import_quoted_atom_module_is_captured() {
    let src = "defmodule M do\n  import :\"my-module\"\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].import_calls[0].module.parts,
        ["my-module"]
    );
}

#[test]
fn require_quoted_atom_module_is_captured() {
    let src = "defmodule M do\n  require :\"my-module\"\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].require_calls[0].module.parts,
        ["my-module"]
    );
}

#[test]
fn use_quoted_atom_module_is_captured() {
    let src = "defmodule M do\n  use :\"my-module\"\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].use_calls[0].module.parts, ["my-module"]);
}

// ---------------------------------------------------------------------------
// `as:` rename on atom-style alias/require (elixir_expand:alias allows `as`
// for any Ref, including atoms)
// ---------------------------------------------------------------------------

#[test]
fn alias_atom_module_captures_as_rename() {
    let src = "defmodule M do\n  alias :\"my-module\", as: M\nend";
    let result = extract(src);
    let call = &result.modules[0].alias_calls[0];
    assert_eq!(call.module.parts, ["my-module"]);
    assert_eq!(
        call.as_alias.as_ref().map(|a| a.parts.clone()),
        Some(vec!["M".to_owned()]),
        "atom-style alias must capture the as: rename"
    );
}

#[test]
fn require_atom_module_captures_as_rename() {
    let src = "defmodule M do\n  require :\"my-module\", as: M\nend";
    let result = extract(src);
    let call = &result.modules[0].require_calls[0];
    assert_eq!(call.module.parts, ["my-module"]);
    assert_eq!(
        call.as_alias.as_ref().map(|a| a.parts.clone()),
        Some(vec!["M".to_owned()]),
        "atom-style require must capture the as: rename"
    );
}

// ---------------------------------------------------------------------------
// Non-literal module names are silently skipped
// ---------------------------------------------------------------------------

#[test]
fn non_literal_module_name_skips_defmodule() {
    // identifier, not alias
    let src = "defmodule dynamic_module do\nend";
    let result = extract(src);
    assert!(
        result.modules.is_empty(),
        "non-literal defmodule should be skipped"
    );
}

#[test]
fn non_literal_use_argument_is_skipped() {
    // `use some_var` where some_var is an identifier - silently skip
    let src = "defmodule M do\n  use some_var\nend";
    let result = extract(src);
    assert!(
        result.modules[0].use_calls.is_empty(),
        "non-literal use should be skipped"
    );
}
