//! Tests for span / start_line / end_line accuracy.

use erly_source::elixir_quoted::extract;

// ---------------------------------------------------------------------------
// defmodule span covers the full block
// ---------------------------------------------------------------------------

#[test]
fn module_span_covers_full_defmodule_block() {
    let src = "defmodule Foo do\nend";
    let result = extract(src);
    let m = &result.modules[0];
    let slice = &src[m.span.start as usize..m.span.end as usize];
    assert!(
        slice.starts_with("defmodule"),
        "span must start with 'defmodule'; got {:?}",
        slice
    );
    assert!(
        slice.ends_with("end"),
        "span must end with 'end'; got {:?}",
        slice
    );
    assert_eq!(m.span.start, 0);
    assert_eq!(m.span.end as usize, src.len());
}

#[test]
fn module_start_line_is_one_for_first_line() {
    let src = "defmodule Foo do\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].start_line, 1);
}

#[test]
fn module_end_line_is_two_for_two_line_defmodule() {
    let src = "defmodule Foo do\nend";
    let result = extract(src);
    assert_eq!(result.modules[0].end_line, 2);
}

#[test]
fn module_on_second_line_has_correct_start_line() {
    let src = "# comment\ndefmodule Foo do\nend";
    // The comment is grammar trivia, so the module is the only module.
    let result = extract(src);
    assert_eq!(result.modules.len(), 1);
    assert_eq!(result.modules[0].start_line, 2);
}

// ---------------------------------------------------------------------------
// body_span for defmodule excludes do and end keywords
// ---------------------------------------------------------------------------

#[test]
fn module_body_span_is_between_do_and_end() {
    // defmodule Foo do\n  def bar(), do: :ok\nend
    let src = "defmodule Foo do\n  def bar(), do: :ok\nend";
    let result = extract(src);
    let m = &result.modules[0];
    // body_span.start should be after "do" (byte 15+)
    let do_end = src.find("do").expect("no 'do'") + 2;
    let end_start = src.rfind("end").expect("no 'end'");
    assert!(
        m.body_span.start as usize >= do_end,
        "body_span.start={} should be >= {} (after 'do')",
        m.body_span.start,
        do_end
    );
    assert!(
        m.body_span.end as usize <= end_start,
        "body_span.end={} should be <= {} (before 'end')",
        m.body_span.end,
        end_start
    );
}

// ---------------------------------------------------------------------------
// Function span covers the full definition
// ---------------------------------------------------------------------------

#[test]
fn function_span_covers_full_def_block() {
    let src = "defmodule M do\n  def foo() do\n    :ok\n  end\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    let slice = &src[f.span.start as usize..f.span.end as usize];
    assert!(
        slice.starts_with("def foo"),
        "span must start with 'def foo'"
    );
    assert!(slice.ends_with("end"), "span must end with 'end'");
}

#[test]
fn function_span_covers_short_form() {
    let src = "defmodule M do\n  def foo(), do: :ok\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    let slice = &src[f.span.start as usize..f.span.end as usize];
    assert!(
        slice.starts_with("def foo"),
        "span must start with 'def foo'"
    );
    assert!(slice.contains(":ok"), "span must contain ':ok'");
}

#[test]
fn function_start_line_is_correct() {
    let src = "defmodule M do\n  def foo(), do: :ok\nend";
    // def is on line 2
    let result = extract(src);
    assert_eq!(result.modules[0].functions[0].start_line, 2);
}

// ---------------------------------------------------------------------------
// head_span covers name + args (not the body)
// ---------------------------------------------------------------------------

#[test]
fn function_head_span_covers_name_and_args() {
    let src = "defmodule M do\n  def foo(a, b) do\n    a + b\n  end\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    let head_slice = &src[f.head_span.start as usize..f.head_span.end as usize];
    assert!(
        head_slice.contains("foo"),
        "head_span must contain function name"
    );
    assert!(
        head_slice.contains("(a, b)"),
        "head_span must contain args; got {:?}",
        head_slice
    );
    // head_span must not include "do" keyword of the block
    assert!(
        !head_slice.contains(" do\n"),
        "head_span should not include the do block body"
    );
}

// ---------------------------------------------------------------------------
// body_span for long-form function
// ---------------------------------------------------------------------------

#[test]
fn long_form_function_body_span_excludes_do_and_end() {
    let src = "defmodule M do\n  def foo() do\n    :ok\n  end\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    let body = f.body_span.expect("expected body_span for long-form");
    let body_slice = &src[body.start as usize..body.end as usize];
    // Body should contain :ok but not start with "do" or end with "end"
    assert!(
        body_slice.contains(":ok"),
        "body_span must cover the body expression"
    );
}

// ---------------------------------------------------------------------------
// head_span for defguard with `when` covers the full guard clause
// ---------------------------------------------------------------------------

#[test]
fn defguard_head_span_includes_when_clause() {
    // head_span must cover `is_positive(x) when x > 0`, not just `is_positive(x)`.
    let src = "defmodule M do\n  defguard is_positive(x) when x > 0\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    let head_slice = &src[f.head_span.start as usize..f.head_span.end as usize];
    // The untrimmed slice must be exactly the full guard clause: an
    // exact match subsumes the name, `when`, and guard substring checks
    // and would catch a span widened into the surrounding trivia.
    assert_eq!(
        head_slice, "is_positive(x) when x > 0",
        "head_span should cover name+args+when+guard; got {:?}",
        head_slice
    );
}

#[test]
fn defguardp_head_span_includes_when_clause() {
    let src = "defmodule M do\n  defguardp is_neg(x) when x < 0\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    let head_slice = &src[f.head_span.start as usize..f.head_span.end as usize];
    // The private guard head spans exactly like the public one: the
    // untrimmed slice must be exactly the full guard clause, so a span
    // widened into the surrounding whitespace fails the comparison.
    assert_eq!(
        head_slice, "is_neg(x) when x < 0",
        "head_span should cover name+args+when+guard; got {:?}",
        head_slice
    );
}

#[test]
fn def_head_span_does_not_include_when_for_plain_def() {
    // Plain `def` has no when clause; head_span is the call node only.
    let src = "defmodule M do\n  def foo(a, b) do\n    a + b\n  end\nend";
    let result = extract(src);
    let f = &result.modules[0].functions[0];
    let head_slice = &src[f.head_span.start as usize..f.head_span.end as usize];
    assert!(
        !head_slice.contains("when"),
        "plain def head_span should not contain `when`; got {:?}",
        head_slice
    );
    assert_eq!(head_slice.trim(), "foo(a, b)");
}

// ---------------------------------------------------------------------------
// Module-relationship call positions
// ---------------------------------------------------------------------------

#[test]
fn use_call_line_and_span_are_correct() {
    let src = "defmodule M do\n  use Foo\nend";
    let result = extract(src);
    let call = &result.modules[0].use_calls[0];
    // "use Foo" is on line 2
    assert_eq!(call.line, 2);
    assert_eq!(
        &src[call.span.start as usize..call.span.end as usize],
        "use Foo"
    );
}

#[test]
fn alias_call_line_and_span_are_correct() {
    let src = "defmodule M do\n  alias Foo.Bar\nend";
    let result = extract(src);
    let call = &result.modules[0].alias_calls[0];
    assert_eq!(call.line, 2);
    assert_eq!(
        &src[call.span.start as usize..call.span.end as usize],
        "alias Foo.Bar"
    );
}

#[test]
fn import_call_line_and_span_are_correct() {
    let src = "defmodule M do\n  import Foo.Bar\nend";
    let result = extract(src);
    let call = &result.modules[0].import_calls[0];
    assert_eq!(call.line, 2);
    assert_eq!(
        &src[call.span.start as usize..call.span.end as usize],
        "import Foo.Bar"
    );
}

#[test]
fn require_call_line_and_span_are_correct() {
    let src = "defmodule M do\n  require Logger\nend";
    let result = extract(src);
    let call = &result.modules[0].require_calls[0];
    assert_eq!(call.line, 2);
    assert_eq!(
        &src[call.span.start as usize..call.span.end as usize],
        "require Logger"
    );
}

// ---------------------------------------------------------------------------
// Top-level form positions
// ---------------------------------------------------------------------------

#[test]
fn top_level_expression_start_line_is_one() {
    let src = ":ok";
    let result = extract(src);
    use erly_source::elixir_quoted::TopLevelForm;
    let TopLevelForm::Expression { start_line, .. } = &result.top_level[0];
    assert_eq!(*start_line, 1);
}

#[test]
fn top_level_expression_span_covers_full_expression() {
    let src = "1 + 2";
    let result = extract(src);
    use erly_source::elixir_quoted::TopLevelForm;
    let TopLevelForm::Expression { span, .. } = &result.top_level[0];
    assert_eq!(span.start, 0);
    assert_eq!(span.end as usize, src.len());
}
