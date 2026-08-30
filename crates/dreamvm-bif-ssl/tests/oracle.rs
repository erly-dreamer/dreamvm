//! Differential oracle test for `dreamvm-bif-ssl`.
//!
//! Loads the committed oracle TOML from `tests/oracles/ssl_oracle.toml`,
//! iterates each entry, dispatches the named `ssl:*` BIF directly via the
//! `BifTable`, and asserts DREAM's output matches the OTP-verified expected
//! result (a return term, or an `error:function_clause` exception).
//!
//! # Design
//!
//! Like the sibling `dreamvm-bif-crypto` oracle, this test calls BIFs
//! directly through `BifTable` -- not the full VM -- because the crate sits
//! at layer 7 and the answers are per-BIF behavioural questions. The TLS
//! handshake itself is non-deterministic against OTP and is NOT in the
//! oracle; the round-trip integration test in `src/tls.rs` covers it with a
//! real client. This oracle covers the deterministic, handshake-free surface:
//! return-value shapes, error atoms, and the exception class for
//! type-incorrect arguments (F-0002 nooptions, F-0006 function_clause).
//!
//! # Arg DSL
//!
//! Oracle entry fields name arguments via a tiny string DSL:
//! - `"nil"`            -> the empty list `[]`.
//! - `42`               -> integer (port field is a bare integer).
//! - `"atom:foo"`       -> the atom `foo`.
//! - `"cons_atom:foo"`  -> the single-element list `[foo]`.
//!
//! # Expected DSL
//!
//! - `expected = "{error, nooptions}"` etc. -- a flat `{error, Atom}` tuple.
//! - `expected_exception = "error:function_clause"` -- class:reason.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_ssl::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Oracle file types
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct SslOracleFile {
    provenance: Provenance,
    entries: Vec<SslEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct Provenance {
    otp_version: String,
    #[allow(dead_code)]
    generated_at: String,
    #[allow(dead_code)]
    xtask_command: String,
}

#[derive(Debug, serde::Deserialize)]
struct SslEntry {
    name: String,
    function: String,
    /// Port argument for `listen/2` (bare integer or `"atom:..."`).
    #[serde(default)]
    port: Option<toml::Value>,
    /// Socket argument for `setopts/2` / `getopts/2`.
    #[serde(default)]
    socket: Option<String>,
    /// Options / names argument (DSL string).
    #[serde(default)]
    opts: Option<String>,
    /// Expected return term in flat `{error, Atom}` notation.
    expected: Option<String>,
    /// Expected exception in "class:reason" form (e.g. "error:function_clause").
    expected_exception: Option<String>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

/// Build a term from the arg DSL.
fn dsl_term(spec: &str) -> Term {
    if spec == "nil" {
        Term::nil()
    } else if let Some(rest) = spec.strip_prefix("atom:") {
        atom_term(rest)
    } else if let Some(rest) = spec.strip_prefix("cons_atom:") {
        // Single-element proper list [atom].
        Term::cons(atom_term(rest), Term::nil())
    } else {
        panic!("unknown arg DSL spec: {spec:?}");
    }
}

/// Build the `port` argument from its TOML value (integer or `"atom:..."`).
fn port_term(v: &toml::Value) -> Term {
    match v {
        toml::Value::Integer(n) => Term::int(*n),
        toml::Value::String(s) => dsl_term(s),
        other => panic!("unsupported port value: {other:?}"),
    }
}

/// Parse a flat `{error, Atom}` expected-term notation.
fn parse_expected(spec: &str) -> Term {
    let inner = spec
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or_else(|| panic!("expected term must be a tuple: {spec:?}"));
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    assert_eq!(parts.len(), 2, "expected a 2-tuple: {spec:?}");
    Term::tuple(vec![atom_term(parts[0]), atom_term(parts[1])])
}

fn build_args(entry: &SslEntry) -> Vec<Term> {
    match entry.function.as_str() {
        "listen" => {
            let port = entry.port.as_ref().expect("listen needs port");
            let opts = entry.opts.as_deref().expect("listen needs opts");
            vec![port_term(port), dsl_term(opts)]
        }
        "setopts" | "getopts" => {
            let socket = entry
                .socket
                .as_deref()
                .expect("setopts/getopts needs socket");
            let opts = entry.opts.as_deref().expect("setopts/getopts needs opts");
            vec![dsl_term(socket), dsl_term(opts)]
        }
        other => panic!("oracle does not know how to build args for {other:?}"),
    }
}

fn arity_for(function: &str) -> u32 {
    match function {
        "listen" | "setopts" | "getopts" => 2,
        other => panic!("unknown arity for {other:?}"),
    }
}

fn load_oracle() -> SslOracleFile {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracles/ssl_oracle.toml");
    let bytes = std::fs::read_to_string(path).expect("read ssl_oracle.toml");
    toml::from_str(&bytes).expect("parse ssl_oracle.toml")
}

// ---------------------------------------------------------------------------
// Oracle runner
// ---------------------------------------------------------------------------

/// Every oracle entry dispatched via `BifTable` matches OTP.
#[test]
fn ssl_oracle_passes() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let mut count = 0usize;

    for entry in &oracle.entries {
        count += 1;
        let arity = arity_for(&entry.function);
        let args = build_args(entry);
        let bif_ref = bif_table
            .lookup("ssl", &entry.function, arity)
            .unwrap_or_else(|| panic!("ssl:{}/{arity} must be in BifTable", entry.function));
        let result = bif_table.dispatch(bif_ref, &args);

        match (&entry.expected, &entry.expected_exception) {
            (Some(expected_spec), None) => {
                let bif_return = result.unwrap_or_else(|e| {
                    panic!(
                        "entry {:?}: expected a value, got exception {e:?}",
                        entry.name
                    )
                });
                let got = match bif_return {
                    NativeOutcome::Return(t) => t,
                    _ => panic!(
                        "entry {:?}: expected NativeOutcome::Return, got Trap",
                        entry.name
                    ),
                };
                let want = parse_expected(expected_spec);
                assert_eq!(got, want, "entry {:?}: return-value mismatch", entry.name);
            }
            (None, Some(exc_spec)) => {
                let (class, reason) = exc_spec
                    .split_once(':')
                    .unwrap_or_else(|| panic!("bad exception spec: {exc_spec:?}"));
                assert_eq!(class, "error", "only error-class entries supported");
                let exc = match result {
                    Err(e) => e,
                    Ok(t) => {
                        panic!(
                            "entry {:?}: expected exception, got value {t:?}",
                            entry.name
                        )
                    }
                };
                match exc.value.view() {
                    ReprView::Atom(a) => assert_eq!(
                        a.atom().as_str(),
                        reason,
                        "entry {:?}: exception reason mismatch",
                        entry.name
                    ),
                    other => panic!(
                        "entry {:?}: expected atom reason, got {other:?}",
                        entry.name
                    ),
                }
            }
            _ => panic!(
                "entry {:?}: must set exactly one of expected / expected_exception",
                entry.name
            ),
        }
    }

    eprintln!(
        "ssl_oracle_passes: {count} entries dispatched via BifTable against OTP {}",
        oracle.provenance.otp_version
    );
}
