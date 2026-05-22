//! Generator for the `rizer-types-stdlib` corpus.
//!
//! Runs the full spec-lowering pipeline in-process against the
//! `mise.toml`-pinned OTP `stdlib` and emits committed Rust builder
//! source under `crates/rizer-types-stdlib/src/generated/`:
//!
//! ```text
//! .beam bytes
//!   -> rizer_beam_format::ParsedBeam (Dbgi -> DebugInfo::Erlang)
//!   -> rizer_erl_ast::parse_forms (abstract code -> Module)
//!   -> rizer_spec::from_forms (forms -> SpecDb)
//!   -> rizer_spec_lower::lower_spec_db (SpecDb -> LoweredSpecs in a TypeCtx)
//!   -> walk each lowered Type via TypeCtx::kind, emit TypeCtx constructor
//!      calls as Rust source
//! ```
//!
//! Pilot module set: `lists`, `maps`. Adding a module to [`MODULES`] and
//! rerunning is the fan-out mechanism. The emitted code reconstructs each
//! signature using nothing but the public `rizer-types` / `rizer-symbols`
//! constructor surface, so the corpus stays free of a runtime dependency
//! on the lowering pipeline.
//!
//! The generator is also the regression gate: `gen-types-stdlib` is
//! deterministic, so a regenerate-and-diff (CI or by inspection) catches
//! drift between the committed corpus and the pinned OTP.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use rizer_beam_format::{DebugInfo, ParsedBeam};
use rizer_spec_lower::lower_spec_db;
use rizer_symbols::{Atom, ModuleRef};
use rizer_types::{AtomKind, IntBound, Type, TypeCtx, TypeKind};

use super::shared::xtask_dir;

/// Pilot module set. Each entry is a stdlib module whose exported
/// `-spec`s become builder functions. Fan-out extends this list.
const MODULES: &[&str] = &["lists", "maps"];

/// Generate the stdlib corpus: for each module in [`MODULES`], read its
/// `.beam`, lower its specs, and write `src/generated/<module>.rs`.
pub fn gen_types_stdlib() -> Result<(), String> {
    let out_dir = corpus_generated_dir();
    for module in MODULES {
        let formatted = render_one(module)?;
        let out_path = out_dir.join(format!("{module}.rs"));
        fs::write(&out_path, formatted)
            .map_err(|e| format!("writing {}: {e}", out_path.display()))?;
        eprintln!("gen-types-stdlib: {module} -> {}", out_path.display());
    }
    Ok(())
}

/// Regression gate: re-render every module and byte-compare against the
/// committed corpus. Fails if any differs, pointing at
/// `gen-types-stdlib`. This is the corpus's equivalent of
/// `check-companion-beams` -- the generator is deterministic, so a drift
/// between committed source and the pinned OTP surfaces here.
pub fn check_types_stdlib() -> Result<(), String> {
    let out_dir = corpus_generated_dir();
    for module in MODULES {
        let fresh = render_one(module)?;
        let committed_path = out_dir.join(format!("{module}.rs"));
        let committed = fs::read_to_string(&committed_path)
            .map_err(|e| format!("reading committed {}: {e}", committed_path.display()))?;
        if fresh != committed {
            return Err(format!(
                "check-types-stdlib: {module} corpus differs from freshly \
                 generated output -- run `cargo xtask gen-types-stdlib` and \
                 commit the updated src/generated/{module}.rs"
            ));
        }
        eprintln!("check-types-stdlib: {module} ok");
    }
    Ok(())
}

/// Render one module's corpus source: read its `.beam`, drive the
/// pipeline, and run the result through rustfmt so it is fmt-clean and
/// stable across runs. Shared by `gen` (writes it) and `check`
/// (compares it).
fn render_one(module: &str) -> Result<String, String> {
    let ebin = stdlib_ebin_dir()?;
    let otp = otp_provenance()?;
    let beam_path = ebin.join(format!("{module}.beam"));
    let bytes =
        fs::read(&beam_path).map_err(|e| format!("reading {}: {e}", beam_path.display()))?;
    let module_src = generate_module(module, &bytes, &otp)?;
    rustfmt(&module_src)
}

/// Resolve the pinned OTP `stdlib`'s `ebin` directory by asking the
/// mise-pinned `erl` itself (`code:lib_dir(stdlib, ebin)`). This mirrors
/// how the companion-beams target reaches the pinned toolchain via
/// `mise`, but resolves the runtime library path rather than compiling.
fn stdlib_ebin_dir() -> Result<PathBuf, String> {
    let out = Command::new("mise")
        .args([
            "x",
            "--",
            "erl",
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [code:lib_dir(stdlib, ebin)]), halt(0).",
        ])
        .output()
        .map_err(|e| format!("spawning mise/erl to locate stdlib ebin: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "erl failed to resolve stdlib ebin (is the mise-pinned OTP installed? \
             run `mise install`): {}",
            stderr.trim()
        ));
    }

    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        return Err("erl returned an empty stdlib ebin path".to_string());
    }
    let dir = PathBuf::from(&path);
    if !dir.is_dir() {
        return Err(format!(
            "resolved stdlib ebin {path:?} is not a directory; toolchain not reachable"
        ));
    }
    Ok(dir)
}

/// The committed `src/generated/` directory of the corpus crate.
fn corpus_generated_dir() -> PathBuf {
    xtask_dir().join("../rizer-types-stdlib/src/generated")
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
        return Err("erl failed to report otp_release".to_string());
    }
    Ok(format!(
        "OTP-{}",
        String::from_utf8_lossy(&out.stdout).trim()
    ))
}

/// Drive the pipeline for one module and render its `<module>.rs`.
fn generate_module(module: &str, beam: &[u8], otp: &str) -> Result<String, String> {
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

    let ast = rizer_erl_ast::parse_forms(abstract_code)
        .map_err(|e| format!("parse_forms {module}: {e:?}"))?;
    let module_atom = atom(module)?;
    let module_ref = ModuleRef::Erlang(module_atom);
    let spec_db = rizer_spec::from_forms(module_ref, &ast.forms)
        .map_err(|e| format!("from_forms {module}: {e:?}"))?;

    let ctx = TypeCtx::new();
    let lowered = lower_spec_db(&ctx, &spec_db);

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
        let body = emit_signature(&ctx, spec)
            .map_err(|e| format!("emitting {module}:{name}/{arity}: {e}"))?;
        entries.insert((name, arity), body);
    }

    Ok(render_module_file(module, otp, &entries))
}

/// Render the full `<module>.rs` source: header, builder fns, and the
/// `lookup` dispatch.
fn render_module_file(module: &str, otp: &str, entries: &BTreeMap<(String, u8), String>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "//! Generated `{module}` signature corpus.");
    let _ = writeln!(out, "//!");
    let _ = writeln!(
        out,
        "//! GENERATED by `cargo xtask gen-types-stdlib` against {otp}'s `stdlib`."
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
    let _ = writeln!(out, "#![allow(unused_imports)]");
    let _ = writeln!(out, "#![allow(clippy::all)]");
    let _ = writeln!(out);
    let _ = writeln!(out, "use rizer_symbols::Atom;");
    let _ = writeln!(
        out,
        "use rizer_types::{{IntBound, IntRange, MapShape, TypeCtx}};"
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "use crate::signature::{{SigBuilder, SigClause, Signature}};"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "/// Build an atom from a static, known-good name.");
    let _ = writeln!(out, "fn a(name: &str) -> Atom {{");
    let _ = writeln!(
        out,
        "    Atom::from_utf8(name.as_bytes()).expect(\"generated atom within length cap\")"
    );
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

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

/// Emit the body of a builder fn: build each clause's args + ret, then
/// assemble the `Signature`.
fn emit_signature(ctx: &TypeCtx, spec: &rizer_spec_lower::LoweredSpec) -> Result<String, String> {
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
/// variant. Any variant that cannot be reconstructed faithfully returns
/// an `Err` rather than emitting a lossy approximation (per the
/// no-fabrication discipline). The pilot's module set never produces the
/// currently-unsupported variants; if fan-out hits one, the generator
/// stops with a precise message rather than silently widening.
fn emit_type(ctx: &TypeCtx, t: Type) -> Result<String, String> {
    Ok(match ctx.kind(t) {
        TypeKind::Any => "ctx.any()".to_string(),
        TypeKind::None => "ctx.none()".to_string(),
        TypeKind::Union(parts) => {
            let inner = emit_type_list(ctx, &parts)?;
            format!("ctx.union(vec![{inner}])")
        }
        TypeKind::Intersection(parts) => {
            let inner = emit_type_list(ctx, &parts)?;
            format!("ctx.intersection(vec![{inner}])")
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
        AtomKind::Map(shape) => emit_map(ctx, shape)?,
        AtomKind::Function(domain, range) => {
            format!(
                "ctx.function(vec![{}], {})",
                emit_type_list(ctx, domain)?,
                emit_type(ctx, *range)?
            )
        }
        AtomKind::FunctionAny => "ctx.function_any()".to_string(),
        AtomKind::Pid => "ctx.pid()".to_string(),
        AtomKind::Port => "ctx.port()".to_string(),
        AtomKind::Reference => "ctx.reference()".to_string(),
        // A type-variable parameter that survived lowering (an unbound
        // `when`-constraint variable, or a polymorphic position). The
        // lattice models it as `ctx.param(idx)`; consumers substitute it
        // once concrete arguments are known. Faithfully reconstructible.
        AtomKind::Param(id) => format!("ctx.param({})", id.0),
        // FloatLit, UserType, and Opaque are not reconstructible through
        // the simple constructor surface emitted here (FloatLit has no
        // `ctx.float_lit`; UserType/Opaque need TypeRef literals and a
        // module-identity story). The pilot's module set does not produce
        // them; fan-out that hits one must extend the emitter rather than
        // approximate. Fail loud.
        AtomKind::FloatLit(_) => {
            return Err("emitter does not yet support FloatLit (no \
                        ctx.float_lit constructor); extend the emitter"
                .to_string());
        }
        AtomKind::UserType(_, _) => {
            return Err("emitter does not yet support UserType references; \
                        extend the emitter to reconstruct the TypeRef"
                .to_string());
        }
        AtomKind::Opaque(_, _) => {
            return Err("emitter does not yet support Opaque references; \
                        extend the emitter to reconstruct the TypeRef"
                .to_string());
        }
    })
}

/// Emit a `MapShape` literal and wrap it in `ctx.map_with_shape`.
fn emit_map(ctx: &TypeCtx, shape: &rizer_types::MapShape) -> Result<String, String> {
    let required = emit_pairs(ctx, &shape.required)?;
    let optional = emit_pairs(ctx, &shape.optional)?;
    let rest = match &shape.rest {
        None => "None".to_string(),
        Some((k, v)) => format!("Some(({}, {}))", emit_type(ctx, *k)?, emit_type(ctx, *v)?),
    };
    Ok(format!(
        "ctx.map_with_shape(MapShape {{ required: vec![{required}], \
         optional: vec![{optional}], rest: {rest} }})"
    ))
}

/// Emit a list of `(key, value)` type pairs.
fn emit_pairs(ctx: &TypeCtx, pairs: &[(Type, Type)]) -> Result<String, String> {
    let mut pieces = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        pieces.push(format!(
            "({}, {})",
            emit_type(ctx, *k)?,
            emit_type(ctx, *v)?
        ));
    }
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
