//! Differential check of Elixir protocol *consolidation* in a real mix-app
//! compile path on DREAM vs the pinned OTP + Elixir 1.20.2.
//!
//! Protocols are Elixir's polymorphism mechanism (`Inspect`, `String.Chars`,
//! `Enumerable`, `Collectable`, plus user-defined ones). `mix compile` runs a
//! consolidation pass (`Mix.Compilers.Protocol`) that rewrites each protocol's
//! `.beam` so `Protocol.consolidated?/1` returns `true` and dispatch is a fast
//! direct lookup. Consolidation MUST work for project-local protocols, not just
//! the ones reachable through dependency paths.
//!
//! ## The `code:lib_dir/0` regression this guards
//!
//! `Mix.Compilers.Protocol.consolidation_paths/0` enumerates `:code.get_path()`
//! and DROPS every entry under `:code.lib_dir()` (OTP's own lib dir -- those
//! protocols are consolidated by the OTP build, not by mix). DREAM's
//! `code:lib_dir/0` derived the root from a code-path heuristic that latched
//! onto the FIRST OTP-shaped `<root>/lib/<app>/ebin` entry. In a mix project the
//! current app's `_build/<env>/lib/<app>/ebin` matches that shape, so the
//! derived lib dir became `_build/<env>/lib` -- and the consolidation pass then
//! filtered out the project's OWN ebin. Project-local protocols were never
//! consolidated: `Protocol.consolidated?(MyApp.MyProtocol)` returned `false` on
//! DREAM where OTP returns `true`. Dispatch still worked (it fell back to the
//! unconsolidated beam), so the divergence was silent until you queried
//! `consolidated?/1` or relied on a tool that does.
//!
//! The fix makes `resolve_dream_root` consult `$DREAMVM_OTP_ROOT` (the
//! authoritative OTP install root the launcher already resolves) before the
//! fragile code-path heuristic, so `code:root_dir/0` / `code:lib_dir/0` point at
//! the OTP install exactly like C BEAM. With the lib dir correct, the
//! project's own ebin survives the consolidation-path filter and project-local
//! protocols (and stdlib protocols whose modules are loaded AFTER consolidation
//! runs) consolidate exactly like C BEAM.
//!
//! ## Boot-preloaded stdlib protocols (the dispatch-invalidation contract)
//!
//! `Inspect` and `Enumerable` are loaded during compile (the compiler inspects
//! terms for diagnostics), then `Mix.Compilers.Protocol` `:code.purge`s +
//! `:code.delete`s them and prepends the consolidated dir so the consolidated
//! copy reloads on next use. This used to diverge: DREAM's `code:delete/1`
//! mutated only the code-server registry and left the stale copy in the
//! interpreter dispatch table, so the consolidated version never reloaded and
//! `Protocol.consolidated?(Inspect)` (a DISPATCH call to
//! `__protocol__(:consolidated?)`) read the stale `false` where OTP reads
//! `true`, with `code:is_loaded/1` and `code:delete/1` likewise `false`. The
//! fix makes `code:delete/1` drop the module from the dispatch table so the next
//! call misses and auto-loads the consolidated beam into both code-server `curr`
//! and dispatch. The probe below asserts on `Inspect`/`Enumerable`
//! consolidation, is_loaded, and delete; the direct (non-protocol) mechanism is
//! pinned in `dream_code_delete_reload_diff`.
//!
//! ## Fixture
//!
//! `tests/fixtures/proto_cons` is a deliberately dependency-free mix project
//! whose only job is to define `ProtoCons.Summable`, a project-local protocol
//! with `ProtoCons.Job` / `Integer` / `Float` impls. Zero deps keeps the test
//! hermetic (no hex cache, no `deps.get`).
//!
//! ## Runtime
//!
//! Shells out to `mix run` (which compiles first) on BOTH the oracle and DREAM
//! and therefore takes tens of seconds.

#[allow(unused_imports)]
use crate::support;

use support::{elixir_root, otp_root};

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The committed dependency-free `proto_cons` fixture: defines the project-local
/// `ProtoCons.Summable` protocol.
fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("proto_cons")
}

/// Build a `PATH` value with `prefixes` (in order) ahead of the inherited one.
fn prepend_path(prefixes: &[PathBuf]) -> std::ffi::OsString {
    let mut joined: Vec<PathBuf> = prefixes.to_vec();
    if let Some(existing) = std::env::var_os("PATH") {
        joined.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(joined).expect("join PATH")
}

/// The probe that runs after `mix compile`: prints the consolidation +
/// root-dir contract lines. `mix run` loads the consolidated beams, so this
/// observes the SAME state a real tool (e.g. a release builder) would.
///
/// The `Inspect` / `Enumerable` lines exercise the boot-preloaded protocols
/// (loaded during compile, then `:code.purge`/`:code.delete`d by
/// `Mix.Compilers.Protocol` with the consolidated dir prepended). They pin the
/// dispatch-invalidation fix: `code:delete/1` must drop the module from the
/// dispatch table so the next use reloads the consolidated copy, making
/// `Protocol.consolidated?/1` (a dispatch call to `__protocol__(:consolidated?)`)
/// as well as `code:is_loaded/1` and `code:delete/1` all match OTP. Pre-fix
/// DREAM read the stale `false` / `false` / `false`.
const PROBE: &str = r#"
IO.puts("root_dir => #{inspect(:code.root_dir())}")
IO.puts("lib_dir0 => #{inspect(:code.lib_dir())}")
IO.puts("cons.user => #{inspect(Protocol.consolidated?(ProtoCons.Summable))}")
IO.puts("cons.string_chars => #{inspect(Protocol.consolidated?(String.Chars))}")
IO.puts("cons.collectable => #{inspect(Protocol.consolidated?(Collectable))}")
IO.puts("dispatch.sum => #{inspect(ProtoCons.Summable.Util.sum([ProtoCons.Job.new(:a, 3), 4, 5.0]))}")
IO.puts("dispatch.impl_for => #{inspect(ProtoCons.Summable.impl_for(ProtoCons.Job.new(:a, 1)))}")
IO.puts("cons.inspect => #{inspect(Protocol.consolidated?(Inspect))}")
IO.puts("loaded.inspect => #{inspect(match?({:file, _}, :code.is_loaded(Inspect)))}")
IO.puts("cons.enumerable => #{inspect(Protocol.consolidated?(Enumerable))}")
IO.puts("delete.inspect => #{inspect(:code.delete(Inspect))}")
"#;

/// The probe's rows under the pinned toolchains, with the OTP root as `<OTP>`.
const EXPECTED_PROBE: &str = "root_dir => ~c\"<OTP>\"
lib_dir0 => ~c\"<OTP>/lib\"
cons.user => true
cons.string_chars => true
cons.collectable => true
dispatch.sum => 12.0
dispatch.impl_for => ProtoCons.Summable.ProtoCons.Job
cons.inspect => true
loaded.inspect => true
cons.enumerable => true
delete.inspect => true";

/// Extract the `=> `-bearing probe lines from stdout, in order, joined by `\n`.
/// Filters out the mix compile noise (`Compiling ...`, `Generated ...`, etc.).
fn collect_probe_lines(stdout: &str) -> String {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| l.contains(" => "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn dream_protocol_consolidation_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let scratch = support::tempdir("protocol-consolidation");

    let probe_rel = "proto_cons_probe.exs";
    let elixir_bin = elixir_root.join("bin");
    let oracle_path = prepend_path(&[otp_root.join("bin"), elixir_root.join("bin")]);

    // --- oracle: pinned Elixir + OTP ---
    let oracle_dir = scratch.join("oracle");
    support::copy_tree(&fixture_root(), &oracle_dir, &["_build", "deps"]);
    std::fs::write(oracle_dir.join(probe_rel), PROBE).expect("write oracle probe");

    let mut o_run = Command::new(elixir_bin.join("elixir"));
    o_run
        .arg(elixir_bin.join("mix"))
        .args(["run", probe_rel])
        .current_dir(&oracle_dir)
        .env("PATH", &oracle_path)
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let oracle = support::run_bounded(o_run, Duration::from_secs(60));
    assert!(
        !oracle.timed_out,
        "oracle mix run timed out; stderr:\n{}",
        oracle.stderr
    );
    assert_eq!(
        oracle.code(),
        0,
        "oracle mix run failed:\nstdout:\n{}\nstderr:\n{}",
        oracle.stdout,
        oracle.stderr
    );

    // --- DREAM: same pinned Elixir .beam set on DREAM's VM ---
    let dream_dir = scratch.join("dream");
    support::copy_tree(&fixture_root(), &dream_dir, &["_build", "deps"]);
    std::fs::write(dream_dir.join(probe_rel), PROBE).expect("write dream probe");

    let mut d_run = Command::new(support::dream_bin());
    d_run
        .args(["mix", "run", probe_rel])
        .current_dir(&dream_dir)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(d_run, Duration::from_secs(120));
    assert!(
        !dream.timed_out,
        "dreamvm mix run timed out; stderr:\n{}\nstdout:\n{}",
        dream.stderr, dream.stdout
    );
    assert_eq!(
        dream.code(),
        0,
        "dreamvm mix run failed:\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );

    // The OTP install root differs per machine; both VMs run against the SAME
    // pinned root, so only the two directory rows are rewritten to `<OTP>`.
    let otp_str = otp_root.to_string_lossy().into_owned();
    let norm = |lines: &str| {
        lines
            .lines()
            .map(|line| {
                if line.starts_with("root_dir => ") || line.starts_with("lib_dir0 => ") {
                    line.replace(&otp_str, "<OTP>")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let oracle_lines = norm(&collect_probe_lines(&oracle.stdout));
    let dream_lines = norm(&collect_probe_lines(&dream.stdout));

    // The expected contract, from the pinned Elixir and OTP: the project-local
    // protocol and the boot-preloaded ones are consolidated, dispatch works,
    // and `Inspect` was reloaded from the consolidated copy. Requiring it
    // keeps a fixture that lost a protocol, or two engines sharing one wrong
    // answer, from passing on parity alone.
    assert_eq!(
        oracle_lines, EXPECTED_PROBE,
        "the pinned OTP/Elixir reference no longer prints the expected contract"
    );
    assert_eq!(
        dream_lines, oracle_lines,
        "DREAM protocol-consolidation contract diverged from OTP.\n\
         --- OTP ---\n{oracle_lines}\n--- DREAM ---\n{dream_lines}",
    );
}
