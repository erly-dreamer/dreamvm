//! Differential tests for the OTP `29.1.2` (`erts-17.1.1`), Elixir `1.20.5-otp-29`,
//! and Gleam `1.19.2` (`.abstr` abstract-forms pipeline) toolchain surface.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_erl_eval_matches_otp, dream_bin, elixir_root, otp_root, output_bounded, tempdir,
    tool_bin, toolchains_path,
};

const BOUND: Duration = Duration::from_secs(30);

fn pinned_gleam() -> Option<PathBuf> {
    dreamvm_test::toolchain::gleam_executable().ok()
}

#[test]
fn otp_29_1_2_beam_lib_charlist_errors_and_versions_module_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let scratch = tempdir("otp-29-1-2-deltas");
    let eval = "\
        MissingChar = beam_lib:chunks(\"/nonexistent_otp2912_probe.beam\", [atoms]), \
        MissingAtom = beam_lib:chunks(nonexistent_otp2912_probe, [atoms]), \
        CharShape = case MissingChar of \
            {error, beam_lib, {file_error, F1, enoent}} -> {is_list(F1), F1} \
        end, \
        AtomShape = case MissingAtom of \
            {error, beam_lib, {file_error, F2, enoent}} -> {is_list(F2), F2} \
        end, \
        io:format(\"beam_lib_char -> ~0p~n\", [CharShape]), \
        io:format(\"beam_lib_atom -> ~0p~n\", [AtomShape]), \
        Loaded = code:ensure_loaded(versions), \
        Exports = lists:sort(versions:module_info(exports)), \
        CheckOk = versions:check(\"29.1.2\"), \
        Cmp = versions:compare(\"29.1.2\", \"29.0.5\"), \
        Branch = versions:branch(\"29.1.2\"), \
        io:format(\"versions_mod -> ~0p~n\", [{Loaded, Exports, CheckOk, Cmp, Branch}]), \
        halt(0).";
    assert_erl_eval_matches_otp(
        "OTP 29.1.2 beam_lib charlist errors and runtime_tools versions module",
        &otp_root,
        &scratch,
        &[],
        eval,
        &[],
        3,
    );
}

#[test]
fn elixir_1_20_5_deltas_registry_lock_and_regex_surface_match_elixir() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };
    let scratch = tempdir("elixir-1-20-5-deltas");
    let script = scratch.join("elixir_1_20_5_probe.exs");
    std::fs::write(
        &script,
        r#"
{:ok, _} = Registry.start_link(keys: :unique, name: ProbeLockReg)

parent = self()
locked_result =
  Registry.lock(ProbeLockReg, :resource_a, fn ->
    task =
      Task.async(fn ->
        send(parent, :contender_entered)
        Registry.lock(ProbeLockReg, :resource_a, fn -> :second end)
      end)

    receive do
      :contender_entered -> :ok
    after
      5_000 -> raise "contender did not enter"
    end

    # Contender must still be blocked while outer lock holds `:resource_a`.
    still_waiting = Task.yield(task, 25) == nil
    send(parent, {:inner_task, task, still_waiting})
    :first
  end)

contender_result =
  receive do
    {:inner_task, task, still_waiting} ->
      {still_waiting, Task.await(task, 5_000)}
  end

# Parallel locks on distinct keys do not block one another.
distinct_ok =
  Registry.lock(ProbeLockReg, :key_1, fn ->
    Task.async(fn ->
      Registry.lock(ProbeLockReg, :key_2, fn -> :parallel_ok end)
    end)
    |> Task.await(5_000)
  end)

# Elixir 1.20.5 Regex `:all_names` scan + `safe_run/3` SystemLimitError contract in beam_lib abstract code.
all_names = Regex.scan(~r/(?<b>\d+)-(?<a>[a-z]+)/, "12-xy 34-zw", capture: :all_names)
{:ok, {_, [{:abstract_code, {:raw_abstract_v1, forms}}]}} =
  :beam_lib.chunks(:code.which(Regex), [:abstract_code])
has_safe_run_system_limit =
  Enum.any?(forms, fn
    {:function, _, :safe_run, 3, clauses} ->
      inspect(clauses) =~ "SystemLimitError" and inspect(clauses) =~ "report_errors"
    _ ->
      false
  end)

IO.puts("VER:elixir=#{System.version()},erts=#{:erlang.system_info(:version)},otp=#{System.otp_release()}")
IO.puts("LOCK=#{inspect({locked_result, contender_result, distinct_ok})}")
IO.puts("REGEX=#{inspect({all_names, has_safe_run_system_limit})}")
"#,
    )
    .expect("write elixir_1_20_5_probe.exs");

    let env_path = toolchains_path(&[&otp_root, &elixir_root]);
    let mut ref_cmd = Command::new(tool_bin(&elixir_root, "elixir"));
    ref_cmd
        .arg(&script)
        .env("PATH", &env_path)
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::null());
    let ref_out = output_bounded(&mut ref_cmd, BOUND);
    assert!(
        ref_out.status.success(),
        "stock elixir failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ref_out.stdout),
        String::from_utf8_lossy(&ref_out.stderr),
    );
    let ref_stdout = String::from_utf8_lossy(&ref_out.stdout).into_owned();
    assert!(
        ref_stdout.contains("VER:elixir=1.20.5,erts=17.1.1,otp=29"),
        "unexpected Elixir/ERTS banner:\n{ref_stdout}"
    );
    assert!(
        ref_stdout.contains("LOCK={:first, {true, :second}, :parallel_ok}"),
        "unexpected Registry.lock/3 result:\n{ref_stdout}"
    );
    assert!(
        ref_stdout.contains("REGEX={[[") && ref_stdout.contains("true}"),
        "unexpected Regex 1.20.5 probe result:\n{ref_stdout}"
    );

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("elixir")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("LANG", "C.UTF-8")
        .env("RUST_LOG", "off")
        .stdin(Stdio::null());
    let dream_out = output_bounded(&mut dream_cmd, BOUND);
    assert!(
        dream_out.status.success(),
        "dreamvm elixir failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&dream_out.stdout),
        String::from_utf8_lossy(&dream_out.stderr),
    );
    let dream_stdout = String::from_utf8_lossy(&dream_out.stdout).into_owned();
    assert_eq!(
        dream_stdout, ref_stdout,
        "dreamvm elixir must match stock Elixir 1.20.5 on Registry.lock/3 and Regex surface"
    );
}

#[cfg(unix)]
#[test]
fn gleam_1_19_2_abstr_self_hosted_compile_forms_preserves_execution_and_stacktraces() {
    use std::os::unix::fs::symlink;

    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(gleam) = pinned_gleam() else {
        eprintln!("SKIP: pinned gleam unavailable");
        return;
    };

    let mut ver_cmd = Command::new(&gleam);
    ver_cmd.arg("--version").stdin(Stdio::null());
    let ver_out = output_bounded(&mut ver_cmd, BOUND);
    let ver_str = String::from_utf8_lossy(&ver_out.stdout);
    assert!(
        ver_str.trim() == "gleam 1.19.2",
        "expected pinned gleam 1.19.2, got: {ver_str:?}"
    );

    let scratch = tempdir("gleam-1-19-2-abstr");
    let proj = scratch.join("gleam_abstr_probe");
    std::fs::create_dir_all(proj.join("src")).expect("create gleam src");
    std::fs::write(
        proj.join("gleam.toml"),
        "name = \"gleam_abstr_probe\"\nversion = \"0.1.0\"\ntarget = \"erlang\"\n",
    )
    .expect("write gleam.toml");
    // Line 9 is the exact `panic as "zero_boom"` line asserted in the stacktrace!
    std::fs::write(
        proj.join("src/gleam_abstr_probe.gleam"),
        "pub fn compute(a: Int, b: Int) -> Int {\n  let sum = a + b\n  sum * 2\n}\n\npub fn boom(x: Int) -> Int {\n  case x {\n    0 ->\n      panic as \"zero_boom\"\n    n -> n + 1\n  }\n}\n",
    )
    .expect("write gleam_abstr_probe.gleam");

    // Put DREAM shims (`erl`, `erlc`, `escript`) first on PATH so Gleam 1.19.2
    // drives its own BEAM compilation stage on DREAM.
    let shims = scratch.join("dream-shims");
    std::fs::create_dir_all(&shims).expect("create shims dir");
    for name in ["erl", "erlc", "escript"] {
        symlink(dream_bin(), shims.join(name)).expect("symlink dream shim");
    }
    let existing_path = std::env::var_os("PATH").unwrap_or_default();
    let mut path_entries = vec![shims, otp_root.join("bin")];
    path_entries.extend(std::env::split_paths(&existing_path));
    let build_path = std::env::join_paths(path_entries).expect("join build PATH");

    let mut build_cmd = Command::new(&gleam);
    build_cmd
        .arg("build")
        .current_dir(&proj)
        .env("PATH", &build_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .stdin(Stdio::null());
    let built = output_bounded(&mut build_cmd, BOUND);
    assert!(
        built.status.success(),
        "gleam 1.19.2 build under DREAM shims failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr),
    );

    let abstr_file: PathBuf =
        proj.join("build/dev/erlang/gleam_abstr_probe/_gleam_artefacts/gleam_abstr_probe.abstr");
    assert!(
        abstr_file.is_file(),
        "Gleam 1.19.2 must emit .abstr file at {}",
        abstr_file.display()
    );

    // Self-hosted `binary_to_term/1` + `compile:forms/2` inside both OTP and DREAM:
    // verifies execution parity AND `.gleam` source filename + line in stacktraces.
    let eval = format!(
        "{{ok, Bin}} = file:read_file(\"{abstr}\"), \
         Forms = binary_to_term(Bin), \
         true = is_list(Forms), \
         {{ok, Mod, BeamBin}} = compile:forms(Forms, [debug_info, return_errors]), \
         {{module, Mod}} = code:load_binary(Mod, \"gleam_abstr_probe.beam\", BeamBin), \
         io:format(\"compute -> ~0p~n\", [{{Mod:compute(10, 11), Mod:boom(5)}}]), \
         Caught = (try Mod:boom(0) catch Class:Reason:Stack -> \
             Top = hd(Stack), \
             {{Class, lists:sort(maps:to_list(Reason)), Top}} \
         end), \
         {{error, _, {{gleam_abstr_probe, boom, 1, Loc}}}} = Caught, \
         {{\"src/gleam_abstr_probe.gleam\", 9}} = {{proplists:get_value(file, Loc), proplists:get_value(line, Loc)}}, \
         io:format(\"caught -> ~0p~n\", [Caught]), \
         halt(0).",
        abstr = Path::new(&abstr_file).display()
    );
    assert_erl_eval_matches_otp(
        "Gleam 1.19.2 .abstr binary_to_term + compile:forms execution and .gleam stacktrace",
        &otp_root,
        &scratch,
        &[],
        &eval,
        &[],
        2,
    );
}
