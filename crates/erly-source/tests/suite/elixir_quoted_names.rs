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
// Whitespace around the separating dots of a dotted name
//
// The grammar builds the whole dotted path as one `alias` token and permits
// whitespace around the dots (`A . B` is the alias `A.B`), mirroring the
// Elixir tokenizer, which skips horizontal trivia after a dot inside an
// alias. Parts must be trimmed.
// ---------------------------------------------------------------------------

#[test]
fn spaced_dotted_name_trims_parts() {
    let src = "defmodule A .B do\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].name.parts,
        ["A", "B"],
        "whitespace around the dot must not leak into path parts"
    );
}

#[test]
fn spaced_alias_call_trims_parts() {
    let src = "defmodule M do\n  alias My .Deep .Module\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].alias_calls[0].module.parts,
        ["My", "Deep", "Module"]
    );
}

#[test]
fn spaced_brace_expansion_trims_parts() {
    let src = "defmodule M do\n  alias Foo . Bar.{Alpha . One, Beta}\nend";
    let result = extract(src);
    let paths: Vec<_> = result.modules[0]
        .alias_calls
        .iter()
        .map(|a| a.module.parts.clone())
        .collect();
    assert!(
        paths.contains(&vec![
            "Foo".to_owned(),
            "Bar".to_owned(),
            "Alpha".to_owned(),
            "One".to_owned(),
        ]),
        "expected Foo.Bar.Alpha.One in {:?}",
        paths
    );
    assert!(
        paths.contains(&vec!["Foo".to_owned(), "Bar".to_owned(), "Beta".to_owned()]),
        "expected Foo.Bar.Beta in {:?}",
        paths
    );
}

// ---------------------------------------------------------------------------
// Comment between a keyword pair's key and value
//
// Comments are named grammar extras; a comment after `as:` or `do:` must
// not displace the pair's value expression.
// ---------------------------------------------------------------------------

#[test]
fn comment_after_as_keyword_still_captures_the_rename() {
    let src = "defmodule M do\n  alias Foo, as: # c\n Bar\nend";
    let result = extract(src);
    let call = &result.modules[0].alias_calls[0];
    assert_eq!(call.module.parts, ["Foo"]);
    assert_eq!(
        call.as_alias.as_ref().map(|a| a.parts.clone()),
        Some(vec!["Bar".to_owned()]),
        "a comment after `as:` must not hide the rename; got {:?}",
        call.as_alias
    );
}

#[test]
fn comment_after_do_keyword_still_extracts_the_module_body() {
    let src = "defmodule Foo, do: # c\n :ok";
    let result = extract(src);
    assert_eq!(result.modules.len(), 1);
    assert_eq!(result.modules[0].name.parts, ["Foo"]);
    let m = &result.modules[0];
    let body = &src[m.body_span.start as usize..m.body_span.end as usize];
    assert_eq!(
        body, ":ok",
        "the do: value must anchor body_span, not the comment"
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
// Quoted-atom inner spelling: escapes, empty atoms, interpolation
//
// The atom's inner value is surfaced as written between the quotes. An
// interpolated quoted atom is a dynamic name, not a literal, and is
// skipped like any other non-literal name.
// ---------------------------------------------------------------------------

#[test]
fn quoted_atom_with_escape_keeps_raw_inner_spelling() {
    let src = "defmodule M do\n  alias :\"a\\\"b\"\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].alias_calls[0].module.parts,
        ["a\\\"b"],
        "escape sequences must survive as written instead of dropping the tail"
    );
}

#[test]
fn empty_quoted_atom_is_captured() {
    let src = "defmodule M do\n  use :\"\"\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].use_calls[0].module.parts,
        [""],
        "an empty quoted atom must not disappear"
    );
}

#[test]
fn interpolated_quoted_atom_is_skipped() {
    let src = "defmodule M do\n  use :\"a#{:b}c\"\nend";
    let result = extract(src);
    assert!(
        result.modules[0].use_calls.is_empty(),
        "an interpolated quoted atom is a dynamic name, not a literal; got {:?}",
        result.modules[0].use_calls
    );
}

// ---------------------------------------------------------------------------
// Comment before the first argument of a relationship call
//
// Comments are named grammar extras, so a comment ahead of the first
// expression occupies that expression's named-child slot. The argument
// after it must still be recognised.
// ---------------------------------------------------------------------------

#[test]
fn comment_before_first_argument_does_not_hide_the_call() {
    let src = "defmodule M do\n  use( # c\n Foo.Bar)\nend";
    let result = extract(src);
    assert_eq!(
        result.modules[0].use_calls.len(),
        1,
        "a leading comment inside the argument list must not hide the call; got {:?}",
        result.modules[0].use_calls
    );
    assert_eq!(result.modules[0].use_calls[0].module.parts, ["Foo", "Bar"]);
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
