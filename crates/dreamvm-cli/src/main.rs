//! `dreamvm-cli`: the DREAM command-line entry point.
//!
//! Realizes the v0.1 success criterion:
//!   `dreamvm-cli run factorial.beam factorial:fact/1 20`
//! prints `2432902008176640000` and exits 0.
//!
//! See `docs/crates/dreamvm-cli.md` for scope and design rationale.

use clap::{Parser, Subcommand};
use dreamvm_term::Repr;
use std::path::PathBuf;
use std::process::ExitCode;

// ---------------------------------------------------------------------------
// Exit codes
// ---------------------------------------------------------------------------

/// Exit 0: success; result printed.
const EXIT_SUCCESS: u8 = 0;
/// Exit 1: runtime exception in the called function.
const EXIT_EXCEPTION: u8 = 1;
/// Exit 2: usage error (bad args, bad MFA syntax, missing file).
const EXIT_USAGE: u8 = 2;
/// Exit 3: load error (malformed .beam, missing module or export).
const EXIT_LOAD_ERROR: u8 = 3;
/// Exit 4: internal DREAM bug; structured diagnostic on stderr.
const EXIT_INTERNAL: u8 = 4;

// ---------------------------------------------------------------------------
// CLI structure
// ---------------------------------------------------------------------------

#[derive(Parser)]
#[command(
    name = "dreamvm-cli",
    version,
    about = "DREAM: a Rust BEAM-compatible VM"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Load a .beam file and call an exported function.
    Run {
        /// Path to the .beam file to load.
        beam_file: PathBuf,
        /// MFA in `module:function/arity` form (e.g. `factorial:fact/1`).
        mfa: String,
        /// Integer arguments to pass to the function.
        #[arg(num_args = 0..)]
        args: Vec<String>,
    },
    /// Inspect a .beam file (chunks, atoms, IR).
    Inspect {
        #[command(subcommand)]
        what: InspectWhat,
    },
}

#[derive(Subcommand)]
enum InspectWhat {
    /// List the IFF chunks in a .beam file.
    Chunks {
        /// Path to the .beam file.
        beam_file: PathBuf,
    },
    /// Dump the atom table for a .beam file.
    Atoms {
        /// Path to the .beam file.
        beam_file: PathBuf,
    },
    /// Dump the lowered DREAM IR for a function.
    Ir {
        /// Path to the .beam file.
        beam_file: PathBuf,
        /// MFA in `module:function/arity` form (e.g. `factorial:fact/1`).
        mfa: String,
    },
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Run {
            beam_file,
            mfa,
            args,
        } => cmd_run(beam_file, &mfa, &args),
        Command::Inspect { what } => cmd_inspect(what),
    }
}

// ---------------------------------------------------------------------------
// MFA parser
// ---------------------------------------------------------------------------

/// Parse a `module:function/arity` string.
///
/// Returns `(module, function, arity)` on success, or an error string
/// suitable for printing on stderr.
fn parse_mfa(mfa: &str) -> Result<(String, String, u32), String> {
    // Split on ':' to separate module from the rest.
    let colon_pos = mfa.find(':').ok_or_else(|| {
        format!("MFA {mfa:?}: missing ':' separator (expected module:function/arity)")
    })?;
    let module = &mfa[..colon_pos];
    let rest = &mfa[colon_pos + 1..];

    // Split the rest on '/' to separate function from arity.
    let slash_pos = rest
        .rfind('/')
        .ok_or_else(|| format!("MFA {mfa:?}: missing '/' separator (expected function/arity)"))?;
    let function = &rest[..slash_pos];
    let arity_str = &rest[slash_pos + 1..];

    if module.is_empty() {
        return Err(format!("MFA {mfa:?}: module name must not be empty"));
    }
    if function.is_empty() {
        return Err(format!("MFA {mfa:?}: function name must not be empty"));
    }

    let arity = arity_str.parse::<u32>().map_err(|_| {
        format!("MFA {mfa:?}: arity {arity_str:?} is not a valid non-negative integer")
    })?;

    Ok((module.to_string(), function.to_string(), arity))
}

// ---------------------------------------------------------------------------
// Term argument parser
// ---------------------------------------------------------------------------

/// Parse a CLI string argument as a `dreamvm::Term`.
///
/// v0.1 coverage:
/// - Integers: `20`, `-1`, `0`
/// - Atoms: `ok`, `error`, `'My Atom'`
/// - Lists: `[1,2,3]`, `[]`
/// - Tuples: `{ok,42}`
///
/// Returns an error string on parse failure.
fn parse_term_arg(s: &str) -> Result<dreamvm::Term, String> {
    let s = s.trim();
    // Try integer first.
    if let Ok(n) = s.parse::<i64>() {
        return Ok(dreamvm::Term::from(n));
    }
    // Nil / empty list.
    if s == "[]" {
        return Ok(dreamvm::Term(Repr::Nil));
    }
    // List: `[elem, ...]`
    if s.starts_with('[') && s.ends_with(']') {
        let inner = &s[1..s.len() - 1];
        return parse_list(inner);
    }
    // Tuple: `{elem, ...}`
    if s.starts_with('{') && s.ends_with('}') {
        let inner = &s[1..s.len() - 1];
        return parse_tuple(inner);
    }
    // Quoted atom: `'...'`
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        let name = &s[1..s.len() - 1];
        return Ok(make_atom_term(name));
    }
    // Unquoted atom: starts with lowercase letter or underscore.
    if s.chars()
        .next()
        .map(|c| c.is_lowercase() || c == '_')
        .unwrap_or(false)
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '@')
    {
        return Ok(make_atom_term(s));
    }
    Err(format!(
        "cannot parse {s:?} as a Term; supported: integers, atoms, lists, tuples"
    ))
}

/// Build an atom `Term` from a name string.
///
/// Uses a temporary `AtomTable` to intern the atom name. The atoms passed to
/// `Vm::call` are re-interned by the `Vm`'s own atom table internally.
fn make_atom_term(name: &str) -> dreamvm::Term {
    let table = dreamvm_atom_table::AtomTable::default();
    let idx = table
        .intern(name)
        .expect("atom table cap exceeded in arg parser");
    dreamvm::Term(Repr::Atom(idx))
}

/// Split a comma-separated element string respecting brackets/braces.
fn split_elements(s: &str) -> Vec<String> {
    let mut elems = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '[' | '{' | '(' => depth += 1,
            ']' | '}' | ')' => depth -= 1,
            ',' if depth == 0 => {
                elems.push(s[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    // Last element.
    let tail = s[start..].trim();
    if !tail.is_empty() {
        elems.push(tail.to_string());
    }
    elems
}

/// Parse `inner` as the contents of `[inner]` into a list `Term`.
fn parse_list(inner: &str) -> Result<dreamvm::Term, String> {
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(dreamvm::Term(Repr::Nil));
    }
    let elems = split_elements(inner);
    // Build a proper list from back to front.
    let mut tail = dreamvm::Term(Repr::Nil);
    for elem_str in elems.into_iter().rev() {
        let head = parse_term_arg(&elem_str)?;
        tail = dreamvm::Term(Repr::Cons(Box::new((head, tail))));
    }
    Ok(tail)
}

/// Parse `inner` as the contents of `{inner}` into a tuple `Term`.
fn parse_tuple(inner: &str) -> Result<dreamvm::Term, String> {
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(dreamvm::Term(Repr::Tuple(vec![])));
    }
    let elems = split_elements(inner);
    let terms: Result<Vec<_>, _> = elems.iter().map(|s| parse_term_arg(s)).collect();
    Ok(dreamvm::Term(Repr::Tuple(terms?)))
}

// ---------------------------------------------------------------------------
// Term display
// ---------------------------------------------------------------------------

/// Format a `Term` for human-readable output.
///
/// Integers print as decimal. Atoms print as their name (quoted if they
/// contain non-identifier characters). Nil prints as `[]`. Lists and tuples
/// use Erlang notation.
fn format_term(term: &dreamvm::Term, atom_table: &dreamvm_atom_table::AtomTable) -> String {
    match &term.0 {
        Repr::Int(n) => n.to_string(),
        // BigInt: print in decimal, matching BEAM's integer printing.
        // OTP: io_lib:format("~p", [BigInt]) prints the decimal representation.
        Repr::BigInt(n) => n.to_string(),
        Repr::Float(v) => format!("{v}"),
        Repr::Atom(idx) => {
            if let Some(name) = atom_table.by_index(idx.clone()) {
                format_atom_name(&name)
            } else {
                // Fallback: use the canonical atom string from the AtomIndex.
                format_atom_name(idx.atom().as_str())
            }
        }
        Repr::Nil => "[]".to_string(),
        Repr::Cons(cell) => format_list(&cell.0, &cell.1, atom_table),
        Repr::Tuple(elems) => {
            let formatted: Vec<String> = elems.iter().map(|e| format_term(e, atom_table)).collect();
            format!("{{{}}}", formatted.join(","))
        }
        Repr::Pid(_) => "#Pid<...>".to_string(),
        Repr::Ref(_) => "#Ref<...>".to_string(),
        Repr::Port(_) => "#Port<...>".to_string(),
        // Resources print as a placeholder. The full Display format (#Ref<resource:type>)
        // awaits the impl Display for Term work routed to G2.
        Repr::Resource(r) => format!("#Ref<resource:{}>", r.type_name()),
        Repr::Map(_) => "#{...}".to_string(),
        Repr::Binary(bytes) => format!("<<{bytes:?}>>"),
        // Fun terms: print in a recognisable but non-parseable form.
        // Full Display (matching OTP's #Fun<M.I.U>) awaits G2 impl Display for Term.
        Repr::Fun(f) => format!("#Fun<{}.{}.{}>", f.index, f.old_uniq, f.arity),
        Repr::NonValue => "#NonValue<sentinel>".to_string(),
    }
}

/// Format an atom name, quoting if needed.
fn format_atom_name(name: &str) -> String {
    let needs_quote = name.is_empty()
        || !name
            .chars()
            .next()
            .map(|c| c.is_lowercase())
            .unwrap_or(false)
        || name
            .chars()
            .any(|c| !c.is_alphanumeric() && c != '_' && c != '@');
    if needs_quote {
        format!("'{name}'")
    } else {
        name.to_string()
    }
}

/// Format a list term (cons cell head + tail).
fn format_list(
    head: &dreamvm::Term,
    tail: &dreamvm::Term,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> String {
    let mut elems = Vec::new();
    let mut cells: Vec<(dreamvm::Term, dreamvm::Term)> = Vec::new();
    cells.push((head.clone(), tail.clone()));

    loop {
        let idx = cells.len() - 1;
        let (h, t) = &cells[idx];
        elems.push(format_term(h, atom_table));
        match &t.0 {
            Repr::Nil => {
                return format!("[{}]", elems.join(","));
            }
            Repr::Cons(cell) => {
                let next = (cell.0.clone(), cell.1.clone());
                cells.push(next);
            }
            _ => {
                return format!("[{}|{}]", elems.join(","), format_term(t, atom_table));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// cmd_run
// ---------------------------------------------------------------------------

fn cmd_run(beam_file: PathBuf, mfa: &str, raw_args: &[String]) -> ExitCode {
    // 1. Parse MFA.
    let (module, function, arity) = match parse_mfa(mfa) {
        Ok(triple) => triple,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    // 2. Parse arguments.
    let mut args: Vec<dreamvm::Term> = Vec::with_capacity(raw_args.len());
    for raw in raw_args {
        match parse_term_arg(raw) {
            Ok(term) => args.push(term),
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }

    // 3. Arity consistency check.
    if args.len() as u32 != arity {
        eprintln!(
            "error: MFA specifies arity {arity} but {} argument(s) provided",
            args.len()
        );
        return ExitCode::from(EXIT_USAGE);
    }

    // 4. Verify file exists before attempting to load (gives cleaner error).
    if !beam_file.exists() {
        eprintln!("error: file not found: {}", beam_file.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }

    // 5. Load and run.
    let mut vm = dreamvm::Vm::new();

    if let Err(e) = vm.load(&beam_file) {
        eprintln!("error: load failed for {}: {e}", beam_file.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }

    // Use the scheduled path for all calls: it handles both single-process
    // functions (like factorial) and multi-process functions (like ring) that
    // use spawn/send/receive. The v0.1 `Vm::call()` synchronous path is still
    // available for embedding use but is not appropriate for the CLI's general
    // run subcommand, which must support process-bearing modules.
    match vm.run_scheduled(&module, &function, &args) {
        Ok(result) => {
            // Use a fresh atom table to resolve atom names in the result.
            // For integer results (the primary path) no resolution needed.
            let display_table = dreamvm_atom_table::AtomTable::default();
            println!("{}", format_term(&result, &display_table));
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(dreamvm::VmError::UnknownModule(name)) => {
            eprintln!("error: no module named {name:?} was loaded");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(dreamvm::VmError::UnknownFunction {
            module,
            function,
            arity,
        }) => {
            eprintln!("error: {module}:{function}/{arity} is not exported");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(dreamvm::VmError::CallError(interp_err)) => {
            use dreamvm_interp::InterpError;
            match interp_err {
                InterpError::Exception(exc) => {
                    eprintln!("error: runtime exception: {exc:?}");
                    ExitCode::from(EXIT_EXCEPTION)
                }
                other => {
                    eprintln!("error: interpreter fault: {other}");
                    ExitCode::from(EXIT_INTERNAL)
                }
            }
        }
        Err(dreamvm::VmError::LoadError(e)) => {
            eprintln!("error: load error: {e}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(dreamvm::VmError::IrError(e)) => {
            eprintln!("error: IR lowering error: {e}");
            ExitCode::from(EXIT_INTERNAL)
        }
        Err(dreamvm::VmError::SchedulerError(msg)) => {
            eprintln!("error: scheduler fault: {msg}");
            ExitCode::from(EXIT_INTERNAL)
        }
    }
}

// ---------------------------------------------------------------------------
// cmd_inspect
// ---------------------------------------------------------------------------

fn cmd_inspect(what: InspectWhat) -> ExitCode {
    match what {
        InspectWhat::Chunks { beam_file } => cmd_inspect_chunks(beam_file),
        InspectWhat::Atoms { beam_file } => cmd_inspect_atoms(beam_file),
        InspectWhat::Ir { beam_file, mfa } => cmd_inspect_ir(beam_file, &mfa),
    }
}

fn cmd_inspect_chunks(beam_file: PathBuf) -> ExitCode {
    if !beam_file.exists() {
        eprintln!("error: file not found: {}", beam_file.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }
    match dreamvm_loader::load_beam(&beam_file) {
        Ok(module_repr) => {
            println!("Module: {}", module_repr.name.as_str());
            println!("Atoms: {} atoms (AtU8/Atom chunk)", module_repr.atoms.len());
            println!("Code: {} functions", module_repr.functions.len());
            println!("ExpT: {} exports", module_repr.exports.len());
            println!("ImpT: {} imports", module_repr.imports.len());
            if !module_repr.locals.is_empty() {
                println!("LocT: {} locals", module_repr.locals.len());
            }
            if !module_repr.literals.is_empty() {
                println!("LitT: {} literals", module_repr.literals.len());
            }
            if module_repr.line_table.is_some() {
                println!("Line: present");
            }
            if module_repr.attributes.is_some() {
                println!("Attr: present");
            }
            println!(
                "MD5: {}",
                module_repr
                    .md5
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
    }
}

fn cmd_inspect_atoms(beam_file: PathBuf) -> ExitCode {
    if !beam_file.exists() {
        eprintln!("error: file not found: {}", beam_file.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }
    match dreamvm_loader::load_beam(&beam_file) {
        Ok(module_repr) => {
            for (i, atom) in module_repr.atoms.iter().enumerate() {
                // Wire index is 1-based.
                println!("{}: {}", i + 1, atom.as_str());
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
    }
}

/// `AtomLowerer` adapter used in `inspect ir`.
struct IrAtomLowerer<'a>(&'a dreamvm_atom_table::AtomTable);

impl<'a> dreamvm_ir::AtomLowerer for IrAtomLowerer<'a> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("atom table cap exceeded in inspect ir")
    }
}

fn cmd_inspect_ir(beam_file: PathBuf, mfa: &str) -> ExitCode {
    if !beam_file.exists() {
        eprintln!("error: file not found: {}", beam_file.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }

    let (module_name, function_name, arity) = match parse_mfa(mfa) {
        Ok(triple) => triple,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let module_repr = match dreamvm_loader::load_beam(&beam_file) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };

    let atom_table = dreamvm_atom_table::AtomTable::default();
    let bif_table = dreamvm_bif_erlang::BifTable::new();

    let dream_module =
        match dreamvm_ir::lower(&module_repr, &IrAtomLowerer(&atom_table), &bif_table) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("error: IR lowering failed: {e}");
                return ExitCode::from(EXIT_INTERNAL);
            }
        };

    let func_atom = atom_table
        .intern(&function_name)
        .expect("atom table cap exceeded");

    let func_ir = dream_module
        .functions
        .iter()
        .find(|f| f.name == func_atom && f.arity == arity);

    let func_ir = match func_ir {
        Some(f) => f,
        None => {
            eprintln!(
                "error: {module_name}:{function_name}/{arity} not found in {}",
                beam_file.display()
            );
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };

    println!("{module_name}:{function_name}/{arity}:");

    let entry_offset = dream_module
        .label_offsets
        .get(&func_ir.entry)
        .copied()
        .unwrap_or(0);

    // Print until the next function's entry or end of instructions.
    let next_func_offset = dream_module
        .functions
        .iter()
        .filter_map(|f| {
            if f.entry != func_ir.entry {
                dream_module.label_offsets.get(&f.entry).copied()
            } else {
                None
            }
        })
        .filter(|&off| off > entry_offset)
        .min()
        .unwrap_or(dream_module.instructions.len());

    for (i, instr) in dream_module.instructions[entry_offset..next_func_offset]
        .iter()
        .enumerate()
    {
        println!("  {:4}: {instr:?}", entry_offset + i);
    }

    ExitCode::from(EXIT_SUCCESS)
}

// ---------------------------------------------------------------------------
// Unit tests for the arg parser
// ---------------------------------------------------------------------------

#[cfg(test)]
mod unit_tests {
    use super::*;
    use dreamvm::Term;
    use dreamvm_term::Repr;

    #[test]
    fn parse_integer_positive() {
        let t = parse_term_arg("42").unwrap();
        assert_eq!(t, Term::from(42i64));
    }

    #[test]
    fn parse_integer_negative() {
        let t = parse_term_arg("-1").unwrap();
        assert_eq!(t, Term::from(-1i64));
    }

    #[test]
    fn parse_integer_zero() {
        let t = parse_term_arg("0").unwrap();
        assert_eq!(t, Term::from(0i64));
    }

    #[test]
    fn parse_nil() {
        let t = parse_term_arg("[]").unwrap();
        assert_eq!(t, Term(Repr::Nil));
    }

    #[test]
    fn parse_list_of_integers() {
        let t = parse_term_arg("[1,2,3]").unwrap();
        let expected = Term(Repr::Cons(Box::new((
            Term::from(1i64),
            Term(Repr::Cons(Box::new((
                Term::from(2i64),
                Term(Repr::Cons(Box::new((Term::from(3i64), Term(Repr::Nil))))),
            )))),
        ))));
        assert_eq!(t, expected);
    }

    #[test]
    fn parse_empty_tuple() {
        let t = parse_term_arg("{}").unwrap();
        assert_eq!(t, Term(Repr::Tuple(vec![])));
    }

    #[test]
    fn parse_tuple_with_elements() {
        let t = parse_term_arg("{1,2}").unwrap();
        assert_eq!(
            t,
            Term(Repr::Tuple(vec![Term::from(1i64), Term::from(2i64)]))
        );
    }

    #[test]
    fn parse_mfa_valid() {
        let (m, f, a) = parse_mfa("factorial:fact/1").unwrap();
        assert_eq!(m, "factorial");
        assert_eq!(f, "fact");
        assert_eq!(a, 1);
    }

    #[test]
    fn parse_mfa_missing_colon() {
        assert!(parse_mfa("factorialfact/1").is_err());
    }

    #[test]
    fn parse_mfa_missing_slash() {
        assert!(parse_mfa("factorial:fact").is_err());
    }

    #[test]
    fn parse_mfa_bad_arity() {
        assert!(parse_mfa("factorial:fact/xyz").is_err());
    }

    #[test]
    fn parse_unquoted_atom_ok() {
        let t = parse_term_arg("ok").unwrap();
        assert!(matches!(t.0, Repr::Atom(_)));
    }

    #[test]
    fn parse_quoted_atom() {
        let t = parse_term_arg("'My Atom'").unwrap();
        assert!(matches!(t.0, Repr::Atom(_)));
    }
}
