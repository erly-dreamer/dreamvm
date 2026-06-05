//! v0.5 Phase 4 diagnostic: drive `re:run/3` and `Elixir.Regex.split` through
//! DREAM directly, capturing the Term shapes returned at each step. The
//! Phase 4 *Now* item -- `Logger.Formatter:compile/1` -- crashes inside a
//! list comprehension over `Regex.split(...)`. Real Elixir at the same input
//! returns a clean `[binary]` list; DREAM lands in `Enum.drop/2`
//! function_clause. This probe captures the intermediate shapes so the
//! divergence is named.
//!
//! `#[ignore]`d so `just preflight` stays green while the Phase 4 loop
//! iterates.

#![cfg(test)]

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_sched::{BootExecutor, Scheduler};
use erly_symbols::Atom;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn mise_elixir_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/elixir/1.20.0-rc.6-otp-29");
    root.is_dir().then_some(root)
}

fn collect_ebins(root: &Path) -> Vec<PathBuf> {
    let lib = root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// Apply `Module:Function(Args)` through the boot executor, returning the
/// raw exit reason from the boot driver (a Term encoded back through ETF
/// in `BootExecError::ApplyFailed`).
#[test]
#[ignore = "Phase 4 Logger.Formatter divergence diagnostic"]
fn phase4_regex_split_diag() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(elixir_root) = mise_elixir_root() else {
        eprintln!("skipping: mise Elixir 1.19.4-otp-28 not installed");
        return;
    };

    let mut ebins = collect_ebins(&otp_root);
    ebins.extend(collect_ebins(&elixir_root));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for e in &ebins {
        sched.code_path_mut().add_pathz(e.clone());
    }

    // Step 1: re:compile + re:run directly. Should return
    //   {match, [[{1,0},{6,0}], [{7,0},{16,0}], ...]}
    // matching OTP exactly.
    println!("\n=== Step 1: re:compile + re:run direct ===");
    let pattern = erly_etf::Term::Binary(b"(?<head>)\\$[a-z]+(?<tail>)".to_vec());
    let subject = erly_etf::Term::Binary(b"\n$time $metadata[$level] $message\n".to_vec());

    // We can't easily script `re:compile` + capture MP + `re:run` as separate
    // boot instructions (the BootScript is linear). Instead invoke a thin
    // helper module... or use the apply chain to call `re:run/3` with a raw
    // string pattern (run_inner compiles on the fly when re isn't a resource).
    let script = BootScript {
        name: "diag".into(),
        version: "1".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("re"),
            function: atom("run"),
            args: vec![
                subject.clone(),
                pattern.clone(),
                erly_etf::Term::Tuple(vec![
                    // [global, {capture, [head, tail]}]
                    // ETF for a list... no, Apply args are individual args,
                    // and the third arg should be the options list. Need
                    // to build a Cons-style list term.
                ]),
            ],
        })],
    };
    // Drop this approach -- BootScript ApplyEntry args are individual function
    // args, and `re:run/3` needs `[..., ..., OptionsList]`. Building an ETF
    // list (Cons cells) by hand is brittle. Instead skip this step in the
    // diag and rely on the trace output of the phase4 probe.
    let _ = script;

    // Step 2: minimal repro of `Logger.Formatter:compile/1`'s shape. Compile
    // an Erlang module that does `re:run(...)` with named captures and
    // returns the result, then apply it and observe the BootExecutor's exit
    // reason (which carries the result term verbatim on apply success).
    //
    // Compile a tiny BEAM file as a test fixture. Since we can't compile at
    // test time (no erlc dependency in the runner), this diag is staged --
    // run `erlc /tmp/diag_split.erl -o /tmp/` once before the test, then
    // the test loads the .beam from /tmp.
    let diag_path = Path::new("/tmp/diag_split.beam");
    if !diag_path.exists() {
        eprintln!(
            "skipping step 2: /tmp/diag_split.beam not present. Build the \
             fixture from `diag_split.erl` with the pinned OTP's erlc."
        );
        return;
    }
    sched.code_path_mut().add_pathz(PathBuf::from("/tmp"));

    let script = BootScript {
        name: "diag-step2".into(),
        version: "1".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("diag_split"),
            function: atom("go"),
            args: vec![],
        })],
    };

    println!("\n=== Step 2: diag_split:go() apply ===");
    let outcome = BootExecutor::new(&mut sched).run(&script);
    println!("BootExecutor result: {:?}", outcome);

    // Step 3: drive Elixir.Regex.split through a synthesised %Regex{}
    // struct + check the shape returned.
    let diag2_path = Path::new("/tmp/diag_split2.beam");
    if !diag2_path.exists() {
        eprintln!("skipping step 3: /tmp/diag_split2.beam not present.");
        return;
    }
    let script = BootScript {
        name: "diag-step3".into(),
        version: "1".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("diag_split2"),
            function: atom("go"),
            args: vec![],
        })],
    };
    println!("\n=== Step 3: diag_split2:go() (Elixir.Regex.split) apply ===");
    let outcome = BootExecutor::new(&mut sched).run(&script);
    println!("BootExecutor result: {:?}", outcome);

    // Step 4: Enum.map on the literal list Regex.split produced. Same
    // closure body as the for-comprehension in Logger.Formatter.compile/1.
    let diag3_path = Path::new("/tmp/diag_split3.beam");
    if !diag3_path.exists() {
        eprintln!("skipping step 4: /tmp/diag_split3.beam not present.");
        return;
    }
    let script = BootScript {
        name: "diag-step4".into(),
        version: "1".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("diag_split3"),
            function: atom("go"),
            args: vec![],
        })],
    };
    println!("\n=== Step 4: diag_split3:go() (Enum.map literal list) apply ===");
    let outcome = BootExecutor::new(&mut sched).run(&script);
    println!("BootExecutor result: {:?}", outcome);
}
