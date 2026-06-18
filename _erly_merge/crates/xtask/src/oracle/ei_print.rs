//! Ei-print oracle (erly-ei-print vs OTP ei_print_term)
//!
//! The probe is a tiny C harness (`oracles/ei-print/probe.c`) compiled
//! against the pinned OTP's `libei`. It drives the REAL `ei_print_term`
//! (via its in-memory sibling `ei_s_print_term`, same `print_term`
//! core) -- the exact function `erl_call` uses to print an RPC RESULT
//! term -- over each curated `Term`, fed as its version-less ETF
//! encoding, and emits the resulting text (or `ERR` on a formatter
//! rejection).
//!
//! The corpus lives here as Rust `Term` values (built once), encoded
//! via `erly_etf::encode_term`. The oracle file records each term's ETF
//! hex plus `ei`'s text; the Rust oracle test decodes the hex back to a
//! `Term` and asserts `erly_ei_print::print_term` reproduces `ei`'s
//! text string-for-string.

use std::path::{Path, PathBuf};
use std::process::Command;

use erly_etf::{BigInt, BitBinary, Export, NewFun, Sign, Term, encode_term};
use erly_symbols::{Atom, Pid, Port, Ref};
use serde::Serialize;

use super::shared::{otp_release, render_body, run_probe, write_oracle_file, xtask_dir};

const EI_PRINT_PROBE_REL: &str = "oracles/ei-print/probe.c";
const EI_PRINT_ORACLE_REL: &str = "../erly-ei-print/tests/fixtures/ei_print_oracle.toml";

#[derive(Serialize)]
struct EiPrintEntry {
    description: String,
    /// Version-less ETF hex of the term fed to `ei_print_term`.
    etf_hex: String,
    /// Text `ei_print_term` emitted, or the literal `ERR` when the
    /// formatter rejected the term.
    result: String,
}

/// Build one corpus case: a label plus the `Term` to render.
struct Case {
    description: &'static str,
    term: Term,
}

fn c(description: &'static str, term: Term) -> Case {
    Case { description, term }
}

fn small(n: u8) -> Term {
    Term::SmallInteger(n)
}

fn atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn improper(elements: Vec<Term>, tail: Term) -> Term {
    Term::List {
        elements,
        tail: Box::new(tail),
    }
}

fn charlist(s: &str) -> Term {
    list(s.bytes().map(Term::SmallInteger).collect())
}

fn float(f: f64) -> Term {
    Term::Float(f.try_into().expect("finite float for corpus"))
}

/// A SMALL_BIG value from a little-endian base-256 magnitude.
fn bigint(sign: Sign, digits: Vec<u8>) -> Term {
    Term::BigInt(BigInt { sign, digits })
}

/// The curated corpus. Every term shape `ei_print_term` covers that an
/// `erl_call` RPC result realistically carries, plus the quoting /
/// truncation / band edges.
fn corpus() -> Vec<Case> {
    let node = Atom::known("nonode@nohost");
    vec![
        // Integers (SMALL / INTEGER bands; ei prints %ld either way).
        c("int: zero", small(0)),
        c("int: small 42", small(42)),
        c("int: small max 255", small(255)),
        c("int: integer 256", Term::Integer(256)),
        c("int: negative one", Term::Integer(-1)),
        c("int: negative", Term::Integer(-12345)),
        c("int: i32 max", Term::Integer(i32::MAX)),
        c("int: i32 min", Term::Integer(i32::MIN)),
        // Bignums: <=64-bit band (decimal) and >64-bit band (16#HEX).
        c(
            "bignum: 2^64 (decimal band boundary, just over)",
            bigint(Sign::Positive, vec![0, 0, 0, 0, 0, 0, 0, 0, 1]),
        ),
        c(
            "bignum: 64-bit max (decimal band, fits)",
            bigint(Sign::Positive, vec![0xFF; 8]),
        ),
        c(
            "bignum: negative 64-bit",
            bigint(
                Sign::Negative,
                vec![0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10],
            ),
        ),
        c(
            "bignum: large positive (hex band)",
            bigint(
                Sign::Positive,
                vec![0xEF, 0xCD, 0xAB, 0x89, 0x67, 0x45, 0x23, 0x01, 0xFF],
            ),
        ),
        c(
            "bignum: large negative (hex band)",
            bigint(Sign::Negative, vec![0xFF; 10]),
        ),
        // Floats: %f -> six fractional digits.
        c("float: one point zero", float(1.0)),
        c("float: negative", float(-1.5)),
        c("float: many decimals (rounds to 6)", float(1.2345678)),
        c("float: large", float(100000.0)),
        c("float: small fraction", float(0.5)),
        // Atoms: bare and quoted (the !islower + alnum/_/@ rule).
        c("atom: bare foo", atom("foo")),
        c("atom: with underscore and at", atom("foo_bar@baz")),
        c("atom: mixed case after lowercase start", atom("fooBAR123")),
        c("atom: ok", atom("ok")),
        c("atom: quoted space", atom("Hello World")),
        c("atom: quoted uppercase start", atom("Foo")),
        c("atom: quoted with hyphen", atom("foo-bar")),
        c("atom: quoted empty", atom("")),
        c("atom: quoted node name", atom("node@host")),
        // Strings (charlist) vs integer lists.
        c("string: hello", charlist("hello")),
        c(
            "string: with newline byte",
            improper(vec![small(b'h'), small(b'\n'), small(b'i')], Term::Nil),
        ),
        c(
            "string: with tab and cr",
            list(vec![small(b'\t'), small(b'\r')]),
        ),
        c(
            "string: with control byte",
            list(vec![small(1), small(b'x')]),
        ),
        c("string: high byte", list(vec![small(0xFF), small(b'a')])),
        c(
            "list: non-string ints (>255 elem forces LIST)",
            list(vec![small(1), Term::Integer(256)]),
        ),
        c("list: of atoms", list(vec![atom("foo"), atom("bar")])),
        c("list: empty -> nil", Term::Nil),
        c("list: nested", list(vec![list(vec![small(1), small(2)])])),
        c(
            "list: improper tail",
            improper(vec![small(1), small(2)], small(3)),
        ),
        c(
            "list: improper atom tail",
            improper(vec![atom("a")], atom("b")),
        ),
        // Tuples.
        c("tuple: empty", Term::Tuple(vec![])),
        c("tuple: pair", Term::Tuple(vec![small(1), small(2)])),
        c(
            "tuple: nested",
            Term::Tuple(vec![atom("a"), Term::Tuple(vec![atom("b"), atom("c")])]),
        ),
        c(
            "tuple: ok-result shape",
            Term::Tuple(vec![atom("ok"), charlist("done")]),
        ),
        // Maps.
        c("map: empty", Term::Map(vec![])),
        c("map: single pair", Term::Map(vec![(atom("a"), small(1))])),
        c(
            "map: two pairs",
            Term::Map(vec![(atom("a"), small(1)), (atom("b"), small(2))]),
        ),
        c(
            "map: list key and value",
            Term::Map(vec![(list(vec![small(1), small(2)]), small(3))]),
        ),
        // Binaries: #Bin<...>, decimal bytes, truncation past 30.
        c("binary: empty", Term::Binary(vec![])),
        c("binary: three bytes", Term::Binary(vec![1, 2, 3])),
        c("binary: ascii bytes", Term::Binary(b"abc".to_vec())),
        c(
            "binary: exactly 30 bytes",
            Term::Binary((0u8..30).collect()),
        ),
        c(
            "binary: 31 bytes (truncates)",
            Term::Binary((0u8..31).collect()),
        ),
        // Bitstrings: #Bits<...> with the trailing partial byte.
        c(
            "bitstring: 1 full byte + 3 bits",
            Term::BitBinary(BitBinary::new(vec![0xAB, 0b1010_0000], 3).expect("valid bits")),
        ),
        c(
            "bitstring: whole bytes only",
            Term::BitBinary(BitBinary::new(vec![1, 2, 3], 8).expect("valid bits")),
        ),
        c(
            "bitstring: single partial byte (5 bits)",
            Term::BitBinary(BitBinary::new(vec![0b1101_1000], 5).expect("valid bits")),
        ),
        // Pids / ports / refs.
        c(
            "pid: local-shape",
            Term::Pid(Pid::new(node.clone(), 123, 0, 0)),
        ),
        c(
            "pid: with serial",
            Term::Pid(Pid::new(node.clone(), 42, 7, 0)),
        ),
        c(
            "port: local-shape",
            Term::Port(Port::new(node.clone(), 99, 0)),
        ),
        c(
            "ref: three id words",
            Term::Reference(Ref::new(node.clone(), 0, &[1, 2, 3]).expect("valid ref")),
        ),
        c(
            "ref: single id word",
            Term::Reference(Ref::new(node.clone(), 0, &[7]).expect("valid ref")),
        ),
        // High-bit identity words: ei prints num / serial / port id /
        // creation / ref words with SIGNED %d, so bit-31-set words
        // render negative. Distributed pids / refs carry random 32-bit
        // words, so this is the realistic remote-node path. Pin it.
        c(
            "pid: high-bit num and serial (signed %d)",
            Term::Pid(Pid::new(node.clone(), 0x8000_0001, 0xFFFF_FFFF, 0)),
        ),
        c(
            "port: 64-bit id truncates to low 32 then signed",
            Term::Port(Port::new(node.clone(), 0x1_FFFF_FFFF, 0x8000_0000)),
        ),
        c(
            "ref: high-bit id words (signed %d)",
            Term::Reference(
                Ref::new(node.clone(), 0, &[0xC1A2_B3D4, 0x0000_0045, 0]).expect("valid ref"),
            ),
        ),
        // Funs.
        c(
            "fun: export M:F/A",
            Term::Export(Export {
                module: Atom::known("lists"),
                function: Atom::known("reverse"),
                arity: 1,
            }),
        ),
        c(
            "fun: closure #Fun{...}",
            Term::NewFun(NewFun {
                size: 0,
                arity: 1,
                uniq: [0u8; 16],
                index: 5,
                module: Atom::known("mymod"),
                old_index: 5,
                old_uniq: 42,
                pid: Pid::new(node.clone(), 0, 0, 0),
                free_vars: vec![],
            }),
        ),
        // Nested realistic RPC result.
        c(
            "nested: {ok, [{name, \"alice\"}, {age, 30}]}",
            Term::Tuple(vec![
                atom("ok"),
                list(vec![
                    Term::Tuple(vec![atom("name"), charlist("alice")]),
                    Term::Tuple(vec![atom("age"), small(30)]),
                ]),
            ]),
        ),
        // A map-valued reply, the common gen_server:call shape.
        c(
            "nested: {ok, #{status => running, pids => [...]}}",
            Term::Tuple(vec![
                atom("ok"),
                Term::Map(vec![
                    (atom("status"), atom("running")),
                    (
                        atom("count"),
                        Term::Map(vec![(atom("active"), small(3)), (atom("idle"), small(0))]),
                    ),
                ]),
            ]),
        ),
    ]
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(s, "{b:02X}");
    }
    s
}

fn parse_ei_print_line(case: &Case, etf_hex: &str, line: &str) -> Result<EiPrintEntry, String> {
    // The probe echoes `<description>\t<text>`; text may itself contain
    // tabs, so split on the FIRST tab only.
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != case.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            case.description, echo
        ));
    }
    Ok(EiPrintEntry {
        description: case.description.to_string(),
        etf_hex: etf_hex.to_string(),
        result: rest.to_string(),
    })
}

/// Resolve the pinned OTP's `erl_interface` include and lib
/// directories from `code:root_dir()` via the mise-pinned `erl`.
fn resolve_ei_dirs() -> Result<(PathBuf, PathBuf), String> {
    let mut cmd = super::shared::mise_exec_for_canonical("erl")?;
    cmd.args([
        "-noshell",
        "-eval",
        "io:format(\"~s~n\", [code:root_dir()]), init:stop().",
    ]);
    let root = super::shared::run_command(&mut cmd, "erl code:root_dir()")?
        .trim()
        .to_string();
    let root = PathBuf::from(root);

    let lib_root = root.join("lib");
    let mut ei_dir: Option<PathBuf> = None;
    for entry in
        std::fs::read_dir(&lib_root).map_err(|e| format!("reading {}: {e}", lib_root.display()))?
    {
        let entry = entry.map_err(|e| format!("dir entry under {}: {e}", lib_root.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("erl_interface-") {
            ei_dir = Some(entry.path());
            break;
        }
    }
    let ei_dir = ei_dir.ok_or_else(|| {
        format!(
            "no erl_interface-* directory under {} -- is OTP installed?",
            lib_root.display()
        )
    })?;

    let include = ei_dir.join("include");
    let lib = ei_dir.join("lib");
    if !include.join("ei.h").is_file() {
        return Err(format!("ei.h not found under {}", include.display()));
    }
    if !lib.join("libei.a").is_file() {
        return Err(format!("libei.a not found under {}", lib.display()));
    }
    Ok((include, lib))
}

/// Compile `probe.c` against the pinned OTP `libei` into `out_bin`.
fn compile_probe(
    probe_src: &Path,
    include: &Path,
    lib: &Path,
    out_bin: &Path,
) -> Result<(), String> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let libei = lib.join("libei.a");
    let mut cmd = Command::new(&cc);
    cmd.arg(format!("-I{}", include.display()))
        .arg(probe_src)
        .arg("-o")
        .arg(out_bin)
        .arg(libei);
    let out = cmd
        .output()
        .map_err(|e| format!("spawning {cc} to compile ei-print probe: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "compiling ei-print probe.c failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Regenerate the erly-ei-print differential oracle by compiling and
/// driving `oracles/ei-print/probe.c` (real `libei`) over the curated
/// `Term` corpus built in this module.
///
/// Requires the mise-pinned OTP (for `libei` headers + archive) and a
/// C compiler (`cc`, or `$CC`). See ADR 0008.
pub fn gen_ei_print_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe_src = dir.join(EI_PRINT_PROBE_REL);
    let output = dir.join(EI_PRINT_ORACLE_REL);

    let cases = corpus();

    let (include, lib) = resolve_ei_dirs()?;

    let out_bin = std::env::temp_dir().join("erly-ei-print-probe");
    compile_probe(&probe_src, &include, &lib, &out_bin)?;

    // Encode each term to version-less ETF hex; the probe expects
    // `<description>\t<etf_hex>` per line.
    let etf_hexes: Vec<String> = cases
        .iter()
        .map(|case| {
            let mut bytes = Vec::new();
            encode_term(&case.term, &mut bytes);
            hex_encode(&bytes)
        })
        .collect();

    let stdin_lines: Vec<String> = cases
        .iter()
        .zip(&etf_hexes)
        .map(|(case, hex)| format!("{}\t{}", case.description, hex))
        .collect();

    let release = otp_release()?;

    let probe_cmd = Command::new(&out_bin);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EiPrintEntry> = cases
        .iter()
        .zip(&etf_hexes)
        .zip(&lines)
        .map(|((case, hex), line)| parse_ei_print_line(case, hex, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# ei_print_oracle.toml -- committed differential oracle for erly-ei-print\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-ei-print-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/ei-print/probe.c (real libei)\n\
         # Corpus:      crates/xtask/src/oracle/ei_print.rs::corpus()\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label for the case\n\
         #   etf_hex      -- version-less ETF encoding of the term fed to\n\
         #                   ei_print_term (the exact bytes erl_call's reply\n\
         #                   buffer holds past the version byte)\n\
         #   result       -- text ei_print_term emitted, or \"ERR\" on rejection\n\
         #\n\
         # The oracle test decodes etf_hex to a Term (erly-etf), runs\n\
         # erly_ei_print::print_term, and asserts the text matches `result`\n\
         # string-for-string. This pins print_term(t) == ei_print_term(t).\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} ei-print oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}
