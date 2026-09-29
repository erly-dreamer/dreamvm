//! Differential: what `erlang:trace_info/2` answers for an `{M,F,A}` target
//! that does not exist, DREAM vs the pinned OTP 29.
//!
//! OTP gives three different answers to "is this function traced", and the
//! difference between them is the whole point of the read-back:
//!
//! * `undefined` -- there is no such function. `function_is_traced`
//!   (`erts/emulator/beam/erl_bif_trace.c`) probes `erts_find_local_func(mfa)`
//!   and returns `FUNC_TRACE_NOEXIST`, which `trace_info_func` turns into
//!   `{Item, undefined}`.
//! * `false` -- the function exists and carries no breakpoint.
//! * `0` (or a value) -- the function exists and is armed.
//!
//! DREAM had no existence probe at all, so a typo and an unarmed function gave
//! the same answer, and under the `{'_','_','_'}` wildcard that `cprof`,
//! `eprof`, `fprof` and `tprof` all install, a nonexistent MFA answered `0` --
//! reading as "armed, never called" for a function that was never there.
//!
//! ## Why the existence probe spans two tables
//!
//! "Exists" is not "some loaded module defines it". DREAM serves whole modules
//! natively without ever loading their `.beam`: `io:format/2` is a `#[bif]`,
//! so no loaded module defines it, while OTP (which does load `io.beam`)
//! answers `false` for it. Asking only the loaded-function table would turn
//! that row into `undefined` and move it further from OTP, so the probe asks
//! the native BIF registries too. `io:format/2` is in this differential for
//! exactly that reason -- it is the row that fails if the second half of the
//! probe is dropped.
//!
//! A private function of a loaded module is likewise `false`, not `undefined`,
//! so the loaded-function half has to include locals rather than exports only.
//!
//! ## Item validation comes first
//!
//! OTP rejects an unknown item with `badarg` BEFORE it looks the function up
//! (`erts_internal_trace_info_3` validates the key, then `trace_info_func`
//! chooses between `undefined` and a value), so an unknown item raises for a
//! nonexistent function exactly as it does for a loaded one. DREAM answered
//! `{bogus_item, undefined}` to both. Both orders are probed here, because a
//! naive existence gate placed ahead of the item check would turn the
//! nonexistent-function case into `undefined` and look correct on the other.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_trace_info_probe).
-export([main/0, f/0, priv/1]).

f() -> ok.

%% Not exported: a loaded module's PRIVATE function still exists.
priv(X) -> X.

line(Label, Value) -> io:format("~s|~w~n", [Label, Value]).

%% `trace_info/2` raises for an unknown item, so every query is wrapped.
ask(Label, Mfa, Item) ->
    line(Label, try erlang:trace_info(Mfa, Item) of
                    Value -> {value, Value}
                catch
                    Class:Reason -> {Class, drop_stack(Reason)}
                end).

drop_stack({Reason, Stack}) when is_list(Stack) -> Reason;
drop_stack(Reason) -> Reason.

main() ->
    ask("u_self_flags", self(), flags),
    ask("v_self_tracer", self(), tracer),
    Parent = self(),
    Child = spawn(fun() -> Parent ! ready, receive stop -> ok end end),
    receive ready -> ok end,
    ask("w_live_flags", Child, flags),
    Monitor = erlang:monitor(process, Child),
    Child ! stop,
    receive {'DOWN', Monitor, process, Child, normal} -> ok end,
    ask("x_dead_flags", Child, flags),
    ask("y_dead_tracer", Child, tracer),
    ask("z_bad_pid_item", self(), call_count),

    %% --- nothing armed anywhere ------------------------------------------
    ask("a_noexist_mod_count", {nosuchmod, f, 0}, call_count),
    ask("b_noexist_fun_count", {dream_trace_info_probe, nosuchfun, 0}, call_count),
    ask("c_noexist_arity_count", {dream_trace_info_probe, f, 7}, call_count),
    ask("d_exported_exists_count", {dream_trace_info_probe, f, 0}, call_count),
    ask("e_private_exists_count", {dream_trace_info_probe, priv, 1}, call_count),
    ask("f_bif_count", {erlang, term_to_binary, 1}, call_count),
    %% Served natively by DREAM with no `.beam` load; loaded normally by OTP.
    ask("g_native_module_count", {io, format, 2}, call_count),

    %% Every item answers `undefined` for a function that does not exist.
    ask("h_noexist_traced", {nosuchmod, f, 0}, traced),
    ask("i_noexist_match_spec", {nosuchmod, f, 0}, match_spec),
    ask("j_noexist_meta", {nosuchmod, f, 0}, meta),
    ask("k_noexist_meta_match_spec", {nosuchmod, f, 0}, meta_match_spec),
    ask("l_noexist_call_time", {nosuchmod, f, 0}, call_time),
    ask("m_noexist_call_memory", {nosuchmod, f, 0}, call_memory),
    ask("n_noexist_all", {nosuchmod, f, 0}, all),

    %% An unknown ITEM raises, whether or not the function exists.
    ask("o_noexist_bogus_item", {nosuchmod, f, 0}, bogus_item),
    ask("p_exists_bogus_item", {dream_trace_info_probe, f, 0}, bogus_item),

    %% --- under the global wildcard every profiler installs ---------------
    _ = erlang:trace_pattern({'_', '_', '_'}, true, [call_count]),
    ask("q_wild_noexist", {nosuchmod, f, 0}, call_count),
    ask("r_wild_exists", {dream_trace_info_probe, f, 0}, call_count),
    ask("s_wild_bif", {erlang, term_to_binary, 1}, call_count),
    ask("t_wild_noexist_all", {nosuchmod, f, 0}, all),
    _ = erlang:trace_pattern({'_', '_', '_'}, false, [call_count]),

    io:format("done|ok~n"),
    halt(0).
"#;

fn compile(erlc: &Path, out_dir: &Path, name: &str, source: &str) {
    let path = out_dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_trace_info_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// Keep only the probe's own `tag|value` rows, so banner or logging
/// differences between the two engines cannot fail the comparison.
fn verdicts(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| line.split_once('|').is_some_and(|(tag, _)| !tag.is_empty()))
        .map(str::to_string)
        .collect()
}

fn run(mut command: Command) -> String {
    let out = command.output().expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn trace_info_separates_a_missing_function_from_an_untraced_one() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("trace-info-existence");
    compile(
        &otp_root.join("bin").join("erlc"),
        &dir,
        "dream_trace_info_probe",
        PROBE_SRC,
    );

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle = verdicts(&oracle_text);

    // State the oracle's own claim, so a future OTP that changed one of these
    // semantics fails here rather than letting the comparison below pass while
    // silently testing something else.
    for expected in [
        // A function that does not exist, three ways to miss it.
        "a_noexist_mod_count|{value,{call_count,undefined}}",
        "b_noexist_fun_count|{value,{call_count,undefined}}",
        "c_noexist_arity_count|{value,{call_count,undefined}}",
        // ... versus one that exists and is simply not traced.
        "d_exported_exists_count|{value,{call_count,false}}",
        "e_private_exists_count|{value,{call_count,false}}",
        "f_bif_count|{value,{call_count,false}}",
        "g_native_module_count|{value,{call_count,false}}",
        // Every item, not only the counters.
        "h_noexist_traced|{value,{traced,undefined}}",
        "n_noexist_all|{value,{all,undefined}}",
        // The item is validated before the function is looked up.
        "o_noexist_bogus_item|{error,badarg}",
        "p_exists_bogus_item|{error,badarg}",
        // Under the wildcard every profiler installs, `undefined` still beats
        // `0`: an armed-and-uncalled function reads `0`, a missing one does not.
        "q_wild_noexist|{value,{call_count,undefined}}",
        "r_wild_exists|{value,{call_count,0}}",
        "s_wild_bif|{value,{call_count,0}}",
        "t_wild_noexist_all|{value,{all,undefined}}",
        "u_self_flags|{value,{flags,[]}}",
        "v_self_tracer|{value,{tracer,[]}}",
        "w_live_flags|{value,{flags,[]}}",
        "x_dead_flags|{value,undefined}",
        "y_dead_tracer|{value,undefined}",
        "z_bad_pid_item|{error,badarg}",
        "done|ok",
    ] {
        assert!(
            oracle.iter().any(|row| row == expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle:#?}"
        );
    }

    let dream_text = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_eq!(
        verdicts(&dream_text),
        oracle,
        "trace_info/2 must separate a function that does not exist from one that \
         is merely untraced\n=== DREAM ===\n{dream_text}\n=== ORACLE ===\n{oracle_text}"
    );
}
