//! Inline Erlang source: compile it and eval it **inside DREAM**, with no
//! external toolchain and no files (v0.8 QoL rung 1/3/4).
//!
//! The whole pipeline is OTP's own code, executed by DREAM:
//!
//! ```text
//! compile:  erl_scan:string -> erl_parse:parse_form -> compile:forms/2
//! eval:     erl_scan:string -> erl_parse:parse_exprs -> erl_eval:exprs/2
//! ```
//!
//! No `erlc` subprocess, no tempdir, no content-hashed artifact cache: the
//! compiler app IS bytecode, and DREAM runs bytecode. A test that compiles
//! three lines of inline Erlang therefore also exercises DREAM running the OTP
//! compiler -- a bonus, not the point.
//!
//! # What this is NOT for (read this before you reach for it)
//!
//! **1. Not for the differential oracle (ADR 0008), and not for the `.beam`
//! fixture spine.** Bytes produced by DREAM executing `compile:forms/2` are not
//! an independent reference: a DREAM bug can land on BOTH sides of a
//! DREAM-vs-C-BEAM comparison and cancel out. Oracle reference bytes and the
//! committed bytecode-execution fixtures keep coming from the real pinned
//! `erlc`. This helper is for the INTEROP surface -- the three-line Erlang shim
//! inside a Rust test that pokes a native process -- and for unit-level glue.
//!
//! **2. Not "free differential coverage" in the strong sense.** Compiling on
//! DREAM proves DREAM can EXECUTE the compiler app. It does NOT prove DREAM's
//! output MATCHES `erlc`'s. The test that proves *that* is
//! `tests/inmem_compile.rs::in_vm_compile_matches_erlc_byte_for_byte`, which
//! compiles the same source both ways and diffs the bytes.
//!
//! **3. Not a performance path.** `erl_eval` is a tree-walking interpreter over
//! the interpreter; DREAM measures a ~33x double-interp tax on the raw eval path
//! versus ~2x on OTP. Any *benchmark* fixture stays COMPILED. Eval is a
//! test-ergonomics tool.

use dreamvm::{ReprView, Term};
use dreamvm_nif::{Decode, IoData, TermRef};
use erly_symbols::Atom;

use crate::TestVmError;

/// A module compiled from inline source by DREAM's hosted OTP compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// The module name the source declared (`-module(Name).`).
    pub module: String,
    /// The `.beam` image, loadable with [`Vm::load_beam`](crate::Vm::load_beam).
    pub bytes: Vec<u8>,
}

/// Something that can apply `module:function(Args)` inside a DREAM VM with
/// already-built term arguments and hand back the result term.
///
/// One implementation per VM flavour (the stateless [`Vm`](crate::Vm), the
/// persistent [`LiveVm`](crate::LiveVm)) so the scan / parse / compile / eval
/// pipeline below is written once.
pub(crate) trait TermCall {
    /// Apply `module:function(args)`; `Err` on an unresolvable target or a
    /// raise.
    fn call_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<Term>,
    ) -> Result<Term, TestVmError>;
}

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(Atom::known(s))
}

fn is_atom(t: &Term, s: &str) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == s)
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term::cons(t, acc))
}

/// An Erlang string (a list of codepoints) -- what `erl_scan:string/1` takes.
fn erl_string(s: &str) -> Term {
    list(s.chars().map(|c| Term::int(c as i64)).collect())
}

/// Walk a proper list into a `Vec`. A non-list (or an improper tail) simply
/// ends the walk -- every list this module receives comes from OTP code that
/// returns proper lists.
fn to_vec(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        let next = match cur.view() {
            ReprView::Cons(head, tail) => {
                out.push(head.clone());
                tail.clone()
            }
            _ => return out,
        };
        cur = next;
    }
}

/// Read the `{Tag, ..}` of a tuple term.
fn tagged(t: &Term, tag: &str) -> Option<Vec<Term>> {
    let elems = t.as_tuple()?;
    elems.first().filter(|h| is_atom(h, tag))?;
    Some(elems.to_vec())
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

/// Render an OTP `ErrorInfo` (`{Location, Module, Description}`) the way `erlc`
/// does: ask the reporting module to `format_error/1` its own description.
///
/// The passthrough is deliberate -- a hand-rolled renderer would be a lossy
/// fake of a diagnostic OTP already knows how to write.
fn render_error_info(c: &mut impl TermCall, info: &Term) -> String {
    let Some(elems) = info.as_tuple() else {
        return format!("{info:?}");
    };
    if elems.len() != 3 {
        return format!("{info:?}");
    }
    let (loc, module, desc) = (&elems[0], &elems[1], &elems[2]);
    let line = match loc.view() {
        ReprView::Int(n) => n.to_string(),
        ReprView::Tuple(lc) if lc.len() == 2 => match (lc[0].view(), lc[1].view()) {
            (ReprView::Int(l), ReprView::Int(col)) => format!("{l}:{col}"),
            _ => format!("{loc:?}"),
        },
        _ => format!("{loc:?}"),
    };
    let ReprView::Atom(m) = module.view() else {
        return format!("{line}: {desc:?}");
    };
    let msg = c
        .call_terms(m.atom().as_str(), "format_error", vec![desc.clone()])
        .ok()
        .and_then(|chars| IoData::decode(TermRef::new(&chars)).ok())
        .map(|io| String::from_utf8_lossy(io.as_slice()).into_owned())
        .unwrap_or_else(|| format!("{desc:?}"));
    format!("{line}: {msg}")
}

/// Render `compile:forms/2`'s `[{File, [ErrorInfo]}]` error list.
fn render_compile_errors(c: &mut impl TermCall, errors: &Term) -> String {
    let mut out: Vec<String> = Vec::new();
    for per_file in to_vec(errors) {
        let Some(elems) = per_file.as_tuple() else {
            out.push(format!("{per_file:?}"));
            continue;
        };
        if elems.len() != 2 {
            out.push(format!("{per_file:?}"));
            continue;
        }
        for info in to_vec(&elems[1]) {
            out.push(render_error_info(c, &info));
        }
    }
    if out.is_empty() {
        format!("{errors:?}")
    } else {
        out.join("\n")
    }
}

// ---------------------------------------------------------------------------
// The pipeline
// ---------------------------------------------------------------------------

/// `erl_scan:string(Src)` -> the token list.
fn scan(c: &mut impl TermCall, src: &str) -> Result<Vec<Term>, TestVmError> {
    let scanned = c.call_terms("erl_scan", "string", vec![erl_string(src)])?;
    if let Some(e) = tagged(&scanned, "error") {
        return Err(TestVmError::ErlSyntax(render_error_info(c, &e[1])));
    }
    let ok = tagged(&scanned, "ok")
        .ok_or_else(|| TestVmError::ErlSyntax(format!("erl_scan:string/1 returned {scanned:?}")))?;
    Ok(to_vec(&ok[1]))
}

/// Split a token list on `dot` tokens: one chunk per Erlang form.
fn split_forms(tokens: Vec<Term>) -> Vec<Vec<Term>> {
    let mut forms = Vec::new();
    let mut chunk = Vec::new();
    for t in tokens {
        let is_dot = t
            .as_tuple()
            .and_then(|e| e.first())
            .map(|h| is_atom(h, "dot"))
            .unwrap_or(false);
        chunk.push(t);
        if is_dot {
            forms.push(std::mem::take(&mut chunk));
        }
    }
    // A trailing chunk with no dot is a truncated form; keep it so
    // `erl_parse:parse_form/1` reports the real syntax error.
    if !chunk.is_empty() {
        forms.push(chunk);
    }
    forms
}

/// Compile inline Erlang MODULE source with DREAM's hosted OTP compiler.
///
/// The source is a whole module (`-module(..).` + exports + clauses), exactly
/// what you would hand to `erlc`.
///
/// # Errors
///
/// - [`TestVmError::ErlSyntax`] -- `erl_scan` / `erl_parse` rejected the source
///   (the reporting module's own `format_error/1` text).
/// - [`TestVmError::ErlCompile`] -- `compile:forms/2` returned errors.
/// - [`TestVmError::ModuleNotOnCodePath`] -- the VM has no OTP code path, so
///   `compile` / `erl_scan` / `erl_parse` cannot be reached.
pub(crate) fn compile_erl(c: &mut impl TermCall, src: &str) -> Result<Compiled, TestVmError> {
    let mut forms: Vec<Term> = Vec::new();
    for chunk in split_forms(scan(c, src)?) {
        let parsed = c.call_terms("erl_parse", "parse_form", vec![list(chunk)])?;
        if let Some(e) = tagged(&parsed, "error") {
            return Err(TestVmError::ErlSyntax(render_error_info(c, &e[1])));
        }
        let ok = tagged(&parsed, "ok").ok_or_else(|| {
            TestVmError::ErlSyntax(format!("erl_parse:parse_form/1 returned {parsed:?}"))
        })?;
        forms.push(ok[1].clone());
    }

    // `return_errors` keeps the diagnostics as a TERM (the default writes them
    // to the group leader and returns bare `error`); `binary` keeps the image
    // in memory. `deterministic` drops the compile timestamp + the source path
    // from the `.beam`, which is what makes the erlc-vs-DREAM byte-for-byte
    // differential test possible at all.
    let opts = list(vec![
        atom("binary"),
        atom("return_errors"),
        atom("deterministic"),
    ]);
    let compiled = c.call_terms("compile", "forms", vec![list(forms), opts])?;

    if let Some(e) = tagged(&compiled, "error") {
        // `{error, Errors, Warnings}`.
        return Err(TestVmError::ErlCompile(render_compile_errors(c, &e[1])));
    }
    // `{ok, Module, Binary}` (+ a 4th warnings element when warnings fire).
    let ok = tagged(&compiled, "ok")
        .filter(|e| e.len() >= 3)
        .ok_or_else(|| TestVmError::ErlCompile(format!("compile:forms/2 returned {compiled:?}")))?;
    let ReprView::Atom(m) = ok[1].view() else {
        return Err(TestVmError::ErlCompile(format!(
            "compile:forms/2 module name was not an atom: {:?}",
            ok[1]
        )));
    };
    let module = m.atom().as_str().to_string();
    let bytes = ok[2]
        .as_binary()
        .ok_or_else(|| {
            TestVmError::ErlCompile("compile:forms/2 did not return a binary image".into())
        })?
        .to_vec();
    Ok(Compiled { module, bytes })
}

/// `erlang:load_module(Module, Bin)` -- register a freshly compiled image with
/// the RUNNING VM (the live-VM twin of `Vm::load_beam`, which pokes a stateless
/// registry directly).
///
/// `erlang:load_module/2` (`prepare_loading` + `finish_loading`, both real BIFs)
/// rather than `code:load_binary/3`, because the latter routes through the
/// `code_server` PROCESS -- which a bare persistent scheduler does not run (no
/// `.boot` script, no kernel supervision tree), so it `badarg`s on the
/// `erlang:send(code_server, ..)`. Same OTP contract, `{module, Module}`.
pub(crate) fn load_module(c: &mut impl TermCall, compiled: &Compiled) -> Result<(), TestVmError> {
    let outcome = c.call_terms(
        "erlang",
        "load_module",
        vec![atom(&compiled.module), Term::binary(compiled.bytes.clone())],
    )?;
    // `{module, Module}` on success, `{error, Reason}` otherwise.
    if tagged(&outcome, "module").is_some() {
        return Ok(());
    }
    Err(TestVmError::ErlCompile(format!(
        "erlang:load_module/2 rejected the compiled image: {outcome:?}"
    )))
}

/// Evaluate an inline Erlang EXPRESSION sequence with DREAM's hosted
/// `erl_eval`, with `bindings` pre-bound as variables.
///
/// `src` is a comma-separated expression sequence terminated by `.` -- the
/// `erl -eval` shape, NOT a module.
///
/// # Errors
///
/// - [`TestVmError::ErlSyntax`] -- the source did not scan / parse.
/// - [`TestVmError::Vm`] / the caller's eval error -- the expression raised.
pub(crate) fn eval_erl(
    c: &mut impl TermCall,
    src: &str,
    bindings: &[(&str, Term)],
) -> Result<Term, TestVmError> {
    let tokens = scan(c, src)?;
    let parsed = c.call_terms("erl_parse", "parse_exprs", vec![list(tokens)])?;
    if let Some(e) = tagged(&parsed, "error") {
        return Err(TestVmError::ErlSyntax(render_error_info(c, &e[1])));
    }
    let ok = tagged(&parsed, "ok").ok_or_else(|| {
        TestVmError::ErlSyntax(format!("erl_parse:parse_exprs/1 returned {parsed:?}"))
    })?;
    let exprs = ok[1].clone();

    // `erl_eval`'s binding struct is an orddict of `{Name, Value}` -- sorted by
    // name, which is what `orddict` (and therefore `erl_eval:binding/2`)
    // assumes.
    let mut sorted: Vec<(&str, Term)> = bindings.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let bs = list(
        sorted
            .into_iter()
            .map(|(name, value)| Term::tuple2(atom(name), value))
            .collect(),
    );

    let outcome = c.call_terms("erl_eval", "exprs", vec![exprs, bs])?;
    // `{value, Value, NewBindings}`.
    let v = tagged(&outcome, "value")
        .filter(|e| e.len() == 3)
        .ok_or_else(|| TestVmError::ErlEval(format!("erl_eval:exprs/2 returned {outcome:?}")))?;
    Ok(v[1].clone())
}

/// Evaluate an inline **Elixir** expression with DREAM's hosted
/// `Code.eval_string/2`, with `bindings` pre-bound as variables.
///
/// # Errors
///
/// [`TestVmError::ErlEval`] on an unexpected return shape; the caller's eval
/// error if the expression raised (an Elixir `CompileError` for bad syntax --
/// Elixir's own diagnostic, raised as an exception rather than returned).
pub(crate) fn eval_ex(
    c: &mut impl TermCall,
    src: &str,
    bindings: &[(&str, Term)],
) -> Result<Term, TestVmError> {
    // `Code.eval_string(String, Binding)`: an Elixir binary + a keyword list.
    let binding = list(
        bindings
            .iter()
            .map(|(name, value)| Term::tuple2(atom(name), value.clone()))
            .collect(),
    );
    let outcome = c.call_terms(
        "Elixir.Code",
        "eval_string",
        vec![Term::binary(src.as_bytes().to_vec()), binding],
    )?;
    // `{Value, NewBinding}`.
    let pair = outcome
        .as_tuple()
        .filter(|e| e.len() == 2)
        .ok_or_else(|| TestVmError::ErlEval(format!("Code.eval_string/2 returned {outcome:?}")))?;
    Ok(pair[0].clone())
}
