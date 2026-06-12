//! rebar3 live probe: exercises rebar3 startup on DREAM after v0.6 BIF landings.
//!
//! ## What this proves
//!
//! The original rebar3 investigation (`docs/process/rebar3-empirical-investigation.md`)
//! was static analysis against DREAM v0.5. Since then:
//!
//! - `file:consult/1` -- now intercepted as a Rust BIF (previously the first blocker).
//! - `file:open/2` returning a Pid (file_io_server) -- B3 landed.
//! - `init:get_plain_arguments/0`, `init:script_id/0`, `code:objfile_extension/0` -- all wired.
//! - `list_to_existing_atom/1`, `ensure_modules_loaded/1`, `file:copy/2,3` -- landed.
//! - `io:format/3` with prim_file fd -- landed.
//!
//! This probe exercises the concrete rebar3 escript startup path and captures
//! the first live failure, replacing the static-analysis predecessor.
//!
//! ## Probe design
//!
//! `rebar3_probe:run/1` mirrors `escript:start/1` but wraps every step in
//! try/catch and returns the failure as a tagged tuple instead of calling
//! `erlang:halt/1` (which would call `std::process::exit` and terminate the
//! test process). Steps:
//!
//!   1. `file:read_file(Rebar3Path)` -- read the rebar3 escript archive bytes.
//!   2. `file:read_file_info(Rebar3Path)` -- stat the file.
//!   3. `erl_prim_loader:set_primary_archive/4` -- register the Zip archive
//!      (the real gate for archive-type escripts).
//!   4. `code:add_pathsa/2` -- prepend rebar3 ebin dirs from the archive.
//!   5. `code:load_file(rebar3)` -- load rebar3 module from the archive.
//!
//! Each step returns a tagged result. The probe run captures the first step
//! that fails and prints it to stderr. Green-state is `{ok, rebar3_loaded}`.
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP. CI has it; local agents without
//! `mise` get a skip notice instead of a failure.
//!
//! ## Does NOT boot the full kernel
//!
//! Unlike `file_io_server_probe`, this probe does NOT boot the OTP kernel
//! (`file_server_2` via AC). `rebar3_probe:run/1` uses only:
//!
//! - `file:read_file/1` -- intercepted as a Rust BIF; no file_server_2 needed.
//! - `file:read_file_info/1` -- intercepted as a Rust BIF.
//! - `filename:absname/1` -- pure Erlang; autoloads from OTP code path.
//! - `erl_prim_loader:set_primary_archive/4` -- intercepted (or should be).
//!
//! This keeps the probe focused on the escript/archive path, not the kernel
//! boot path (covered by `file_io_server_probe`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(a.as_str()).expect("atom table cap")
    }
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile_probe(erlc: &Path, dir: &Path) {
    let src = dir.join("rebar3_probe.erl");
    std::fs::write(
        &src,
        r#"-module(rebar3_probe).
-export([run/1]).

%% Exercises rebar3 escript startup without calling erlang:halt/1.
%% Each step is wrapped in try/catch; failures are returned as tagged tuples.
%%
%% Steps (mirroring escript:start/1 + set_primary_archive):
%%   1. file:read_file/1        -- read the escript archive bytes
%%   2. file:read_file_info/1   -- stat the file
%%   3. erl_prim_loader:set_primary_archive/4 -- register the Zip archive
%%   4. code:add_pathsa/2       -- add rebar3 ebin dirs from the archive
%%   5. code:load_file(rebar3)  -- load rebar3 module from the archive
run(Rebar3Path) ->
    case (try file:read_file(Rebar3Path)
         catch C1:R1 -> {error, {step1_read_file, C1, R1}} end) of
        {ok, _Bin} -> step2(Rebar3Path);
        Err1 -> Err1
    end.

step2(Rebar3Path) ->
    case (try file:read_file_info(Rebar3Path)
         catch C2:R2 -> {error, {step2_read_file_info, C2, R2}} end) of
        {ok, _Info} -> step3(Rebar3Path);
        Err2 -> Err2
    end.

step3(Rebar3Path) ->
    R = try
        {ok, Bin3} = file:read_file(Rebar3Path),
        {ok, FileInfo3} = file:read_file_info(Rebar3Path),
        AbsFile3 = filename:absname(Rebar3Path),
        erl_prim_loader:set_primary_archive(AbsFile3, Bin3, FileInfo3, fun escript:parse_file/1)
    catch C3:R3 -> {error, {step3_set_primary_archive, C3, R3}} end,
    case R of
        {ok, Ebins3} -> step4(Rebar3Path, Ebins3);
        Other3 -> Other3
    end.

step4(Rebar3Path, Ebins) ->
    case (try
        AbsFile4 = filename:absname(Rebar3Path),
        Ebins2 = [filename:join([AbsFile4, E]) || E <- Ebins],
        ok = code:add_pathsa(Ebins2, cache),
        {ok, done}
    catch C4:R4 -> {error, {step4_add_pathsa, C4, R4}} end) of
        {ok, done} -> step5();
        Err4 -> Err4
    end.

step5() ->
    case (try code:load_file(rebar3)
         catch C5:R5 -> {error, {step5_load_file, C5, R5}} end) of
        {module, rebar3} -> {ok, rebar3_loaded};
        Err5 -> Err5
    end.
"#,
    )
    .expect("write rebar3_probe.erl");

    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&src)
        .status()
        .expect("spawn erlc");
    assert!(
        status.success(),
        "erlc compilation of rebar3_probe.erl failed"
    );
}

/// Build a charlist term (list of integer codepoints) from a Rust string.
/// Used to pass the rebar3 path to the Erlang probe.
fn charlist_from_str(s: &str) -> Term {
    let mut acc = Term::nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

/// Drive the scheduler until `entry` exits. Returns the exit value on normal
/// exit or the exception description on failure.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 10 {
                    return Err(format!(
                        "scheduler drained {consecutive_drains} times consecutively: \
                         all processes parked, probe not done (deadlock)"
                    ));
                }
            }
            _ => {
                consecutive_drains = 0;
            }
        }
    }
    Err("probe did not complete within 2_000_000 scheduler slots".into())
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// rebar3 live probe: exercises escript archive startup path on DREAM.
///
/// Uses the rebar3 escript at `~/.local/bin/rebar3` (or wherever rebar3 lives
/// on disk). The probe runs in a minimal Scheduler (no kernel boot) using only
/// BIFs that are Rust-intercepted:
///
/// - `file:read_file/1` -- intercepted (B1)
/// - `file:read_file_info/1` -- intercepted
/// - `erl_prim_loader:set_primary_archive/4` -- NOT yet intercepted (expected blocker)
///
/// Green-state contract: the probe returns `{ok, rebar3_loaded}`.
/// Current expected outcome: `{error, {step3_set_primary_archive, ...}}` because
/// `erl_prim_loader:set_primary_archive/4` is not wired in DREAM.
///
/// The probe deliberately does NOT boot the OTP kernel (no file_server_2).
/// That keeps the escript/archive path isolated from the kernel-boot path.
///
/// Run with:
///
///   cargo test -p dreamvm --test rebar3_probe -- --nocapture
#[test]
fn rebar3_escript_startup_probe() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "SKIP: mise OTP 29.0.1 not installed. Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }

    // Find rebar3. Try the mise-installed location first, then PATH.
    let rebar3_path: PathBuf = {
        // The mise-installed path (from elixir toolchain or standalone)
        let candidates = [
            // Commonly installed alongside Elixir
            std::env::var("HOME").ok().map(|h| {
                PathBuf::from(&h)
                    .join(".local/share/mise/installs/elixir/1.19.4-otp-28/.mix/elixir/1-19-otp-28/rebar3")
            }),
            // Standard mise bin path
            std::env::var("HOME").ok().map(|h| {
                PathBuf::from(&h).join(".local/bin/rebar3")
            }),
        ];
        let mut found: Option<PathBuf> = None;
        for c in candidates.into_iter().flatten() {
            if c.is_file() {
                found = Some(c);
                break;
            }
        }
        // Fall back to PATH lookup
        found.unwrap_or_else(|| which_rebar3().unwrap_or_else(|| PathBuf::from("rebar3")))
    };

    if !rebar3_path.is_file() {
        eprintln!(
            "SKIP: rebar3 not found (tried {:?}). Install rebar3 to run this probe.",
            rebar3_path
        );
        return;
    }

    eprintln!("rebar3_probe: rebar3 = {}", rebar3_path.display());

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "OTP ebin dirs must be present");

    // Compile the probe module into a temp dir.
    let dir = unique_tmpdir("rebar3-probe");
    compile_probe(&erlc, &dir);

    // Build the scheduler with the OTP code path.
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // Add the temp dir so our compiled probe module autoloads.
    sched.code_path_mut().add_pathz(dir.clone());

    // Load the probe module.
    let beam_bytes = std::fs::read(dir.join("rebar3_probe.beam")).expect("read rebar3_probe.beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse rebar3_probe.beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower rebar3_probe module");
    sched.register_module(Arc::new(module.clone()));

    // Build the rebar3 path as an Erlang charlist argument.
    let rebar3_charlist = charlist_from_str(&rebar3_path.to_string_lossy());

    // Spawn the probe process: rebar3_probe:run(Rebar3Path).
    let run_atom = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_atom,
            args: vec![rebar3_charlist],
        },
        SpawnOpts::default(),
    );

    // Drive until the probe exits.
    let result = drive_to_exit(&mut sched, &entry)
        .expect("rebar3_probe:run/1 must exit normally (failures are wrapped as tagged tuples)");

    // Report the outcome.
    eprintln!("rebar3_probe: result = {:?}", result);

    // Decode the result term for a human-readable report.
    let outcome_str = term_to_string(&result).unwrap_or_else(|| format!("{result:?}"));
    eprintln!("rebar3_probe: decoded = {outcome_str}");

    // The probe is an empirical instrument: we don't assert green-state here.
    // Instead we report the first failure and document it in the investigation.
    //
    // Expected current outcome: {error, {step3_set_primary_archive, error, undef}}
    // because erl_prim_loader:set_primary_archive/4 is not wired in DREAM.
    //
    // When the probe advances past step 3 (set_primary_archive wired),
    // the next blocker will surface here. Update the investigation doc when
    // that happens.
    match result.view() {
        ReprView::Tuple(elems)
            if elems.len() == 2
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok") =>
        {
            eprintln!("rebar3_probe: ADVANCED to green state: {outcome_str}");
            // Green state: rebar3_loaded. Update the investigation doc.
        }
        _ => {
            eprintln!("rebar3_probe: current blocker: {outcome_str}");
            // This is the expected outcome while rebar3 is not fully supported.
            // The probe is NOT a failing test -- it documents the current state.
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn which_rebar3() -> Option<PathBuf> {
    // Walk PATH looking for a rebar3 binary.
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("rebar3");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Decode an Erlang term to a readable Erlang-like string for the probe report.
fn term_to_string(t: &Term) -> Option<String> {
    Some(format_term(t))
}

fn format_term(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        ReprView::Int(n) => n.to_string(),
        ReprView::Nil => "[]".to_owned(),
        ReprView::Tuple(elems) => {
            let inner: Vec<String> = elems.iter().map(format_term).collect();
            format!("{{{}}}", inner.join(", "))
        }
        ReprView::Cons(pair_h, pair_t) => {
            // Check if this is a charlist (all integers in printable ASCII range).
            let mut chars: Vec<char> = Vec::new();
            let mut cur: &Term = t;
            let mut is_charlist = true;
            loop {
                match cur.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(h, tail) => {
                        if let ReprView::Int(n) = h.view() {
                            if (32..=126).contains(&n) {
                                chars.push(char::from_u32(n as u32).unwrap_or('?'));
                                cur = tail;
                            } else {
                                is_charlist = false;
                                break;
                            }
                        } else {
                            is_charlist = false;
                            break;
                        }
                    }
                    _ => {
                        is_charlist = false;
                        break;
                    }
                }
            }
            if is_charlist && !chars.is_empty() {
                return format!("\"{}\"", chars.iter().collect::<String>());
            }
            // Otherwise format as a list.
            let (h, tl) = (pair_h, pair_t);
            format!("[{} | {}]", format_term(h), format_term(tl))
        }
        _ => format!("{t:?}"),
    }
}
