//! Tree-sitter-backed Elixir structural scanner.
//!
//! Walks the tree-sitter parse of an Elixir source file and identifies:
//! - `defmodule` definitions (recursive, preserving nesting)
//! - Function-flavored definitions: `def`, `defp`, `defmacro`, `defmacrop`,
//!   `defguard`, `defguardp`
//! - Module-relationship calls: `use`, `import`, `alias`, `require`
//! - Top-level forms outside any `defmodule`
//!
//! ## AST shapes
//!
//! ### defmodule
//! `defmodule A.B.C do ... end`
//! -> `call(identifier="defmodule", arguments(alias="A.B.C"), do_block(do, ..., end))`
//!
//! The `alias` node text is the full dotted path "A.B.C"; split on '.' to get
//! parts. The grammar builds the whole dotted path as one `alias` token and
//! permits whitespace around the separating dots (`A . B` is the alias
//! `A.B`), so parts are trimmed after the split.
//! Non-literal names (identifier, not alias) are silently skipped.
//!
//! ### Function definitions (def, defp, defmacro, defmacrop)
//! Long-form: `def foo(a, b) do ... end`
//! -> `call(identifier="def", arguments(call(identifier="foo", arguments(...))), do_block)`
//!
//! Short-form: `def foo(a, b), do: body`
//! -> `call(identifier="def", arguments(call(identifier="foo", arguments(...)), keywords(do:...)))`
//! No `do_block`; `body_span` is `None`.
//!
//! Bare-name arity-0 short-form: `def a, do: body`
//! -> `call(identifier="def", arguments(identifier="a", keywords(do:...)))`
//! The head is a plain `identifier` (no wrapping `call`); arity is 0.
//!
//! Bare-name arity-0 long-form: `def a do ... end`
//! -> `call(identifier="def", arguments(identifier="a"), do_block(...))`
//! Same `identifier` head shape; body comes from the `do_block`.
//!
//! ### defguard / defguardp
//! With `when` guard (no do block): `defguard is_pos(x) when x > 0`
//! -> `call(identifier="defguard", arguments(binary_operator(call(identifier="is_pos", ...), when, ...)))`
//! `body_span` is `None` (the guard expression is the body, within `span`).
//! This is the only form Elixir's `Kernel.defguard/1` macro supports.
//!
//! With do block: `defguard is_pos(x) do ... end`
//! -> `call(identifier="defguard", arguments(call(identifier="is_pos", ...)), do_block)`
//! The grammar parses this generic call shape and the scanner surfaces it,
//! but the compiler rejects it: `Kernel.defguard/1` accepts only the
//! guarded-head form (the do block parses as an undefined `defguard/2`
//! call).
//!
//! ### alias Foo.{Bar, Baz}
//! -> `call(identifier="alias", arguments(dot(alias="Foo", ".", tuple(alias="Bar", alias="Baz"))))`
//! One `AliasCall` per expanded path (Foo.Bar, Foo.Baz).
//!
//! ### alias Foo, as: F
//! -> `call(identifier="alias", arguments(alias="Foo", keywords(pair(keyword="as:", alias="F"))))`
//!
//! ### Default arguments (arity counting)
//! `def f(a, b \\ 0)` -> each `binary_operator` with `\\` in the args list counts as one
//! named child (arity 2, syntactic).

use crate::{ByteRange, Language, parse, span::check_source_len};

use crate::elixir_quoted::types::{
    AliasCall, ElixirSource, FunctionDef, FunctionKind, ImportCall, ModuleDef, ModuleName,
    RequireCall, TopLevelForm, UseCall, Visibility,
};

/// Extract structural elements from Elixir `source` text.
///
/// Parses `source` via `crate::parse(Language::Elixir, source)`, walks
/// the resulting tree, and returns an [`ElixirSource`] containing all
/// recognisable module definitions and top-level forms in source order.
///
/// The function is total: parse errors cause tree-sitter to insert `ERROR` /
/// `MISSING` nodes but the walk still surfaces any complete structural elements
/// that were recovered. Empty source returns an empty [`ElixirSource`].
pub fn extract(source: &str) -> ElixirSource {
    let parsed = parse(Language::Elixir, source);
    let root = parsed.tree.root_node();
    let mut modules = Vec::new();
    let mut top_level = Vec::new();
    walk_top_level(root, source, &mut modules, &mut top_level);
    ElixirSource { modules, top_level }
}

/// Returns `true` if `source` contains a candidate `defmodule` call whose
/// first argument is a literal dotted-path (`alias`) name.
///
/// A byte prefilter rejects files without the `defmodule` spelling.
/// Candidate files use a bare tree-sitter parse and early-return walk,
/// avoiding the green tree, parse diagnostics, and kind strings built by
/// [`extract`].
///
/// A positive probe is a cheap prefilter, not a guarantee: [`extract`]
/// additionally requires a recognisable body (`do` block or `do:` value)
/// before it surfaces a [`ModuleDef`].
pub fn probe(source: &str) -> bool {
    check_source_len(source.len());
    if !source.contains("defmodule") {
        return false;
    }

    let mut parser = tree_sitter::Parser::new();
    let language = tree_sitter_elixir::LANGUAGE.into();
    parser
        .set_language(&language)
        .expect("tree-sitter-elixir language must load");
    let Some(tree) = parser.parse(source, None) else {
        return false;
    };
    probe_node(tree.root_node(), source)
}

// ---------------------------------------------------------------------------
// Top-level walk
// ---------------------------------------------------------------------------

/// Walk the root `source` node, dispatching top-level children.
fn walk_top_level(
    node: tree_sitter::Node<'_>,
    source: &str,
    modules: &mut Vec<ModuleDef>,
    top_level: &mut Vec<TopLevelForm>,
) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "call"
            && is_defmodule_call(child, source)
            && let Some(module) = try_extract_module(child, source)
        {
            modules.push(module);
            continue;
        }
        // All non-module named root children (including non-literal
        // defmodule calls, comments, and named recovery nodes) are
        // surfaced as TopLevelForm::Expression; kind_string carries the
        // tree-sitter node kind.
        top_level.push(TopLevelForm::Expression {
            span: byte_range(child),
            start_line: child.start_position().row as u32 + 1,
            end_line: child.end_position().row as u32 + 1,
            kind_string: child.kind().to_owned(),
        });
    }
}

// ---------------------------------------------------------------------------
// Module extraction
// ---------------------------------------------------------------------------

/// Is this `call` node a `defmodule` call?
fn is_defmodule_call(call: tree_sitter::Node<'_>, source: &str) -> bool {
    call_identifier(call, source) == Some("defmodule")
}

/// Try to extract a [`ModuleDef`] from a `defmodule` `call` node.
///
/// Handles both `Kernel.defmodule/2` body shapes:
///
/// - Long-form `defmodule Foo do ... end` -> a `do_block` named child.
/// - Short-form `defmodule Foo, do: body` -> no `do_block`; the body is the
///   value of the `do:` pair inside the `keywords` of `arguments`.
///
/// Returns `None` if the module name argument is not a literal dotted-path
/// (`alias` node) or if there is no recognisable body; non-literal names are
/// silently skipped.
fn try_extract_module(call: tree_sitter::Node<'_>, source: &str) -> Option<ModuleDef> {
    // Named children of the call: identifier, arguments, [do_block]
    let arguments = call_arguments(call)?;
    let name_node = first_argument(arguments)?;
    // Only literal dotted-path names (alias node) are recognised.
    if name_node.kind() != "alias" {
        return None;
    }
    let name_text = &source[name_node.start_byte()..name_node.end_byte()];
    let name = ModuleName {
        parts: alias_parts(name_text),
    };

    let mut functions = Vec::new();
    let mut use_calls = Vec::new();
    let mut import_calls = Vec::new();
    let mut alias_calls = Vec::new();
    let mut require_calls = Vec::new();
    let mut nested = Vec::new();

    // Long-form (`do ... end`) carries a `do_block`; short-form (`do: body`)
    // carries the body as the value of the `do:` keyword pair instead.
    let body_span = if let Some(do_block) = call_do_block(call) {
        walk_module_body(
            do_block,
            source,
            &mut functions,
            &mut use_calls,
            &mut import_calls,
            &mut alias_calls,
            &mut require_calls,
            &mut nested,
        );
        do_block_body_span(do_block)
    } else {
        let body = keyword_value(arguments, source, "do")?;
        walk_short_form_body(
            body,
            source,
            &mut functions,
            &mut use_calls,
            &mut import_calls,
            &mut alias_calls,
            &mut require_calls,
            &mut nested,
        );
        byte_range(body)
    };

    Some(ModuleDef {
        name,
        span: byte_range(call),
        body_span,
        start_line: call.start_position().row as u32 + 1,
        end_line: call.end_position().row as u32 + 1,
        functions,
        use_calls,
        import_calls,
        alias_calls,
        require_calls,
        nested,
    })
}

/// Walk the children of a `do_block` node to extract module body elements.
#[allow(clippy::too_many_arguments)]
fn walk_module_body(
    do_block: tree_sitter::Node<'_>,
    source: &str,
    functions: &mut Vec<FunctionDef>,
    use_calls: &mut Vec<UseCall>,
    import_calls: &mut Vec<ImportCall>,
    alias_calls: &mut Vec<AliasCall>,
    require_calls: &mut Vec<RequireCall>,
    nested: &mut Vec<ModuleDef>,
) {
    let mut cursor = do_block.walk();
    for child in do_block.named_children(&mut cursor) {
        dispatch_form(
            child,
            source,
            functions,
            use_calls,
            import_calls,
            alias_calls,
            require_calls,
            nested,
        );
    }
}

/// Walk the body of a short-form `defmodule Foo, do: body`.
///
/// The body is the value node of the `do:` keyword pair. It is either a
/// single form (e.g. `defmodule Foo, do: :ok` -> an `atom`), or a `block`
/// node when the body is parenthesised with multiple forms
/// (`defmodule Foo, do: (use X; def y, do: 1)`). A `block`'s named children
/// are the body forms; any other node is treated as a single form.
#[allow(clippy::too_many_arguments)]
fn walk_short_form_body(
    body: tree_sitter::Node<'_>,
    source: &str,
    functions: &mut Vec<FunctionDef>,
    use_calls: &mut Vec<UseCall>,
    import_calls: &mut Vec<ImportCall>,
    alias_calls: &mut Vec<AliasCall>,
    require_calls: &mut Vec<RequireCall>,
    nested: &mut Vec<ModuleDef>,
) {
    if body.kind() == "block" {
        let mut cursor = body.walk();
        for child in body.named_children(&mut cursor) {
            dispatch_form(
                child,
                source,
                functions,
                use_calls,
                import_calls,
                alias_calls,
                require_calls,
                nested,
            );
        }
    } else {
        dispatch_form(
            body,
            source,
            functions,
            use_calls,
            import_calls,
            alias_calls,
            require_calls,
            nested,
        );
    }
}

/// Dispatch a single module-body form node, appending to the relevant
/// collector. Non-`call` nodes and unrecognised call identifiers are ignored.
#[allow(clippy::too_many_arguments)]
fn dispatch_form(
    form: tree_sitter::Node<'_>,
    source: &str,
    functions: &mut Vec<FunctionDef>,
    use_calls: &mut Vec<UseCall>,
    import_calls: &mut Vec<ImportCall>,
    alias_calls: &mut Vec<AliasCall>,
    require_calls: &mut Vec<RequireCall>,
    nested: &mut Vec<ModuleDef>,
) {
    if form.kind() != "call" {
        return;
    }
    let Some(ident) = call_identifier(form, source) else {
        return;
    };
    match ident {
        "defmodule" => {
            if let Some(m) = try_extract_module(form, source) {
                nested.push(m);
            }
        }
        "def" | "defp" | "defmacro" | "defmacrop" | "defguard" | "defguardp" => {
            if let Some(f) = try_extract_function(form, source) {
                functions.push(f);
            }
        }
        "use" => {
            if let Some(u) = try_extract_use(form, source) {
                use_calls.push(u);
            }
        }
        "import" => {
            extract_import(form, source, import_calls);
        }
        "alias" => {
            extract_alias(form, source, alias_calls);
        }
        "require" => {
            extract_require(form, source, require_calls);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Function extraction
// ---------------------------------------------------------------------------

/// Try to extract a [`FunctionDef`] from a `def`/`defp`/`defmacro`/`defmacrop`/
/// `defguard`/`defguardp` call node.
fn try_extract_function(call: tree_sitter::Node<'_>, source: &str) -> Option<FunctionDef> {
    let ident_text = call_identifier(call, source)?;
    let (kind, visibility) = match ident_text {
        "def" => (FunctionKind::Def, Visibility::Public),
        "defp" => (FunctionKind::Def, Visibility::Private),
        "defmacro" => (FunctionKind::Defmacro, Visibility::Public),
        "defmacrop" => (FunctionKind::Defmacro, Visibility::Private),
        "defguard" => (FunctionKind::Defguard, Visibility::Public),
        "defguardp" => (FunctionKind::Defguard, Visibility::Private),
        _ => return None,
    };

    let arguments = call_arguments(call)?;
    // The first semantic argument of arguments is either:
    // - `call(identifier=name, arguments(...))` for def/defp/defmacro/defmacrop
    // - `binary_operator(head, when, guard_expr)` for guarded heads
    //   (`def f(a) when g`, `defguard f(a) when g`, bare `defguard g when g`)
    // - `identifier` for bare-name arity-0 heads (`def a, do: 1`,
    //   `def a do...end`)
    let first_arg = first_argument(arguments)?;

    // Bare-name arity-0 short-form: `def a, do: 1` / `def a do...end`
    //
    // Tree-sitter parses `def a, do: 1` as:
    //   call(identifier="def", arguments(identifier="a", keywords(do: 1)))
    // and `def a do...end` as:
    //   call(identifier="def", arguments(identifier="a"), do_block(...))
    //
    // In both cases the first semantic argument of `arguments` is a plain
    // `identifier` (no wrapping `call` node), giving arity 0.
    let head_call = match first_arg.kind() {
        "call" => first_arg,
        "identifier" => {
            return Some(bare_function(
                first_arg,
                source,
                kind,
                visibility,
                call,
                byte_range(first_arg),
            ));
        }
        "binary_operator" => {
            // A definition head may be wrapped in exactly one `when` guard
            // (`f(x) when g`, bare `f when g`); any other operator is not a
            // definition head, even when tree-sitter recovers it cleanly.
            let operator = first_arg.child_by_field_name("operator")?;
            if operator.kind() != "when" {
                return None;
            }
            let left = first_arg.child_by_field_name("left")?;
            match left.kind() {
                "call" => left,
                "identifier" => {
                    return Some(bare_function(
                        left,
                        source,
                        kind,
                        visibility,
                        call,
                        byte_range(first_arg),
                    ));
                }
                _ => return None,
            }
        }
        _ => return None,
    };

    let name = call_identifier(head_call, source)?.to_owned();

    // Arity: count the semantic parameters in the inner arguments node.
    let arity = call_arguments(head_call).map(count_arity).unwrap_or(0);

    // head_span: the full function head span.
    //
    // For plain def/defp/defmacro/defmacrop (and defguard with a do block),
    // first_arg IS the call node, so head_span == the call node span.
    //
    // For a `when` guard, first_arg is the binary_operator wrapper
    // (head `when` guard_expr). head_span covers the full
    // `name(args) when guard_expr`, i.e. the outer binary_operator span.
    // head_call is still the inner call node and is used only for
    // name/arity extraction above.
    let head_span = byte_range(first_arg);

    // body_span and body_range: present only for do_block forms.
    let do_block_opt = call_do_block(call);
    let body_span = do_block_opt.map(do_block_body_span);

    Some(FunctionDef {
        name,
        arity,
        kind,
        visibility,
        span: byte_range(call),
        head_span,
        body_span,
        start_line: call.start_position().row as u32 + 1,
        end_line: call.end_position().row as u32 + 1,
    })
}

/// Build the zero-arity [`FunctionDef`] for a bare-name head (`def a,
/// do: 1`, `def a do...end`, `defguard g when guard`). `head_span` covers
/// the whole head expression, including any `when` guard.
fn bare_function(
    name_node: tree_sitter::Node<'_>,
    source: &str,
    kind: FunctionKind,
    visibility: Visibility,
    call: tree_sitter::Node<'_>,
    head_span: ByteRange,
) -> FunctionDef {
    FunctionDef {
        name: source[name_node.start_byte()..name_node.end_byte()].to_owned(),
        arity: 0,
        kind,
        visibility,
        span: byte_range(call),
        head_span,
        body_span: call_do_block(call).map(do_block_body_span),
        start_line: call.start_position().row as u32 + 1,
        end_line: call.end_position().row as u32 + 1,
    }
}

/// Count the number of syntactic parameters in an `arguments` node.
///
/// Each semantic named child counts as one parameter, regardless of whether
/// it is a plain identifier or a `binary_operator` (default-argument form
/// `x \\ v`). Grammar extras such as comments are not parameters and are
/// skipped.
fn count_arity(arguments: tree_sitter::Node<'_>) -> u32 {
    let mut cursor = arguments.walk();
    arguments
        .named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .count() as u32
}

// ---------------------------------------------------------------------------
// Module-relationship call extraction
// ---------------------------------------------------------------------------

fn try_extract_use(call: tree_sitter::Node<'_>, source: &str) -> Option<UseCall> {
    let arguments = call_arguments(call)?;
    let module_node = first_argument(arguments)?;
    let module = extract_module_name(module_node, source)?;
    Some(UseCall {
        module,
        span: byte_range(call),
        line: call.start_position().row as u32 + 1,
    })
}

/// Extract import calls from an `import` call node.
///
/// Handles three forms:
/// 1. `import Foo.Bar`: single entry
/// 2. `import Foo.{Bar, Baz}`: multi-entry, one ImportCall per expanded path
/// 3. `import :lists`: Erlang atom module, single entry
fn extract_import(call: tree_sitter::Node<'_>, source: &str, import_calls: &mut Vec<ImportCall>) {
    let Some(arguments) = call_arguments(call) else {
        return;
    };
    let Some(first_arg) = first_argument(arguments) else {
        return;
    };

    let call_span = byte_range(call);
    let call_line = call.start_position().row as u32 + 1;

    match first_arg.kind() {
        "dot" => {
            // `import Foo.{Bar, Baz}` -- elixir_expand.erl:62-69 routes
            // alias/require/import all through expand_multi_alias_call for
            // this form; mirror the alias brace-expansion handling.
            expand_multi_import(first_arg, source, import_calls);
        }
        _ => {
            // Simple or atom form: `import Foo.Bar` / `import :lists`.
            let Some(module) = extract_module_name(first_arg, source) else {
                return;
            };
            import_calls.push(ImportCall {
                module,
                span: call_span,
                line: call_line,
            });
        }
    }
}

/// Extract alias calls from an `alias` call node.
///
/// Handles four forms:
/// 1. `alias Foo.Bar`: single entry, no expansion
/// 2. `alias Foo.{Bar, Baz}`: multi-entry, one AliasCall per path
/// 3. `alias Foo, as: F`: single entry with `as_alias`
/// 4. `alias :math` / `alias :"my-module"`: Erlang-style single-segment
///    atom name (unquoted `atom` or quoted `quoted_atom` node)
fn extract_alias(call: tree_sitter::Node<'_>, source: &str, alias_calls: &mut Vec<AliasCall>) {
    let Some(arguments) = call_arguments(call) else {
        return;
    };
    let Some(first_arg) = first_argument(arguments) else {
        return;
    };

    let call_span = byte_range(call);
    let call_line = call.start_position().row as u32 + 1;

    match first_arg.kind() {
        "alias" => {
            // Simple: `alias Foo.Bar` or `alias Foo, as: F`
            let module_text = &source[first_arg.start_byte()..first_arg.end_byte()];
            let module = ModuleName {
                parts: alias_parts(module_text),
            };

            // Check for `as:` keyword in the remaining arguments.
            let as_alias = extract_as_alias(arguments, source);

            alias_calls.push(AliasCall {
                module,
                as_alias,
                span: call_span,
                line: call_line,
            });
        }
        "dot" => {
            // `alias Foo.{Bar, Baz}` -> dot(alias="Foo", ".", tuple(alias="Bar", alias="Baz"))
            expand_multi_alias(first_arg, source, alias_calls);
        }
        "atom" | "quoted_atom" => {
            // `alias :math` / `alias :"my-module"` -- Erlang module referenced
            // by atom; delegate to the shared extract_module_name helper for
            // consistent (quoted and unquoted) atom parsing. `as:` is valid
            // for any Ref including atoms (elixir_expand:alias), so capture it.
            let Some(module) = extract_module_name(first_arg, source) else {
                return;
            };
            let as_alias = extract_as_alias(arguments, source);
            alias_calls.push(AliasCall {
                module,
                as_alias,
                span: call_span,
                line: call_line,
            });
        }
        _ => {
            // Non-literal argument (e.g. `alias var.Mod`); silently skip.
        }
    }
}

/// Extract the `as:` rename from the keywords in an alias arguments node.
///
/// Returns `Some(ModuleName)` if there is a `keywords > pair(keyword="as:", alias=...)`.
fn extract_as_alias(arguments: tree_sitter::Node<'_>, source: &str) -> Option<ModuleName> {
    let mut cursor = arguments.walk();
    for child in arguments.named_children(&mut cursor) {
        if child.kind() == "keywords" {
            let mut kw_cursor = child.walk();
            for pair in child.named_children(&mut kw_cursor) {
                if pair.kind() == "pair" {
                    // Skip structurally incomplete pairs (tree-sitter error
                    // recovery can produce them) rather than aborting the scan
                    // -- a valid `as:` may come after a broken earlier pair.
                    let Some(keyword_node) = pair.child_by_field_name("key") else {
                        continue;
                    };
                    let Some(value_node) = pair.child_by_field_name("value") else {
                        continue;
                    };
                    let kw_text = &source[keyword_node.start_byte()..keyword_node.end_byte()];
                    // keyword node text includes the trailing ": " -- trim it.
                    if kw_text.trim_end() == "as:" && value_node.kind() == "alias" {
                        let alias_text = &source[value_node.start_byte()..value_node.end_byte()];
                        return Some(ModuleName {
                            parts: alias_parts(alias_text),
                        });
                    }
                }
            }
        }
    }
    None
}

/// Expand `alias Foo.{Bar, Baz}` into multiple `AliasCall` entries.
///
/// The `dot` node has: `alias="Foo"`, `.`, `tuple(alias="Bar", alias="Baz")`.
/// Each `alias` child of the tuple produces one entry with path `Foo.X`.
fn expand_multi_alias(dot: tree_sitter::Node<'_>, source: &str, alias_calls: &mut Vec<AliasCall>) {
    // First named child of dot is the prefix alias node.
    let prefix_node = dot.child_by_field_name("left");
    let prefix_text = match prefix_node {
        Some(n) if n.kind() == "alias" => &source[n.start_byte()..n.end_byte()],
        _ => return,
    };
    let prefix_parts = alias_parts(prefix_text);

    // Find the tuple child.
    let mut cursor = dot.walk();
    let tuple = dot
        .named_children(&mut cursor)
        .find(|n| n.kind() == "tuple");
    let Some(tuple) = tuple else {
        return;
    };

    alias_calls.reserve(tuple.named_child_count());
    let mut tuple_cursor = tuple.walk();
    for alias_node in tuple.named_children(&mut tuple_cursor) {
        if alias_node.kind() != "alias" {
            continue;
        }
        let suffix_text = &source[alias_node.start_byte()..alias_node.end_byte()];
        let parts = expanded_module_parts(&prefix_parts, suffix_text);
        // Span for each entry: the identifier within the tuple.
        let entry_span = byte_range(alias_node);
        alias_calls.push(AliasCall {
            module: ModuleName { parts },
            as_alias: None,
            span: entry_span,
            line: alias_node.start_position().row as u32 + 1,
        });
    }

    // Empty or non-literal brace groups append no fabricated call records.
}

/// Expand `import Foo.{Bar, Baz}` into multiple `ImportCall` entries.
///
/// Mirror of `expand_multi_alias` for the import form. The dot shape is
/// identical: `dot(alias="Foo", ".", tuple(alias="Bar", alias="Baz"))`.
fn expand_multi_import(
    dot: tree_sitter::Node<'_>,
    source: &str,
    import_calls: &mut Vec<ImportCall>,
) {
    let prefix_node = dot.child_by_field_name("left");
    let prefix_text = match prefix_node {
        Some(n) if n.kind() == "alias" => &source[n.start_byte()..n.end_byte()],
        _ => return,
    };
    let prefix_parts = alias_parts(prefix_text);

    let mut cursor = dot.walk();
    let tuple = dot
        .named_children(&mut cursor)
        .find(|n| n.kind() == "tuple");
    let Some(tuple) = tuple else {
        return;
    };

    import_calls.reserve(tuple.named_child_count());
    let mut tuple_cursor = tuple.walk();
    for alias_node in tuple.named_children(&mut tuple_cursor) {
        if alias_node.kind() != "alias" {
            continue;
        }
        let suffix_text = &source[alias_node.start_byte()..alias_node.end_byte()];
        let parts = expanded_module_parts(&prefix_parts, suffix_text);
        import_calls.push(ImportCall {
            module: ModuleName { parts },
            span: byte_range(alias_node),
            line: alias_node.start_position().row as u32 + 1,
        });
    }
}

/// Expand `require Foo.{Bar, Baz}` into multiple `RequireCall` entries.
///
/// Mirror of `expand_multi_alias` for the require form.
fn expand_multi_require(
    dot: tree_sitter::Node<'_>,
    source: &str,
    require_calls: &mut Vec<RequireCall>,
) {
    let prefix_node = dot.child_by_field_name("left");
    let prefix_text = match prefix_node {
        Some(n) if n.kind() == "alias" => &source[n.start_byte()..n.end_byte()],
        _ => return,
    };
    let prefix_parts = alias_parts(prefix_text);

    let mut cursor = dot.walk();
    let tuple = dot
        .named_children(&mut cursor)
        .find(|n| n.kind() == "tuple");
    let Some(tuple) = tuple else {
        return;
    };

    require_calls.reserve(tuple.named_child_count());
    let mut tuple_cursor = tuple.walk();
    for alias_node in tuple.named_children(&mut tuple_cursor) {
        if alias_node.kind() != "alias" {
            continue;
        }
        let suffix_text = &source[alias_node.start_byte()..alias_node.end_byte()];
        let parts = expanded_module_parts(&prefix_parts, suffix_text);
        require_calls.push(RequireCall {
            module: ModuleName { parts },
            as_alias: None,
            span: byte_range(alias_node),
            line: alias_node.start_position().row as u32 + 1,
        });
    }
}

fn expanded_module_parts(prefix_parts: &[String], suffix_text: &str) -> Vec<String> {
    let suffix_parts = suffix_text.split('.').map(str::trim);
    let mut parts = Vec::with_capacity(prefix_parts.len() + suffix_parts.clone().count());
    parts.extend(prefix_parts.iter().cloned());
    parts.extend(suffix_parts.map(str::to_owned));
    parts
}

/// Extract require calls from a `require` call node.
///
/// Handles four forms:
/// 1. `require Foo`: single entry, no alias
/// 2. `require Foo, as: Bar`: single entry with `as_alias`
/// 3. `require Foo.{Bar, Baz}`: multi-entry, one RequireCall per expanded path
/// 4. `require :calendar`: Erlang atom module, single entry
///
/// `require` accepts the same `as:` option as `alias`.
fn extract_require(
    call: tree_sitter::Node<'_>,
    source: &str,
    require_calls: &mut Vec<RequireCall>,
) {
    let Some(arguments) = call_arguments(call) else {
        return;
    };
    let Some(first_arg) = first_argument(arguments) else {
        return;
    };

    let call_span = byte_range(call);
    let call_line = call.start_position().row as u32 + 1;

    match first_arg.kind() {
        "alias" => {
            // Simple: `require Foo` or `require Foo, as: Bar`
            let module_text = &source[first_arg.start_byte()..first_arg.end_byte()];
            let module = ModuleName {
                parts: alias_parts(module_text),
            };
            let as_alias = extract_as_alias(arguments, source);
            require_calls.push(RequireCall {
                module,
                as_alias,
                span: call_span,
                line: call_line,
            });
        }
        "dot" => {
            // `require Foo.{Bar, Baz}` -- elixir_expand.erl:62-69 routes
            // alias/require/import all through expand_multi_alias_call for
            // this form; mirror the alias brace-expansion handling.
            expand_multi_require(first_arg, source, require_calls);
        }
        "atom" | "quoted_atom" => {
            // `require :calendar` / `require :"my-module"` -- Erlang atom module.
            // `require` accepts the same `as:` option as `alias` (it routes
            // through `alias()` in elixir_expand), so capture the rename.
            let Some(module) = extract_module_name(first_arg, source) else {
                return;
            };
            let as_alias = extract_as_alias(arguments, source);
            require_calls.push(RequireCall {
                module,
                as_alias,
                span: call_span,
                line: call_line,
            });
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Split a dotted `alias` token into its path segments.
///
/// The grammar builds the whole dotted path as one `alias` token and
/// permits whitespace around the separating dots (`A . B` is the alias
/// `A.B`), mirroring Elixir's tokenizer, which skips horizontal trivia
/// after a dot inside an alias. Trim each segment so callers see the
/// whitespace-free path parts.
fn alias_parts(text: &str) -> Vec<String> {
    text.split('.').map(|part| part.trim().to_owned()).collect()
}

/// First semantic argument of an `arguments` node.
///
/// The grammar treats comments as named extras, so a comment before the
/// first expression occupies that expression's named-child slot. Skip it;
/// return `None` when the list holds no argument expression.
fn first_argument(arguments: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut cursor = arguments.walk();
    arguments
        .named_children(&mut cursor)
        .find(|child| !child.is_extra())
}

/// Extract the identifier text of a `call` node's `target` field.
fn call_identifier<'a>(call: tree_sitter::Node<'_>, source: &'a str) -> Option<&'a str> {
    let ident = call.child_by_field_name("target")?;
    if ident.kind() == "identifier" {
        Some(&source[ident.start_byte()..ident.end_byte()])
    } else {
        None
    }
}

/// Get the `arguments` named child of a `call` node.
fn call_arguments(call: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut cursor = call.walk();
    call.named_children(&mut cursor)
        .find(|n| n.kind() == "arguments")
}

/// Get the `do_block` named child of a `call` node, if present.
fn call_do_block(call: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut cursor = call.walk();
    call.named_children(&mut cursor)
        .find(|n| n.kind() == "do_block")
}

/// Find the value node of a `<name>:` keyword pair inside an `arguments` node.
///
/// `arguments` carries a `keywords` named child whose `pair` children each
/// hold a `keyword` (e.g. `do: `) and a value. `keyword` node text includes
/// the trailing `": "`, so it is trimmed before comparison. Returns the value
/// node of the first matching pair, or `None`.
fn keyword_value<'a>(
    arguments: tree_sitter::Node<'a>,
    source: &str,
    name: &str,
) -> Option<tree_sitter::Node<'a>> {
    let mut cursor = arguments.walk();
    let keywords = arguments
        .named_children(&mut cursor)
        .find(|n| n.kind() == "keywords")?;
    let mut kw_cursor = keywords.walk();
    for pair in keywords.named_children(&mut kw_cursor) {
        if pair.kind() != "pair" {
            continue;
        }
        // Skip structurally incomplete pairs (tree-sitter error recovery can
        // produce them) rather than aborting -- a valid `do:` may follow a
        // broken earlier pair.
        let Some(keyword_node) = pair.child_by_field_name("key") else {
            continue;
        };
        let Some(value_node) = pair.child_by_field_name("value") else {
            continue;
        };
        let kw_text = &source[keyword_node.start_byte()..keyword_node.end_byte()];
        if kw_text.trim_end().trim_end_matches(':') == name {
            return Some(value_node);
        }
    }
    None
}

/// Compute the body span from a `do_block` node.
///
/// The `do_block` has unnamed `do` and `end` tokens as its first and last
/// children. The body span is the byte range from after the `do` keyword to
/// before the `end` keyword.
fn do_block_body_span(do_block: tree_sitter::Node<'_>) -> ByteRange {
    // Walk all children (named and unnamed) to find the do and end tokens.
    let child_count = do_block.child_count();
    let do_end = do_block
        .child(0)
        .map(|c| c.end_byte())
        .unwrap_or(do_block.start_byte());
    let last_idx = child_count.saturating_sub(1) as u32;
    let end_start = do_block
        .child(last_idx)
        .map(|c| c.start_byte())
        .unwrap_or(do_block.end_byte());
    ByteRange {
        start: do_end as u32,
        end: end_start as u32,
    }
}

/// Extract a `ModuleName` from a module-name node.
///
/// Accepts three node kinds:
///
/// - `"alias"` — an Elixir dotted path (`Foo.Bar`).  Split on '.' to get
///   the parts; the grammar allows whitespace around the separating dots
///   (`Foo . Bar`), so each part is trimmed.
/// - `"atom"` — an unquoted Erlang-style module atom (`:lists`).  The `atom`
///   node text includes the leading colon; strip it and return a
///   single-segment name.
/// - `"quoted_atom"` — a quoted Erlang-style module atom (`:"my-module"`).
///   tree-sitter-elixir emits this as a distinct named node kind from `atom`
///   (`_atom -> choice(atom, quoted_atom)`). Surface the raw inner spelling
///   between the quotes, including escape sequences as written and empty
///   atoms; an atom containing interpolation is a dynamic name and is
///   skipped like any other non-literal name.
///
/// Any other node kind returns `None` (non-literal name, silently skipped).
fn extract_module_name(node: tree_sitter::Node<'_>, source: &str) -> Option<ModuleName> {
    match node.kind() {
        "alias" => {
            let text = &source[node.start_byte()..node.end_byte()];
            Some(ModuleName {
                parts: alias_parts(text),
            })
        }
        "atom" => {
            // Unquoted atom nodes include the leading colon: `:lists`.
            let text = &source[node.start_byte()..node.end_byte()];
            let inner = text.strip_prefix(':')?;
            Some(ModuleName {
                parts: vec![inner.to_owned()],
            })
        }
        "quoted_atom" => {
            // `:"my-module"` -> quoted_atom(`:`, quoted_start `"`,
            // quoted_content/escape_sequence..., quoted_end `"`).
            if contains_interpolation(node) {
                return None;
            }
            let start = node.child_by_field_name("quoted_start")?;
            let end = node.child_by_field_name("quoted_end")?;
            let value = &source[start.end_byte()..end.start_byte()];
            Some(ModuleName {
                parts: vec![value.to_owned()],
            })
        }
        _ => None,
    }
}

/// Whether any descendant of `node` is an `interpolation` node.
fn contains_interpolation(node: tree_sitter::Node<'_>) -> bool {
    if node.kind() == "interpolation" {
        return true;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor).any(contains_interpolation)
}

/// Convert a tree-sitter node's byte range to a `ByteRange`.
fn byte_range(node: tree_sitter::Node<'_>) -> ByteRange {
    ByteRange {
        start: node.start_byte() as u32,
        end: node.end_byte() as u32,
    }
}

// ---------------------------------------------------------------------------
// Probe walk (early exit)
// ---------------------------------------------------------------------------

fn probe_node(node: tree_sitter::Node<'_>, source: &str) -> bool {
    if node.kind() == "call"
        && is_defmodule_call(node, source)
        && let Some(arguments) = call_arguments(node)
        && let Some(name_node) = first_argument(arguments)
        && name_node.kind() == "alias"
    {
        return true;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if probe_node(child, source) {
            return true;
        }
    }
    false
}
