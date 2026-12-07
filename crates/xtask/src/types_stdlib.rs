//! Generator for the `erly-types-stdlib` corpus.
//!
//! Runs the full spec-lowering pipeline in-process against the
//! `mise.toml`-pinned OTP (`stdlib`, `kernel`, and preloaded modules) and
//! emits committed Rust builder source under
//! `crates/erly-types-stdlib/src/generated/`:
//!
//! ```text
//! .beam bytes
//!   -> erly_beam_format::ParsedBeam (Dbgi -> DebugInfo::Erlang)
//!   -> erly_erl_ast::parse_forms (abstract code -> Module)
//!   -> erly_spec::from_forms (forms -> SpecDb)
//!   -> erly_spec_lower::lower_spec_db (SpecDb -> LoweredSpecs in a TypeCtx)
//!   -> walk each lowered Type via TypeCtx::kind, emit TypeCtx constructor
//!      calls as Rust source
//! ```
//!
//! The generator lowers ALL modules into ONE shared `TypeCtx`, accumulates
//! every transparent `LoweredTypeBody` into a global body registry, and
//! emits the whole corpus in one pass:
//!
//! - `src/generated/<module>.rs` -- per-module signature builders + `lookup`.
//! - `src/generated/types.rs` -- `pub(super) fn register(ctx)` that calls
//!   `ctx.define_body` for every transparent local type in the corpus.
//! - `src/generated/mod.rs` -- generated module decls, `signature` dispatch,
//!   `build_signature`, and the public `register_stdlib_types` re-export.
//!
//! Adding a module to [`MODULES`] and rerunning is the fan-out mechanism.
//! The emitted code reconstructs each signature using nothing but the
//! public `erly-types` / `erly-symbols` constructor surface, so the
//! corpus stays free of a runtime dependency on the lowering pipeline.
//!
//! The generator is also the regression gate: `gen-types-stdlib` is
//! deterministic, so a regenerate-and-diff (CI or by inspection) catches
//! drift between the committed corpus and the pinned OTP.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use erly_beam::{DebugInfo, ParsedBeam};
use erly_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};
use erly_types::spec_lower::{LoweredSpec, LoweredTypeBody, lower_spec_db};
use erly_types::{AtomKind, IntBound, Type, TypeCtx, TypeKind};

fn xtask_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_probe(mut cmd: Command, stdin_lines: &[String]) -> Result<Vec<String>, String> {
    use std::io::Write as _;
    use std::process::Stdio;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("spawning probe: {e}"))?;
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "probe stdin not piped".to_string())?;
        for line in stdin_lines {
            writeln!(stdin, "{line}").map_err(|e| format!("writing to probe stdin: {e}"))?;
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for probe: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "probe exited non-zero: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("probe output not UTF-8: {e}"))?;
    let lines: Vec<String> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if lines.len() != stdin_lines.len() {
        return Err(format!(
            "expected {} probe output lines, got {}",
            stdin_lines.len(),
            lines.len()
        ));
    }
    Ok(lines)
}

/// Module set for the corpus. Each entry is an OTP module (stdlib, kernel, or
/// preloaded) whose exported `-spec`s become builder functions. Fan-out extends
/// this list.
///
/// Resolution is per-module via `code:which/1`, so both `stdlib` and `kernel`
/// modules are reachable. Preloaded modules (those that return `preloaded` from
/// `code:which`) are handled by resolving their `.beam` from the erts ebin
/// directly; see `module_beam_path`.
///
/// Sorted. Exclusions noted inline.
const MODULES: &[&str] = &[
    "application", // kernel
    "array",       // stdlib
    "base64",      // stdlib
    "binary",      // stdlib
    "calendar",    // stdlib
    "code",        // kernel
    "dict",        // stdlib
    "erl_anno",    // stdlib
    "erlang",      // erts (preloaded; ~343 -spec'd BIFs)
    "ets",         // stdlib
    "file",        // kernel
    "filename",    // stdlib
    "gb_sets",     // stdlib
    "gb_trees",    // stdlib
    "gen_event",   // stdlib
    "gen_server",  // stdlib
    "gen_statem",  // stdlib
    "inet",        // kernel
    "io",          // stdlib
    "io_lib",      // stdlib
    "lists",       // stdlib
    "logger",      // kernel
    "maps",        // stdlib
    "math",        // stdlib
    "orddict",     // stdlib
    "ordsets",     // stdlib
    "os",          // kernel
    "proc_lib",    // stdlib
    "proplists",   // stdlib
    "queue",       // stdlib
    "rand",        // stdlib
    "re",          // stdlib
    "sets",        // stdlib
    "string",      // stdlib
    "supervisor",  // stdlib
    "sys",         // stdlib
    "timer",       // stdlib
    "unicode",     // stdlib
];

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Generate the stdlib corpus: lower all modules in [`MODULES`] into one
/// shared `TypeCtx`, emit per-module files plus `types.rs` and `mod.rs`.
pub fn gen_types_stdlib() -> Result<(), String> {
    let out_dir = corpus_generated_dir();
    let otp = otp_provenance()?;
    let files = render_corpus(&otp)?;
    for (filename, content) in &files {
        let out_path = out_dir.join(filename);
        fs::write(&out_path, content)
            .map_err(|e| format!("writing {}: {e}", out_path.display()))?;
        eprintln!("gen-types-stdlib: {filename} -> {}", out_path.display());
    }
    Ok(())
}

/// Regression gate: re-render the whole corpus and byte-compare every file
/// against the committed versions. Fails pointing at `gen-types-stdlib` on
/// any drift. This is the corpus equivalent of `check-companion-beams`.
pub fn check_types_stdlib() -> Result<(), String> {
    let out_dir = corpus_generated_dir();
    let otp = otp_provenance()?;
    let files = render_corpus(&otp)?;
    for (filename, fresh) in &files {
        let committed_path = out_dir.join(filename);
        let committed = fs::read_to_string(&committed_path)
            .map_err(|e| format!("reading committed {}: {e}", committed_path.display()))?;
        if fresh != &committed {
            return Err(format!(
                "check-types-stdlib: {filename} differs from freshly generated \
                 output -- run `cargo xtask gen-types-stdlib` and commit the \
                 updated src/generated/{filename}"
            ));
        }
        eprintln!("check-types-stdlib: {filename} ok");
    }
    Ok(())
}

/// Reads the probe's `<module>\t<verdict>` rows. A module that failed to load
/// is an error of its own, never a spec gap; the returned strings describe
/// documented functions without a spec.
fn coverage_gaps(lines: &[String]) -> Result<Vec<String>, String> {
    let mut gaps: Vec<String> = Vec::new();
    for line in lines {
        let (module, verdict) = line
            .split_once('\t')
            .ok_or_else(|| format!("coverage probe line missing tab: {line:?}"))?;
        if let Some(reason) = verdict.strip_prefix("error:load:") {
            return Err(format!(
                "check-types-stdlib-coverage: module `{module}` could not be loaded: {reason}"
            ));
        }
        if verdict != "none" {
            gaps.push(format!("{module}: {verdict}"));
        } else {
            eprintln!("check-types-stdlib-coverage: {module} ok");
        }
    }
    Ok(gaps)
}

/// Path to the completeness-discriminator escript, relative to xtask.
const COVERAGE_PROBE_REL: &str = "oracles/types-stdlib/coverage_probe.erl";

/// Completeness gate: assert every *documented* function in the corpus
/// module set carries a `-spec` (so it has a signature builder). The corpus
/// claim is "complete within the declared domain"; the declared domain is
/// the documented standard-library surface. Spec-less exports are allowed
/// only when they are undocumented internals (`-doc false`) or the
/// compiler-injected `behaviour_info/1` -- both out-of-domain per the scope
/// doc. A documented spec-less export is a coverage gap and a hard failure.
///
/// This is the executable form of the discriminator that justifies the
/// crate's `ready` status, and a no-silent-drift guard: bumping the pinned
/// OTP to a release that documents a previously-internal (or new) spec-less
/// function trips it, forcing a deliberate coverage decision.
///
/// Runs the `coverage_probe.erl` escript against the pinned OTP, feeding it
/// [`MODULES`] on stdin (single source of truth -- no duplicate module list).
pub fn check_types_stdlib_coverage() -> Result<(), String> {
    let probe = xtask_dir().join(COVERAGE_PROBE_REL);
    let mut cmd = Command::new("mise");
    cmd.args(["x", "--", "escript"]).arg(&probe);

    let stdin_lines: Vec<String> = MODULES.iter().map(|m| m.to_string()).collect();
    let lines = run_probe(cmd, &stdin_lines)?;

    let gaps = coverage_gaps(&lines)?;

    if gaps.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "check-types-stdlib-coverage: documented function(s) without a \
             `.beam` -spec -- the corpus resolves these to `None` but a tool \
             builder expects a signature. Either OTP added/documented a \
             spec-less function (decide coverage deliberately) or the scope \
             doc's completeness claim is now false:\n  {}",
            gaps.join("\n  ")
        ))
    }
}

// ---------------------------------------------------------------------------
// Corpus rendering (shared ctx, whole-corpus pass)
// ---------------------------------------------------------------------------

/// Per-module lowering result.
struct ModuleData {
    entries: BTreeMap<(String, u8), String>,
    type_bodies: Vec<LoweredTypeBody>,
}

/// Lower all modules in [`MODULES`] into a single shared `TypeCtx`, collect
/// the transparent body registry, and render every file in
/// `src/generated/`. Returns `(relative_filename, formatted_content)` pairs.
fn render_corpus(otp: &str) -> Result<Vec<(String, String)>, String> {
    let ctx = TypeCtx::new();

    let mut module_data: Vec<(&str, ModuleData)> = Vec::with_capacity(MODULES.len());

    for &module in MODULES {
        let beam_path = module_beam_path(module)?;
        let bytes =
            fs::read(&beam_path).map_err(|e| format!("reading {}: {e}", beam_path.display()))?;
        let data = lower_module(module, &bytes, &ctx)?;
        module_data.push((module, data));
    }

    // Accumulate global transparent body registry (BTreeMap for sorted order).
    // Opaque bodies are excluded: D-OPAQUE-VIEW makes them nominal outside
    // their defining module -- they must not have define_body called.
    let mut body_registry: BTreeMap<TypeRef, &LoweredTypeBody> = BTreeMap::new();
    for (_, data) in &module_data {
        for tb in &data.type_bodies {
            if !tb.opaque {
                body_registry.insert(tb.type_ref.clone(), tb);
            }
        }
    }

    let mut files: Vec<(String, String)> = Vec::new();

    // Per-module files.
    for (module, data) in &module_data {
        let src = render_module_file(module, otp, &data.entries);
        let formatted = rustfmt(&src)?;
        files.push((format!("{module}.rs"), formatted));
    }

    // types.rs: the shared body registry.
    let types_src = render_types_file(otp, &body_registry, &ctx)?;
    let types_formatted = rustfmt(&types_src)?;
    files.push(("types.rs".to_string(), types_formatted));

    // mod.rs: generated dispatch + register_stdlib_types.
    let mod_src = render_mod_file(otp);
    let mod_formatted = rustfmt(&mod_src)?;
    files.push(("mod.rs".to_string(), mod_formatted));

    Ok(files)
}

/// Preloaded stubs whose declared result is narrower than the function they
/// forward to. OTP's preloaded `-spec` for each marks it "Shadowed by
/// erl_bif_types", whose type authority aliases it to another BIF (here
/// `erlang:append/2` is `erlang:'++'/2`, `erl_bif_types.erl`), so the callable
/// result is the alias's: an empty left list returns the tail unchanged, which
/// the stub's `maybe_improper_list()` excludes. Each row is
/// `(module, function, arity, alias function)`; the alias is in the same
/// module with the same arity, and the row's result is taken from its spec.
const RESULT_ALIASES: &[(&str, &str, u8, &str)] = &[("erlang", "append", 2, "++")];

/// Gives each [`RESULT_ALIASES`] function in `module` its alias's result.
fn apply_result_aliases(module: &str, specs: &mut BTreeMap<FunctionRef, LoweredSpec>) {
    for &(alias_module, name, arity, target) in RESULT_ALIASES {
        if alias_module != module {
            continue;
        }
        let key = |name: &str| {
            FunctionRef::new(
                ModuleRef::Erlang(Atom::known(module)),
                Atom::known(name),
                arity,
            )
        };
        let Some(target_ret) = specs
            .get(&key(target))
            .and_then(|spec| spec.clauses.first().map(|clause| clause.ret))
        else {
            continue;
        };
        if let Some(spec) = specs.get_mut(&key(name)) {
            for clause in &mut spec.clauses {
                clause.ret = target_ret;
            }
        }
    }
}

/// Drive the pipeline for one module: parse its `.beam`, lower its specs
/// into the shared `ctx` (registering bodies as a side effect), collect
/// transparent type bodies, and emit signature builder strings.
fn lower_module(module: &str, beam: &[u8], ctx: &TypeCtx) -> Result<ModuleData, String> {
    let parsed = ParsedBeam::parse(beam).map_err(|e| format!("parsing {module}.beam: {e:?}"))?;
    let dbgi = parsed
        .dbgi()
        .ok_or_else(|| format!("{module}.beam has no Dbgi chunk"))?
        .map_err(|e| format!("decoding {module}.beam Dbgi: {e:?}"))?;
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => {
            return Err(format!(
                "{module}.beam Dbgi is not erl_abstract_code: {other:?}"
            ));
        }
    };

    let ast = erly_syntax::erl_ast::parse_forms(abstract_code)
        .map_err(|e| format!("parse_forms {module}: {e:?}"))?;
    let module_atom = atom(module)?;
    let module_ref = ModuleRef::Erlang(module_atom);
    let spec_db = erly_syntax::spec::from_forms(module_ref, ast.forms)
        .map_err(|e| format!("from_forms {module}: {e:?}"))?;

    // Lower into the SHARED ctx (registers this module's bodies as a side
    // effect, so they are available to subsequent modules in the pass and
    // to emit_type when walking the shared ctx).
    let mut lowered = lower_spec_db(ctx, &spec_db);
    apply_result_aliases(module, &mut lowered.specs);

    // Collect (name, arity) -> emitted builder body, sorted for
    // deterministic output. Only this module's own specs (remote -spec
    // forms key under their explicit module and are skipped).
    let mut entries: BTreeMap<(String, u8), String> = BTreeMap::new();
    for (fref, spec) in &lowered.specs {
        let ModuleRef::Erlang(m) = fref.module() else {
            continue;
        };
        if m.as_str() != module {
            continue;
        }
        let name = fref.name().as_str().to_string();
        let arity = fref.arity();
        let body = emit_signature(ctx, spec)
            .map_err(|e| format!("emitting {module}:{name}/{arity}: {e}"))?;
        entries.insert((name, arity), body);
    }

    Ok(ModuleData {
        entries,
        type_bodies: lowered.type_bodies,
    })
}

// ---------------------------------------------------------------------------
// File renderers
// ---------------------------------------------------------------------------

/// Render the full `<module>.rs` source: header, `a()`/`tr()` helpers,
/// builder fns, and the `lookup` dispatch.
fn render_module_file(module: &str, otp: &str, entries: &BTreeMap<(String, u8), String>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "//! Generated `{module}` signature corpus.");
    let _ = writeln!(out, "//!");
    let _ = writeln!(
        out,
        "//! GENERATED by `cargo xtask gen-types-stdlib` against {otp}'s stdlib/kernel/preloaded corpus."
    );
    let _ = writeln!(
        out,
        "//! Do not edit by hand; regenerate. Functions absent here had no"
    );
    let _ = writeln!(out, "//! `-spec` in the `.beam` and resolve to `None`.");
    // Generated code: the import set is fixed per template but a given
    // module may not exercise every constructor (e.g. a module with no
    // map signatures never names MapShape). Silence the resulting unused-
    // import / lint noise rather than computing a per-module import set.
    // nonstandard_style covers erlang BIF operators whose Rust name starts
    // with two underscores (e.g. build__x21_2 for !/2).
    let _ = writeln!(out, "#![allow(unused_imports, unused, dead_code)]");
    let _ = writeln!(out, "#![allow(clippy::all, nonstandard_style)]");
    let _ = writeln!(out);
    let _ = writeln!(out, "use erly_symbols::Atom;");
    let _ = writeln!(
        out,
        "use erly_types::{{IntBound, IntRange, MapShape, TypeCtx}};"
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "use crate::signature::{{SigBuilder, SigClause, Signature}};"
    );
    let _ = writeln!(out);
    emit_atom_helper(&mut out);
    emit_typeref_helper(&mut out);

    // Builder fns.
    for ((name, arity), body) in entries {
        let fn_name = builder_fn_name(name, *arity);
        let _ = writeln!(
            out,
            "/// `{module}:{name}/{arity}` (generated from its OTP `-spec`)."
        );
        let _ = writeln!(out, "fn {fn_name}(ctx: &TypeCtx) -> Signature {{");
        out.push_str(body);
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
    }

    // Dispatch.
    let _ = writeln!(
        out,
        "/// Look up a `{module}` signature builder by name and arity."
    );
    let _ = writeln!(
        out,
        "pub(super) fn lookup(name: &str, arity: u32) -> Option<SigBuilder> {{"
    );
    if entries.is_empty() {
        let _ = writeln!(out, "    let _ = (name, arity);");
        let _ = writeln!(out, "    None");
    } else {
        let _ = writeln!(out, "    match (name, arity) {{");
        for (name, arity) in entries.keys() {
            let fn_name = builder_fn_name(name, *arity);
            let _ = writeln!(
                out,
                "        ({name:?}, {arity}) => Some({fn_name} as SigBuilder),"
            );
        }
        let _ = writeln!(out, "        _ => None,");
        let _ = writeln!(out, "    }}");
    }
    let _ = writeln!(out, "}}");

    out
}

/// Render `types.rs`: the shared body registry.
///
/// Emits `pub(super) fn register(ctx: &TypeCtx)` that calls
/// `ctx.define_body` for every transparent local type body across the whole
/// corpus, in sorted (BTreeMap) order. Opaque bodies are omitted:
/// D-OPAQUE-VIEW makes them nominal outside their defining module.
fn render_types_file(
    otp: &str,
    registry: &BTreeMap<TypeRef, &LoweredTypeBody>,
    ctx: &TypeCtx,
) -> Result<String, String> {
    let mut out = String::new();
    let _ = writeln!(out, "//! Shared transparent type-body registry.");
    let _ = writeln!(out, "//!");
    let _ = writeln!(
        out,
        "//! GENERATED by `cargo xtask gen-types-stdlib` against {otp}'s stdlib/kernel/preloaded corpus."
    );
    let _ = writeln!(out, "//! Do not edit by hand; regenerate.");
    let _ = writeln!(out, "//!");
    let _ = writeln!(
        out,
        "//! [`register`] registers every transparent local `-type` body across"
    );
    let _ = writeln!(
        out,
        "//! the corpus into a caller-supplied [`TypeCtx`], so that `user_type`"
    );
    let _ = writeln!(
        out,
        "//! references inside signature builders resolve rather than dangling."
    );
    let _ = writeln!(
        out,
        "//! Opaque types are deliberately excluded (D-OPAQUE-VIEW: nominal"
    );
    let _ = writeln!(out, "//! outside the defining module).");
    let _ = writeln!(out, "#![allow(unused_imports, unused, dead_code)]");
    let _ = writeln!(out, "#![allow(clippy::all)]");
    let _ = writeln!(out);
    let _ = writeln!(out, "use erly_symbols::Atom;");
    let _ = writeln!(
        out,
        "use erly_types::{{IntBound, IntRange, MapShape, TypeCtx}};"
    );
    let _ = writeln!(out);
    emit_atom_helper(&mut out);
    emit_typeref_helper(&mut out);

    let _ = writeln!(
        out,
        "/// Register every transparent stdlib type body into `ctx`."
    );
    let _ = writeln!(out, "///");
    let _ = writeln!(
        out,
        "/// Call this **once** per ctx before resolving stdlib signatures."
    );
    let _ = writeln!(
        out,
        "/// It is idempotent but O(corpus) -- do not call per lookup."
    );
    let _ = writeln!(out, "pub(super) fn register(ctx: &erly_types::TypeCtx) {{");

    for (type_ref, tb) in registry {
        let tr_expr = emit_type_ref(type_ref)?;
        let body_expr = emit_type(ctx, tb.body)?;
        let arity = tb.arity;
        let _ = writeln!(
            out,
            "    ctx.define_body(&{tr_expr}, {arity}, {body_expr});"
        );
    }

    let _ = writeln!(out, "}}");

    Ok(out)
}

/// Render `mod.rs`: generated module decls, dispatch, and the public
/// `register_stdlib_types` re-export.
fn render_mod_file(otp: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "//! Generated stdlib signature corpus.");
    let _ = writeln!(out, "//!");
    let _ = writeln!(
        out,
        "//! GENERATED by `cargo xtask gen-types-stdlib` against {otp}'s stdlib/kernel/preloaded corpus."
    );
    let _ = writeln!(
        out,
        "//! Do not edit by hand; regenerate. The regenerate-and-diff round-trip"
    );
    let _ = writeln!(
        out,
        "//! (`check-types-stdlib`) is the regression gate for the corpus."
    );
    let _ = writeln!(out, "//!");
    let _ = writeln!(
        out,
        "//! Coverage: the OTP stdlib + kernel surface ({n} modules: `{modules}`).",
        n = MODULES.len(),
        modules = MODULES.join("`, `")
    );
    let _ = writeln!(
        out,
        "//! Functions without a `-spec` in their `.beam` are absent from the"
    );
    let _ = writeln!(out, "//! corpus and resolve to `None`.");
    let _ = writeln!(out);
    let _ = writeln!(out, "use erly_symbols::Mfa;");
    let _ = writeln!(out, "use erly_types::TypeCtx;");
    let _ = writeln!(out);
    let _ = writeln!(out, "use crate::signature::{{SigBuilder, Signature}};");
    let _ = writeln!(out);
    // Module decls.
    for module in MODULES {
        let _ = writeln!(out, "mod {module};");
    }
    let _ = writeln!(out, "mod types;");
    let _ = writeln!(out);

    // signature()
    let _ = writeln!(out, "/// Look up the signature builder for an [`Mfa`].");
    let _ = writeln!(out, "///");
    let _ = writeln!(
        out,
        "/// Returns the generated `fn(&TypeCtx) -> Signature` for the function, or"
    );
    let _ = writeln!(
        out,
        "/// `None` if the function is outside the corpus's coverage or had no"
    );
    let _ = writeln!(
        out,
        "/// `-spec` in its `.beam`. The caller runs the builder against its own"
    );
    let _ = writeln!(out, "/// [`TypeCtx`] to materialise the signature there.");
    let _ = writeln!(out, "///");
    let _ = writeln!(
        out,
        "/// **Precondition:** call [`register_stdlib_types`] once on the ctx before"
    );
    let _ = writeln!(
        out,
        "/// resolving signatures. The builders assume transparent type bodies are"
    );
    let _ = writeln!(out, "/// already registered.");
    let _ = writeln!(out, "pub fn signature(mfa: &Mfa) -> Option<SigBuilder> {{");
    let _ = writeln!(out, "    let module = mfa.module.as_str();");
    let _ = writeln!(out, "    let name = mfa.function.as_str();");
    let _ = writeln!(out, "    let arity = mfa.arity;");
    let _ = writeln!(out, "    match module {{");
    for module in MODULES {
        let _ = writeln!(out, "        {module:?} => {module}::lookup(name, arity),");
    }
    let _ = writeln!(out, "        _ => None,");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    // build_signature()
    let _ = writeln!(
        out,
        "/// Convenience wrapper: look up and immediately build the signature into"
    );
    let _ = writeln!(out, "/// `ctx`. Returns `None` when [`signature`] does.");
    let _ = writeln!(out, "///");
    let _ = writeln!(
        out,
        "/// **Precondition:** call [`register_stdlib_types`] once on the ctx before"
    );
    let _ = writeln!(
        out,
        "/// resolving signatures. The builders assume transparent type bodies are"
    );
    let _ = writeln!(out, "/// already registered.");
    let _ = writeln!(
        out,
        "pub fn build_signature(ctx: &TypeCtx, mfa: &Mfa) -> Option<Signature> {{"
    );
    let _ = writeln!(out, "    signature(mfa).map(|build| build(ctx))");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    // register_stdlib_types()
    let _ = writeln!(
        out,
        "/// Register every transparent stdlib type body into `ctx`."
    );
    let _ = writeln!(out, "///");
    let _ = writeln!(
        out,
        "/// **Call once** per ctx before resolving stdlib signatures."
    );
    let _ = writeln!(
        out,
        "/// This is idempotent but O(corpus size); do not call per lookup."
    );
    let _ = writeln!(
        out,
        "/// Signature builders assume the registry is present."
    );
    let _ = writeln!(out, "pub fn register_stdlib_types(ctx: &TypeCtx) {{");
    let _ = writeln!(out, "    types::register(ctx)");
    let _ = writeln!(out, "}}");

    out
}

// ---------------------------------------------------------------------------
// Emitted file helpers
// ---------------------------------------------------------------------------

/// Write the `a()` atom helper into an output buffer.
fn emit_atom_helper(out: &mut String) {
    let _ = writeln!(out, "/// Build an atom from a static, known-good name.");
    let _ = writeln!(out, "fn a(name: &str) -> Atom {{");
    let _ = writeln!(out, "    Atom::known(name)");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
}

/// Write the `tr()` TypeRef helper into an output buffer.
fn emit_typeref_helper(out: &mut String) {
    let _ = writeln!(
        out,
        "/// Build a [`erly_symbols::TypeRef`] from static, known-good components."
    );
    let _ = writeln!(
        out,
        "fn tr(module: &str, name: &str, arity: u32) -> erly_symbols::TypeRef {{"
    );
    let _ = writeln!(out, "    erly_symbols::TypeRef::new(");
    let _ = writeln!(out, "        erly_symbols::ModuleRef::Erlang(a(module)),");
    let _ = writeln!(out, "        a(name),");
    let _ = writeln!(out, "        arity,");
    let _ = writeln!(out, "    )");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
}

// ---------------------------------------------------------------------------
// Type emission
// ---------------------------------------------------------------------------

/// Emit a `TypeRef` constructor expression: `tr("module", "name", ARITY)`.
/// Returns `Err` for non-Erlang module refs (Elixir/Gleam are out of scope
/// for the Erlang stdlib corpus; fail loud rather than approximate).
fn emit_type_ref(r: &TypeRef) -> Result<String, String> {
    match r.module() {
        ModuleRef::Erlang(m) => Ok(format!(
            "tr({:?}, {:?}, {})",
            m.as_str(),
            r.name().as_str(),
            r.arity()
        )),
        other => Err(format!(
            "emitter does not support non-Erlang TypeRef modules \
             (got {other:?}); out of scope for the Erlang stdlib corpus"
        )),
    }
}

/// Emit the body of a builder fn: build each clause's args + ret, then
/// assemble the `Signature`.
fn emit_signature(ctx: &TypeCtx, spec: &LoweredSpec) -> Result<String, String> {
    let mut body = String::new();
    let _ = writeln!(body, "    Signature {{");
    let _ = writeln!(body, "        clauses: vec![");
    for clause in &spec.clauses {
        let _ = writeln!(body, "            SigClause {{");
        let _ = write!(body, "                args: vec![");
        for (i, arg) in clause.args.iter().enumerate() {
            if i > 0 {
                body.push_str(", ");
            }
            body.push_str(&emit_type(ctx, *arg)?);
        }
        let _ = writeln!(body, "],");
        let _ = writeln!(
            body,
            "                ret: {},",
            emit_type(ctx, clause.ret)?
        );
        let _ = writeln!(body, "            }},");
    }
    let _ = writeln!(body, "        ],");
    let _ = writeln!(body, "    }}");
    Ok(body)
}

/// Recursively emit a `TypeCtx` constructor-call expression that
/// reconstructs `t` against `ctx`.
///
/// Walks `ctx.kind(t)` and matches every [`TypeKind`] / [`AtomKind`]
/// variant. Any variant that cannot be reconstructed returns an `Err`
/// an `Err` rather than emitting a lossy approximation (per the
/// no-fabrication discipline).
///
/// For `UserType` and `Opaque` nodes the emitter emits the reference
/// constructor (`ctx.user_type` / `ctx.opaque`) without recursing into the
/// body -- `ctx.kind` returns them as leaf variants, so the walk terminates
/// naturally even for recursive types.
fn emit_type(ctx: &TypeCtx, t: Type) -> Result<String, String> {
    Ok(match ctx.kind(t) {
        TypeKind::Any => "ctx.any()".to_string(),
        TypeKind::None => "ctx.none()".to_string(),
        TypeKind::Union(parts) => {
            // Unions are sets -- sort members for stable, canonical output.
            let mut members = parts
                .iter()
                .map(|&p| emit_type(ctx, p))
                .collect::<Result<Vec<_>, _>>()?;
            members.sort_unstable();
            format!("ctx.union(vec![{}])", members.join(", "))
        }
        TypeKind::Intersection(parts) => {
            // Intersections are sets -- sort members for stable, canonical output.
            let mut members = parts
                .iter()
                .map(|&p| emit_type(ctx, p))
                .collect::<Result<Vec<_>, _>>()?;
            members.sort_unstable();
            format!("ctx.intersection(vec![{}])", members.join(", "))
        }
        TypeKind::Negation(inner) => {
            format!("ctx.negation({})", emit_type(ctx, inner)?)
        }
        TypeKind::Atom(atom) => emit_atom(ctx, &atom)?,
    })
}

/// Emit a comma-separated list of type expressions.
fn emit_type_list(ctx: &TypeCtx, parts: &[Type]) -> Result<String, String> {
    let mut pieces = Vec::with_capacity(parts.len());
    for &p in parts {
        pieces.push(emit_type(ctx, p)?);
    }
    Ok(pieces.join(", "))
}

/// Emit a constructor call for an [`AtomKind`] leaf.
fn emit_atom(ctx: &TypeCtx, atom: &AtomKind) -> Result<String, String> {
    Ok(match atom {
        AtomKind::AtomLit(name) => format!("ctx.atom_lit(a({:?}))", name.as_str()),
        AtomKind::AtomAny => "ctx.atom_any()".to_string(),
        AtomKind::IntRange(r) => {
            format!(
                "ctx.int_range(IntRange {{ low: {}, high: {} }})",
                emit_bound(r.low),
                emit_bound(r.high)
            )
        }
        AtomKind::Float => "ctx.float()".to_string(),
        AtomKind::Bitstring { unit, base } => format!("ctx.bitstring({unit}, {base})"),
        AtomKind::Tuple(elems) => {
            format!("ctx.tuple(vec![{}])", emit_type_list(ctx, elems)?)
        }
        AtomKind::TupleAny => "ctx.tuple_any()".to_string(),
        AtomKind::EmptyList => "ctx.empty_list()".to_string(),
        AtomKind::Cons(h, t) => {
            format!("ctx.cons({}, {})", emit_type(ctx, *h)?, emit_type(ctx, *t)?)
        }
        AtomKind::ProperList(e) => format!("ctx.proper_list({})", emit_type(ctx, *e)?),
        // The raw recursive improper-list tail atom `mu X. term |
        // Cons(head, X)`. Emit via the raw constructor so the regenerated
        // node is byte-identical; the wrapping `improper_list` /
        // `maybe_improper_list` constructors would change the shape.
        AtomKind::ImproperList(il) => format!(
            "ctx.improper_list_tail({}, {})",
            emit_type(ctx, il.head())?,
            emit_type(ctx, il.term())?
        ),
        AtomKind::Map(shape) => emit_map(ctx, shape)?,
        AtomKind::Function(domain, range) => {
            format!(
                "ctx.function(vec![{}], {})",
                emit_type_list(ctx, domain)?,
                emit_type(ctx, *range)?
            )
        }
        AtomKind::FunctionAny => "ctx.function_any()".to_string(),
        AtomKind::FunctionAnyArity(range) => {
            format!("ctx.function_any_arity({})", emit_type(ctx, *range)?)
        }
        AtomKind::Pid => "ctx.pid()".to_string(),
        AtomKind::Port => "ctx.port()".to_string(),
        AtomKind::Reference => "ctx.reference()".to_string(),
        // A type-variable parameter that survived lowering (an unbound
        // `when`-constraint variable, or a polymorphic position). The
        // lattice models it as `ctx.param(idx)`; consumers substitute it
        // once concrete arguments are known. Faithfully reconstructible.
        AtomKind::Param(id) => format!("ctx.param({})", id.0),
        // Transparent user-type reference: emit the reference node. The body
        // is not inlined here -- it is registered separately via
        // `register_stdlib_types` in types.rs. The reference constructor
        // terminates naturally (ctx.kind returns UserType as a leaf).
        AtomKind::UserType(r, args) => {
            let tr_expr = emit_type_ref(r)?;
            let args_expr = emit_type_list(ctx, args)?;
            format!("ctx.user_type({tr_expr}, vec![{args_expr}])")
        }
        // Opaque reference: emit nominally, no body (D-OPAQUE-VIEW).
        // Outside the defining module an opaque is nominal; its body must
        // not be consulted. The emitter's opaque arm only fires for a
        // module's own local opaques (`erly_types::spec_lower` renders remote opaque
        // references as user_type). No define_body call is emitted.
        AtomKind::Opaque(r, args) => {
            let tr_expr = emit_type_ref(r)?;
            let args_expr = emit_type_list(ctx, args)?;
            format!("ctx.opaque({tr_expr}, vec![{args_expr}])")
        }
        // FloatLit has no ctx.float_lit constructor. The surveyed surface
        // does not produce it; if fan-out hits one, extend the emitter rather
        // than approximate. Fail loud.
        AtomKind::FloatLit(_) => {
            return Err("emitter does not yet support FloatLit (no \
                        ctx.float_lit constructor); extend the emitter"
                .to_string());
        }
    })
}

/// Emit a `MapShape` literal and wrap it in `ctx.map_with_shape`.
///
/// Map entries are unordered -- sort required and optional entry strings
/// for canonical, stable output across shared-ctx arena interning orders.
fn emit_map(ctx: &TypeCtx, shape: &erly_types::MapShape) -> Result<String, String> {
    let required = emit_pairs_sorted(ctx, &shape.required)?;
    let optional = emit_pairs_sorted(ctx, &shape.optional)?;
    let rest = match &shape.rest {
        None => "None".to_string(),
        Some((k, v)) => format!("Some(({}, {}))", emit_type(ctx, *k)?, emit_type(ctx, *v)?),
    };
    Ok(format!(
        "ctx.map_with_shape(MapShape {{ required: vec![{required}], \
         optional: vec![{optional}], rest: {rest} }})"
    ))
}

/// Emit a list of `(key, value)` type pairs sorted by their string form.
///
/// Used for map required/optional entries, which are semantically unordered.
/// Sorting keeps the emitted corpus stable across shared-ctx arena interning
/// orders (adding a module can change interning order and reshuffle entries).
fn emit_pairs_sorted(ctx: &TypeCtx, pairs: &[(Type, Type)]) -> Result<String, String> {
    let mut pieces = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        pieces.push(format!(
            "({}, {})",
            emit_type(ctx, *k)?,
            emit_type(ctx, *v)?
        ));
    }
    pieces.sort_unstable();
    Ok(pieces.join(", "))
}

/// Emit an `IntBound` literal.
fn emit_bound(bound: IntBound) -> String {
    match bound {
        IntBound::NegInf => "IntBound::NegInf".to_string(),
        IntBound::PosInf => "IntBound::PosInf".to_string(),
        IntBound::Value(n) => format!("IntBound::Value({n})"),
    }
}

// ---------------------------------------------------------------------------
// Identifier / naming helpers
// ---------------------------------------------------------------------------

/// A deterministic Rust identifier for a builder fn. Erlang names can
/// contain characters illegal in Rust identifiers (`is_list?` etc.), so
/// non-alphanumeric bytes are escaped to keep the identifier valid and
/// collision-free; arity disambiguates same-named functions.
fn builder_fn_name(name: &str, arity: u8) -> String {
    let mut s = String::from("build_");
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            s.push(ch);
        } else {
            let _ = write!(s, "_x{:02x}", ch as u32);
        }
    }
    let _ = write!(s, "_{arity}");
    s
}

// ---------------------------------------------------------------------------
// OTP toolchain helpers
// ---------------------------------------------------------------------------

/// Resolve the absolute `.beam` path for a named OTP module using
/// `code:which/1` on the mise-pinned `erl`.
///
/// `code:which/1` returns the path for any loaded module -- both `stdlib`
/// and `kernel` modules are reachable without knowing which OTP application
/// they belong to. Preloaded modules (e.g. `erlang`) return `preloaded` from
/// `code:which`; these are resolved from the erts ebin via
/// `code:lib_dir(erts)/ebin/<module>.beam`. `non_existing` is returned for
/// unknown modules and is treated as an error.
fn module_beam_path(module: &str) -> Result<PathBuf, String> {
    // Build the eval string. For preloaded modules, resolve the .beam from the
    // erts ebin. non_existing is an error. Outputs the path then halts 0, or
    // outputs a sentinel string then halts 1.
    let eval = format!(
        "case code:which({module}) of \
           preloaded -> \
             B = filename:join([code:lib_dir(erts), \"ebin\", \"{module}.beam\"]), \
             case filelib:is_file(B) of \
               true -> io:format(\"~s~n\", [B]), halt(0); \
               false -> io:format(\"~s~n\", [\"preloaded_no_beam\"]), halt(1) \
             end; \
           non_existing -> io:format(\"~s~n\", [\"non_existing\"]), halt(1); \
           Path -> io:format(\"~s~n\", [Path]), halt(0) \
         end."
    );

    let out = Command::new("mise")
        .args(["x", "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .map_err(|e| format!("spawning mise/erl to locate {module}.beam: {e}"))?;

    if !out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if stdout == "preloaded_no_beam" {
            format!("{module} is preloaded but no .beam found under erts ebin")
        } else if stdout == "non_existing" {
            format!("{module} is not known to OTP (non_existing from code:which)")
        } else {
            format!("erl exited non-zero: stdout={stdout:?} stderr={stderr:?}")
        };
        return Err(format!("module_beam_path({module}): {detail}"));
    }

    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        return Err(format!(
            "module_beam_path({module}): erl returned an empty path"
        ));
    }
    let p = PathBuf::from(&path);
    if !p.is_file() {
        return Err(format!(
            "module_beam_path({module}): resolved path {path:?} is not a file; \
             toolchain not reachable (run `mise install`?)"
        ));
    }
    Ok(p)
}

/// The committed `src/generated/` directory of the corpus crate.
fn corpus_generated_dir() -> PathBuf {
    xtask_dir().join("../erly-types-stdlib/src/generated")
}

/// `OTP-NN` release string for the corpus provenance comment.
fn otp_provenance() -> Result<String, String> {
    let out = Command::new("mise")
        .args([
            "x",
            "--",
            "erl",
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [erlang:system_info(otp_release)]), halt(0).",
        ])
        .output()
        .map_err(|e| format!("spawning mise/erl for otp_release: {e}"))?;
    if !out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "erl failed to report otp_release: stdout={stdout:?} stderr={stderr:?}"
        ));
    }
    Ok(format!(
        "OTP-{}",
        String::from_utf8_lossy(&out.stdout).trim()
    ))
}

/// Build an `Atom` from a static module name.
fn atom(name: &str) -> Result<Atom, String> {
    Atom::from_utf8(name.as_bytes()).map_err(|e| format!("invalid module atom {name:?}: {e:?}"))
}

/// Pipe `src` through `rustfmt` (stdin -> stdout) and return the
/// canonical formatting. Keeps the committed corpus stable against the
/// workspace `fmt --check` gate and the regenerate-and-diff round-trip.
fn rustfmt(src: &str) -> Result<String, String> {
    use std::io::Write as _;
    use std::process::Stdio;

    let mut child = Command::new("rustfmt")
        .args(["--edition", "2024", "--emit", "stdout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawning rustfmt: {e}"))?;

    child
        .stdin
        .take()
        .ok_or("rustfmt stdin unavailable")?
        .write_all(src.as_bytes())
        .map_err(|e| format!("writing to rustfmt stdin: {e}"))?;

    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting on rustfmt: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "rustfmt failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("rustfmt output not UTF-8: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_failures_are_not_reported_as_spec_gaps() {
        let rows = [
            "nosuchmod\terror:load:nofile".to_string(),
            "lists\tnone".to_string(),
        ];
        let err = coverage_gaps(&rows).expect_err("a load failure must fail the check");
        assert!(
            err.contains("`nosuchmod` could not be loaded: nofile"),
            "{err}"
        );
        let gaps = coverage_gaps(&["lists\tnone".to_string(), "m\tf/1".to_string()]).unwrap();
        assert_eq!(gaps, ["m: f/1"]);
    }

    /// The real probe answers a missing module and still reports the next one.
    #[test]
    fn probe_survives_a_missing_module() {
        let mut cmd = Command::new("mise");
        cmd.args(["x", "--", "escript"])
            .arg(xtask_dir().join(COVERAGE_PROBE_REL));
        let modules = ["nosuchmod".to_string(), "lists".to_string()];
        let rows = run_probe(cmd, &modules).expect("probe runs");
        assert_eq!(rows[0], "nosuchmod\terror:load:nofile");
        assert_eq!(rows[1], "lists\tnone");
    }
}
