//! Pretty-printing the `dreamvm run` result term the way `erl` does.
//!
//! ## The gap this closes
//!
//! `dreamvm run <mod> <mfa>` prints the returned term with `println!("{result}")`,
//! which routes through `dreamvm_term`'s flat `Display` impl. That impl is
//! byte-for-byte identical to OTP's `~p` term *grammar* (atom quoting, string detection,
//! map/tuple/list rendering) but always emits the term on a single line. Bare
//! `erl -noshell -eval 'io:format("~p~n",[T])'` runs the term through
//! `io_lib_pretty`, which line-*wraps* any term whose flat width exceeds the
//! print width (80 columns) and indents the nested structure. So for a wide
//! result the two agreed on every character except the line framing, and
//! `dreamvm run` stdout was not byte-comparable to `erl` without whitespace
//! canonicalisation.
//!
//! ## Why we call the real `io_lib:format` instead of re-porting the algorithm
//!
//! DREAM already ships and executes OTP's own `io_lib_pretty.beam`: when a
//! module running under DREAM calls `io:format("~p", [T])`, the erly format
//! engine drives the real bytecode and the wrapping is byte-identical to C BEAM
//! (locked down by `tests/dream_io_lib_pretty_wrap_diff.rs`). Re-implementing
//! the ~1600-line width-budgeted layout in Rust would fork an algorithm that
//! already lives, correct, one layer down -- a single-consumer costume the
//! simplicity stewardship warns against, and a permanent divergence risk on the
//! exotic edges (binary reflow, native-record indent). So we format the result
//! by calling `io_lib:format("~p~n", [Result])` inside the VM and writing the
//! bytes it returns: byte-exact by construction for *every* term shape, no cases
//! deferred.
//!
//! ## Not disturbing the user run
//!
//! `cmd_run` runs the user MFA against the code path built from `-pa`/`-pz`/
//! `ERL_LIBS`/`dream.toml` -- it does not carry the embedded OTP set, so the
//! result printer installs an OTP code path (the embedded stdlib blob) only
//! *after* the user function has returned. The user computation ran to
//! completion first; enriching the code path now cannot retroactively change
//! what it did.
//!
//! ## Fallback
//!
//! Formatting needs the embedded OTP blob (this build carries one; a build
//! without it, or one where the format call fails for any reason, degrades to
//! the flat `Display` rendering -- the prior behaviour) so a stripped
//! environment still prints a result rather than nothing.

use dreamvm::{ReprView, Term, Vm};
use dreamvm_code_server::{CodePath, CodePathSources};

/// Format `result` the way `erl -noshell -eval 'io:format("~p~n",[T])'` would,
/// by driving the VM's real `io_lib:format/2`. Returns the rendered string
/// (already terminated by the `~n` newline) or `None` if the embedded OTP set is
/// unavailable or the format call fails -- in which case the caller should fall
/// back to the flat `Display` rendering.
///
/// `vm` is the same VM that produced `result`; its code path is replaced with an
/// embedded-OTP path for the format call. This is safe because the user MFA has
/// already returned by the time this runs.
pub(crate) fn pretty_format_result(
    vm: &mut Vm,
    result: &Term,
    embedded_otp: Option<&dreamvm_code_server::EmbeddedArchive>,
) -> Option<String> {
    // Build a code path over the embedded OTP stdlib blob so `io_lib` and its
    // callees (`io_lib_format`, `io_lib_pretty`, `unicode`, ...) resolve.
    let embedded = embedded_otp?.clone();
    let mut code_path = CodePath::from_sources(&CodePathSources::default());
    code_path.set_path(embedded.lib_ebin_dirs());
    code_path.add_embedded_archive(embedded);

    // `io_lib` must be the *entry* module of the format call: `run_scheduled`
    // only lazy-loads callees, never the entry. Read its bytes from the blob and
    // register it; the callees auto-load against the code path we install below.
    let io_lib = erly_symbols::Atom::from_utf8(b"io_lib").ok()?;
    let io_lib_bytes = code_path.resolve_module(&io_lib).ok().flatten()?.bytes;

    vm.configure_code_path(code_path);
    vm.load_bytes(&io_lib_bytes).ok()?;

    // Build and dispatch `io_lib:format("~p~n", [Result])`.
    //
    // We reuse the exact format string the oracle uses: `io:format("~p~n", ..)`
    // is `io_lib:format("~p~n", ..)` piped to the device, so the chars we get
    // back are byte-identical to what `erl` writes, trailing newline included.
    let fmt = charlist("~p~n");
    let data = Term::cons(result.clone(), Term::nil());
    let call_args = [fmt, data];

    let rendered = vm.run_scheduled("io_lib", "format", &call_args).ok()?;
    flatten_chardata(&rendered)
}

/// Build a charlist (proper list of codepoint integers) from an ASCII string.
fn charlist(s: &str) -> Term {
    let mut list = Term::nil();
    for c in s.chars().rev() {
        list = Term::cons(Term::from(c as i64), list);
    }
    list
}

/// Flatten the chardata `io_lib:format` returns (a possibly deep list of
/// codepoint integers and binaries) into a `String`.
///
/// The spine is walked with an explicit stack rather than recursion so a long
/// flat charlist (e.g. a wide result rendered to thousands of characters) cannot
/// overflow the Rust stack. Codepoints are decoded to `char`, matching a
/// `-noshell` node's unicode standard-io device; for the ASCII-only output that
/// `~p` produces on ordinary terms this is a straight byte copy. Returns `None`
/// on any element that is not valid chardata (never expected from `io_lib`).
fn flatten_chardata(t: &Term) -> Option<String> {
    let mut buf = String::new();
    // LIFO stack of pending subterms; a cons pushes tail then head so the head
    // is processed first, preserving left-to-right order.
    let mut stack: Vec<&Term> = vec![t];
    while let Some(node) = stack.pop() {
        match node.view() {
            ReprView::Nil => {}
            ReprView::Int(n) => buf.push(char::from_u32(u32::try_from(n).ok()?)?),
            ReprView::Binary(bytes) => buf.push_str(&String::from_utf8_lossy(bytes)),
            ReprView::Cons(head, tail) => {
                stack.push(tail);
                stack.push(head);
            }
            _ => return None,
        }
    }
    Some(buf)
}
