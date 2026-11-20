//! `cargo xtask bif-gap-sweep` -- find native functions that pinned OTP
//! provides and the `dreamvm` runtime does not.
//!
//! ## What it does
//!
//! 1. Walks the pinned OTP installation's `lib/*/ebin/*.beam` files and reads
//!    each `ImpT` chunk. An import is a *candidate* when no `.beam` on disk
//!    exports it (the runtime must serve it natively) or when it targets
//!    `erlang`, whose `erlang.beam` exports are `nif_error(undefined)` stubs
//!    for the native BIFs. Every export of the modules in [`NATIVE_MODULES`]
//!    is a candidate too, so a native function that no OTP module happens to
//!    import is still covered.
//! 2. Calls every candidate once on the pinned OTP and once on `dreamvm`, in an
//!    isolated monitored process, with a fresh reference for every argument. A
//!    function that exists rejects a reference with `badarg` (or returns a
//!    value); one that does not exist raises `undef`, or `undefined` from the
//!    `erlang.beam` stub.
//! 3. Reports every candidate that exists on OTP but is missing on `dreamvm`.
//!    A missing `erlang` function, or one an OTP module imports, is a *gap*.
//!    A missing export of another stub module that no OTP module imports is
//!    private emulator plumbing, listed separately and not counted.
//!
//! The run is a live differential, not a read of a registry: the runtime serves
//! natives through link-time registrations, dispatch intercepts, and
//! instruction handlers, and no static table lists all three. Only whether the
//! function exists is compared here; the per-function differential tests own
//! behaviour.
//!
//! ## Result
//!
//! The count of *standard-OTP successes that fail on DREAM* is the number of
//! gaps. Keep it at zero: the command exits non-zero otherwise.
//!
//! ## Environment
//!
//! `DREAM_OTP_ROOT` selects the OTP root as in every other xtask command, and
//! `DREAMVM_BIN` names an already-built `dreamvm` binary; otherwise the command
//! builds `dreamvm-cli` and runs it from the workspace target directory.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dreamvm_test_toolchain::OtpInstallation;
use erly_beam_format::ParsedBeam;

use crate::bounded::{BoundedCommandError, run_command_bounded};
use crate::mfa_set::MfaSet;

/// Candidates probed per emulator start. A probe that takes the whole emulator
/// down only costs the rest of its chunk, which the driver resumes.
const CHUNK: usize = 150;

/// Wall-clock ceiling for one chunk: `CHUNK` probes at the 3 s per-probe
/// timeout cannot exceed it, and a hung emulator is killed rather than waited
/// on.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(600);

/// Candidates that must not be called with garbage arguments: they stop the
/// emulator or destroy state the remaining probes rely on. OTP and `dreamvm`
/// are both skipped, so the sweep reports them as untested rather than guessing.
const NOT_PROBED: &[(&str, &str)] = &[
    ("erlang", "halt"),
    ("erts_internal", "erase_persistent_terms"),
];

/// Modules whose `.beam` exports are stubs for functions the emulator
/// implements. Every export of these is probed, imported or not.
const NATIVE_MODULES: &[&str] = &[
    "atomics",
    "counters",
    "erl_tracer",
    "erlang",
    "erts_internal",
    "persistent_term",
    "prim_buffer",
    "prim_file",
    "prim_inet",
    "prim_net",
    "prim_socket",
    "zlib",
];

/// How a candidate behaved when called with reference arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    /// Returned, or raised something other than a missing function: the
    /// function exists.
    Present(String),
    /// `error:undef` from the function itself.
    Undef,
    /// `error:undefined`, the `nif_error(undefined)` stub body in `erlang.beam`.
    Stub,
    /// `error:undef` raised by a different function the candidate calls.
    NestedUndef(String),
    /// The emulator ended before the probe reported.
    EmulatorDied,
    /// Not called (see [`NOT_PROBED`]).
    Skipped,
}

impl Outcome {
    fn parse(token: &str) -> Self {
        match token {
            "undef" => Self::Undef,
            "stub" => Self::Stub,
            "skipped" => Self::Skipped,
            _ => match token.strip_prefix("nested:") {
                Some(mfa) => Self::NestedUndef(mfa.to_owned()),
                None => Self::Present(token.to_owned()),
            },
        }
    }

    /// The function is not served.
    fn is_missing(&self) -> bool {
        matches!(self, Self::Undef | Self::Stub | Self::NestedUndef(_))
    }
}

/// `(module, function, arity)` of an imported function.
type Mfa = (String, String, u32);

/// Callers of each candidate, by module name.
type Candidates = BTreeMap<Mfa, BTreeSet<String>>;

/// A candidate that exists on OTP and is missing on `dreamvm`.
#[derive(Debug, PartialEq, Eq)]
struct Gap {
    mfa: Mfa,
    otp: String,
    dream: Outcome,
    callers: BTreeSet<String>,
}

impl Gap {
    /// Standard OTP can reach the function: it is an `erlang` function, or
    /// some OTP module imports it. Anything else is emulator plumbing that
    /// only `erts_internal` and the `prim_*` modules' own callers touch.
    fn is_standard(&self) -> bool {
        self.mfa.0 == "erlang" || !self.callers.is_empty()
    }
}

/// Entry point for the `bif-gap-sweep` xtask subcommand.
pub fn cmd_bif_gap_sweep() -> Result<(), String> {
    let otp = OtpInstallation::discover().map_err(|error| error.to_string())?;
    let ebins = otp.ebin_dirs().map_err(|error| error.to_string())?;
    let (candidates, beam_count, import_count) = scan_candidates(&ebins);
    let mfas: Vec<&Mfa> = candidates.keys().collect();

    let escript = otp.executable("escript").map_err(|e| e.to_string())?;
    let dreamvm = dreamvm_binary()?;
    let scratch = tempfile::tempdir().map_err(|error| error.to_string())?;
    eprintln!(
        "bif-gap-sweep: probing {} candidates on OTP and on dreamvm",
        mfas.len()
    );
    let otp_outcomes = probe_all(&mfas, scratch.path(), "otp", |script| {
        let mut command = Command::new(&escript);
        command.arg(script);
        command
    })?;
    let dream_outcomes = probe_all(&mfas, scratch.path(), "dreamvm", |script| {
        let mut command = Command::new(&dreamvm);
        command
            .arg("escript")
            .arg(script)
            .env("DREAM_OTP_ROOT", otp.root())
            .env("RUST_LOG", "off");
        command
    })?;

    let (gaps, private): (Vec<Gap>, Vec<Gap>) =
        find_gaps(&candidates, &otp_outcomes, &dream_outcomes)
            .into_iter()
            .partition(Gap::is_standard);
    let report = render_report(
        otp.root(),
        beam_count,
        import_count,
        candidates.len(),
        &gaps,
        &private,
        &dream_outcomes,
    );
    print!("{report}");
    if gaps.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} standard-OTP success(es) fail on DREAM; see the report above",
            gaps.len()
        ))
    }
}

/// Reads every `.beam` under `ebins` and returns the native-function
/// candidates with their callers, plus the file and import counts.
fn scan_candidates(ebins: &[PathBuf]) -> (Candidates, usize, usize) {
    /// One `.beam`: its module name, exports, and imports.
    struct Beam {
        module: String,
        exports: Vec<(String, u32)>,
        imports: Vec<Mfa>,
    }

    let mut beams: Vec<Beam> = Vec::new();
    for ebin in ebins {
        let Ok(entries) = std::fs::read_dir(ebin) else {
            continue;
        };
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            if path.extension().and_then(|extension| extension.to_str()) != Some("beam") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(parsed) = ParsedBeam::parse(&bytes) else {
                continue;
            };
            beams.push(Beam {
                module: name.to_owned(),
                exports: parsed
                    .exports()
                    .unwrap_or_default()
                    .iter()
                    .map(|export| (export.name.as_str().to_owned(), export.arity))
                    .collect(),
                imports: parsed
                    .imports()
                    .unwrap_or_default()
                    .iter()
                    .map(|import| {
                        (
                            import.module.as_str().to_owned(),
                            import.name.as_str().to_owned(),
                            import.arity,
                        )
                    })
                    .collect(),
            });
        }
    }

    let mut exported = MfaSet::default();
    for beam in &beams {
        for (function, arity) in &beam.exports {
            exported.insert(beam.module.as_str(), function.as_str(), *arity);
        }
    }

    let mut candidates = Candidates::new();
    let mut import_count = 0;
    for beam in beams
        .iter()
        .filter(|beam| NATIVE_MODULES.contains(&beam.module.as_str()))
    {
        for (function, arity) in &beam.exports {
            if function != "module_info" {
                candidates
                    .entry((beam.module.clone(), function.clone(), *arity))
                    .or_default();
            }
        }
    }
    for beam in &beams {
        for (module, function, arity) in &beam.imports {
            import_count += 1;
            let served_by_a_beam =
                module != "erlang" && exported.contains(module, function, *arity);
            if *module == beam.module || served_by_a_beam {
                continue;
            }
            candidates
                .entry((module.clone(), function.clone(), *arity))
                .or_default()
                .insert(beam.module.clone());
        }
    }
    (candidates, beams.len(), import_count)
}

/// The `dreamvm` binary to probe: `DREAMVM_BIN`, or a fresh dev build.
fn dreamvm_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("DREAMVM_BIN") {
        return Ok(PathBuf::from(path));
    }
    let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(["build", "-p", "dreamvm-cli"])
        .status()
        .map_err(|error| format!("could not run cargo build: {error}"))?;
    if !status.success() {
        return Err("cargo build -p dreamvm-cli failed".to_owned());
    }
    let root = crate::workspace::workspace_root()?;
    Ok(crate::target_dir(&root).join("debug").join("dreamvm"))
}

/// Runs every candidate on one runtime, a chunk per emulator start, resuming
/// after any probe that takes the emulator down.
fn probe_all(
    mfas: &[&Mfa],
    scratch: &Path,
    label: &str,
    runtime: impl Fn(&Path) -> Command,
) -> Result<Vec<Outcome>, String> {
    let mut outcomes: Vec<Option<Outcome>> = vec![None; mfas.len()];
    let mut next = 0;
    while next < mfas.len() {
        let end = (next + CHUNK).min(mfas.len());
        let script = scratch.join(format!("{label}-{next}.escript"));
        std::fs::write(&script, probe_script(&mfas[next..end], next))
            .map_err(|error| format!("write {}: {error}", script.display()))?;
        let mut command = runtime(&script);
        command.stdin(std::process::Stdio::null());
        let stdout = match run_command_bounded(&mut command, CHUNK_TIMEOUT) {
            Ok(output) => String::from_utf8_lossy(&output.stdout).into_owned(),
            Err(error @ BoundedCommandError::Io(_)) => return Err(error.to_string()),
            Err(error) => error.captured_output(),
        };
        for (index, outcome) in parse_outcomes(&stdout) {
            if let Some(slot) = outcomes.get_mut(index) {
                *slot = Some(outcome);
            }
        }
        // Resume after the first probe of this chunk that never reported.
        match (next..end).find(|&index| outcomes[index].is_none()) {
            Some(died) => {
                outcomes[died] = Some(Outcome::EmulatorDied);
                next = died + 1;
            }
            None => next = end,
        }
    }
    Ok(outcomes
        .into_iter()
        .map(|outcome| outcome.expect("every candidate has an outcome"))
        .collect())
}

/// `Index=Token` lines from a probe run.
fn parse_outcomes(stdout: &str) -> Vec<(usize, Outcome)> {
    stdout
        .lines()
        .filter_map(|line| {
            let (index, token) = line.split_once('=')?;
            Some((index.parse().ok()?, Outcome::parse(token.trim())))
        })
        .collect()
}

/// Quotes `name` as an Erlang atom.
fn quote_atom(name: &str) -> String {
    format!("'{}'", name.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// The probe escript for `chunk`, whose first candidate has global index
/// `first`. Each probe prints `Index=Token`; see [`Outcome::parse`].
fn probe_script(chunk: &[&Mfa], first: usize) -> String {
    let mut list = String::new();
    for (offset, (module, function, arity)) in chunk.iter().map(|mfa| &**mfa).enumerate() {
        let skipped = NOT_PROBED.iter().any(|(m, f)| m == module && f == function);
        let _ = writeln!(
            list,
            "    {{{}, {}, {}, {}, {}}},",
            first + offset,
            quote_atom(module),
            quote_atom(function),
            arity,
            skipped
        );
    }
    format!(
        r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Probes = [
{list}    none],
    Ref = make_ref(),
    lists:foreach(
      fun(none) -> ok;
         ({{Index, M, F, A, Skip}}) ->
              io:format("~w=~s~n", [Index, probe(M, F, A, Skip, Ref)])
      end, Probes),
    halt(0).

probe(_, _, _, true, _) -> "skipped";
probe(M, F, A, false, Ref) ->
    Self = self(),
    Tag = make_ref(),
    {{Pid, Mon}} = spawn_monitor(fun() -> Self ! {{Tag, classify(M, F, A, Ref)}} end),
    receive
        {{Tag, Token}} -> erlang:demonitor(Mon, [flush]), Token;
        {{'DOWN', Mon, process, Pid, _}} -> "exit"
    after 3000 ->
        erlang:demonitor(Mon, [flush]), exit(Pid, kill), "timeout"
    end.

classify(M, F, A, Ref) ->
    try apply(M, F, lists:duplicate(A, Ref)) of
        _ -> "ok"
    catch
        error:undef:Stack -> undef_token(M, F, A, Stack);
        error:undefined -> "stub";
        Class:_ -> atom_to_list(Class)
    end.

undef_token(M, F, A, [{{M, F, Args, _}} | _]) when is_list(Args), length(Args) =:= A -> "undef";
undef_token(M, F, A, [{{M, F, A, _}} | _]) -> "undef";
undef_token(_, _, _, [{{M2, F2, A2, _}} | _]) ->
    Arity = case A2 of L when is_list(L) -> length(L); N -> N end,
    lists:flatten(io_lib:format("nested:~w:~w/~w", [M2, F2, Arity]));
undef_token(_, _, _, _) -> "undef".
"#
    )
}

/// Candidates present on OTP and missing on `dreamvm`.
fn find_gaps(candidates: &Candidates, otp: &[Outcome], dream: &[Outcome]) -> Vec<Gap> {
    let mut gaps = Vec::new();
    for (((mfa, callers), otp), dream) in candidates.iter().zip(otp).zip(dream) {
        let on_otp = match otp {
            Outcome::Present(how) => how.clone(),
            _ => continue,
        };
        if dream.is_missing() || *dream == Outcome::EmulatorDied {
            gaps.push(Gap {
                mfa: mfa.clone(),
                otp: on_otp,
                dream: dream.clone(),
                callers: callers.clone(),
            });
        }
    }
    gaps
}

fn render_report(
    otp_root: &Path,
    beam_count: usize,
    import_count: usize,
    candidate_count: usize,
    gaps: &[Gap],
    private: &[Gap],
    dream: &[Outcome],
) -> String {
    let mut by_module: BTreeMap<&str, Vec<&Gap>> = BTreeMap::new();
    for gap in gaps {
        by_module.entry(&gap.mfa.0).or_default().push(gap);
    }
    // The module whose functions the most distinct callers need comes first.
    let mut modules: Vec<(&str, Vec<&Gap>)> = by_module.into_iter().collect();
    modules.sort_by(|(a_name, a), (b_name, b)| {
        caller_count(b)
            .cmp(&caller_count(a))
            .then_with(|| a_name.cmp(b_name))
    });

    let mut out = String::new();
    let _ = writeln!(out, "# DREAM BIF gap sweep\n");
    let _ = writeln!(
        out,
        "OTP at `{}`: {beam_count} `.beam` files, {import_count} imports, \
         {candidate_count} native-function candidates probed on OTP and DREAM.\n",
        otp_root.display()
    );
    let _ = writeln!(out, "## Gaps grouped by called module\n");
    for (module, module_gaps) in &modules {
        let _ = writeln!(
            out,
            "### Module `{module}` ({} MFAs missing, needed by {} modules)\n",
            module_gaps.len(),
            caller_count(module_gaps)
        );
        for gap in module_gaps {
            let (_, function, arity) = &gap.mfa;
            let preview: Vec<&str> = gap.callers.iter().take(3).map(String::as_str).collect();
            let more = gap.callers.len().saturating_sub(preview.len());
            let used_by = if gap.callers.is_empty() {
                "no OTP module imports it".to_owned()
            } else {
                let suffix = if more > 0 {
                    format!(", +{more} more")
                } else {
                    String::new()
                };
                format!(
                    "{} callers: {}{suffix}",
                    gap.callers.len(),
                    preview.join(", ")
                )
            };
            let reason = match &gap.dream {
                Outcome::Undef => "undef".to_owned(),
                Outcome::Stub => "`erlang.beam` stub: error:undefined".to_owned(),
                Outcome::NestedUndef(inner) => format!("calls missing {inner}"),
                Outcome::EmulatorDied => "the emulator died on the probe".to_owned(),
                Outcome::Present(_) | Outcome::Skipped => unreachable!("not a gap"),
            };
            let _ = writeln!(
                out,
                "  - {module}:{function}/{arity}  (OTP: {}; DREAM: {reason}; {used_by})",
                gap.otp
            );
        }
        out.push('\n');
    }
    if !private.is_empty() {
        let _ = writeln!(
            out,
            "## Missing emulator plumbing (not counted)\n\n\
             Exports of the stub modules that no OTP module imports:\n"
        );
        for gap in private {
            let (module, function, arity) = &gap.mfa;
            let _ = writeln!(out, "  - {module}:{function}/{arity}");
        }
        out.push('\n');
    }
    let skipped = dream.iter().filter(|o| **o == Outcome::Skipped).count();
    let _ = writeln!(out, "## Summary\n");
    let _ = writeln!(
        out,
        "{} standard-OTP success(es) fail on DREAM across {} modules; \
         {} private stub export(s) are also missing; \
         {skipped} candidate(s) are never called (`NOT_PROBED`).",
        gaps.len(),
        modules.len(),
        private.len()
    );
    out
}

fn caller_count(gaps: &[&Gap]) -> usize {
    gaps.iter()
        .flat_map(|gap| gap.callers.iter())
        .collect::<BTreeSet<_>>()
        .len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mfa(module: &str, function: &str, arity: u32) -> Mfa {
        (module.to_owned(), function.to_owned(), arity)
    }

    #[test]
    fn outcome_tokens_round_trip() {
        assert_eq!(Outcome::parse("undef"), Outcome::Undef);
        assert_eq!(Outcome::parse("stub"), Outcome::Stub);
        assert_eq!(Outcome::parse("skipped"), Outcome::Skipped);
        assert_eq!(
            Outcome::parse("nested:erts_internal:foo/2"),
            Outcome::NestedUndef("erts_internal:foo/2".to_owned())
        );
        assert_eq!(Outcome::parse("ok"), Outcome::Present("ok".to_owned()));
        assert_eq!(
            Outcome::parse("error"),
            Outcome::Present("error".to_owned())
        );
        assert!(Outcome::Stub.is_missing());
        assert!(!Outcome::Present("ok".to_owned()).is_missing());
        assert!(!Outcome::Skipped.is_missing());
    }

    #[test]
    fn probe_output_lines_become_indexed_outcomes() {
        let parsed = parse_outcomes("noise\n3=undef\n4=ok\n5=nested:a:b/1\nx=y\n");
        assert_eq!(
            parsed,
            vec![
                (3, Outcome::Undef),
                (4, Outcome::Present("ok".to_owned())),
                (5, Outcome::NestedUndef("a:b/1".to_owned())),
            ]
        );
    }

    #[test]
    fn atoms_are_quoted_for_the_probe_script() {
        assert_eq!(quote_atom("erlang"), "'erlang'");
        assert_eq!(quote_atom("it's"), r"'it\'s'");
    }

    #[test]
    fn probe_script_skips_unsafe_candidates_and_keeps_global_indexes() {
        let halt = mfa("erlang", "halt", 1);
        let size = mfa("erlang", "byte_size", 1);
        let script = probe_script(&[&halt, &size], 40);
        assert!(script.contains("{40, 'erlang', 'halt', 1, true},"));
        assert!(script.contains("{41, 'erlang', 'byte_size', 1, false},"));
    }

    #[test]
    fn only_otp_successes_missing_on_dreamvm_are_gaps() {
        let candidates: Candidates = [
            (mfa("erlang", "present_both", 0), &["kernel"][..]),
            (
                mfa("erlang", "missing_on_dream", 1),
                &["kernel", "stdlib"][..],
            ),
            (mfa("wxe_util", "queue_cmd", 16), &["wx"][..]),
            (mfa("erlang", "dream_died", 2), &["kernel"][..]),
        ]
        .into_iter()
        .map(|(mfa, callers)| (mfa, callers.iter().map(|c| (*c).to_owned()).collect()))
        .collect();
        let ok = || Outcome::Present("badarg".to_owned());
        // Candidate order is the map's: erlang:dream_died, erlang:missing_on_dream,
        // erlang:present_both, wxe_util:queue_cmd.
        let otp = [ok(), ok(), ok(), Outcome::Undef];
        let dream = [Outcome::EmulatorDied, Outcome::Stub, ok(), Outcome::Undef];
        let gaps = find_gaps(&candidates, &otp, &dream);
        let names: Vec<&str> = gaps.iter().map(|gap| gap.mfa.1.as_str()).collect();
        assert_eq!(names, ["dream_died", "missing_on_dream"]);
        assert_eq!(gaps[1].callers.len(), 2);
    }

    #[test]
    fn report_counts_gaps_and_orders_modules_by_callers() {
        let gap = |module: &str, callers: &[&str]| Gap {
            mfa: mfa(module, "f", 1),
            otp: "badarg".to_owned(),
            dream: Outcome::Undef,
            callers: callers.iter().map(|c| (*c).to_owned()).collect(),
        };
        let gaps = [gap("few", &["a"]), gap("many", &["a", "b", "c"])];
        let report = render_report(
            Path::new("/otp"),
            10,
            20,
            5,
            &gaps,
            &[],
            &[Outcome::Skipped, Outcome::Undef],
        );
        assert!(report.find("`many`").unwrap() < report.find("`few`").unwrap());
        assert!(report.contains("2 standard-OTP success(es) fail on DREAM across 2 modules"));
        assert!(report.contains("1 candidate(s) are never called"));
    }

    #[test]
    fn only_importable_functions_count_as_gaps() {
        let gap = |module: &str, callers: &[&str]| Gap {
            mfa: mfa(module, "f", 1),
            otp: "ok".to_owned(),
            dream: Outcome::Undef,
            callers: callers.iter().map(|c| (*c).to_owned()).collect(),
        };
        assert!(
            gap("erlang", &[]).is_standard(),
            "every erlang export counts"
        );
        assert!(gap("erts_internal", &["kernel"]).is_standard());
        assert!(!gap("erts_internal", &[]).is_standard());
        assert!(!gap("prim_file", &[]).is_standard());
    }
}
