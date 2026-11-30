//! `dreamvm:build_info/0`, `dreamvm:resource_info/0,1`,
//! `dreamvm:blocking_pool_info/0`, and `dreamvm_native:info/0,1` on the
//! `dreamvm` command-line VM.
//!
//! The `dreamvm` and `dreamvm_native` namespaces are DREAM extensions, so there
//! is no OTP oracle: the test pins the documented shape for a plain
//! (non-generated) binary, which is the only provenance this test binary can
//! produce. A binary assembled by `dreamvm build` reports its stamped
//! provenance; the `dream_build_*` tests cover that path.
//!
//! Skips when the mise-pinned OTP is not installed.

#[allow(unused_imports)]
use crate::support;

use support::executable_tempfile;

const PROBE_BODY: &str = r#"
    Pr = fun(K, V) -> io:format("~s=~w~n", [K, V]) end,
    Try = fun(F) -> try {ok, F()} catch C:E -> {C, E} end end,
    Info = dreamvm:build_info(),
    Pr("info_keys", lists:sort(maps:keys(Info))),
    Pr("generated", maps:get(generated, Info)),
    Pr("applications", maps:get(applications, Info)),
    Pr("natives", maps:get(natives, Info)),
    Pr("provenance", [maps:get(K, Info) || K <- [runtime_profile, rust_target,
        manifest_sha256, lockfile_sha256, otp_archive_sha256,
        elixir_archive_sha256, application_bundle_sha256]]),
    Pr("dynamic", apply(dreamvm, build_info, []) =:= Info),
    Pr("resources_is_map", is_map(dreamvm:resource_info())),
    Pr("unregistered", dreamvm:resource_info(no_such_resource_type)),
    Pr("non_atom", Try(fun() -> dreamvm:resource_info("no_such") end)),
    Pool = dreamvm:blocking_pool_info(),
    Pr("blocking_pool",
       {lists:sort(maps:keys(Pool)), is_integer(maps:get(in_flight, Pool)),
        is_integer(maps:get(pool_size, Pool))}),
    Natives = dreamvm_native:info(),
    Pr("native_info_cohorts", is_list(Natives)),
    Pr("native_info_beam_pid", dreamvm_native:info(self())),
    Pr("native_info_bad", Try(fun() -> dreamvm_native:info(not_a_pid) end)),
    Pr("code_info_is_map", is_map(dreamvm:code_info())),
    Pr("code_info_missing", dreamvm:code_info(no_such_module_at_all)),
    Pr("code_info_bad", Try(fun() -> dreamvm:code_info(123) end)),
    Fs = [{build_info, 0}, {code_info, 0}, {code_info, 1},
          {resource_info, 0}, {resource_info, 1}, {blocking_pool_info, 0},
          {compat_report, 0}, {snapshot, 1}, {incident_info, 1},
          {context, 1}, {context_info, 1}, {top, 0}, {top, 1}],
    Exports = dreamvm:module_info(exports),
    Pr("exported", [F || F <- Fs, not lists:member(F, Exports)]),
    Pr("function_exported", [F || {N, A} = F <- Fs, not erlang:function_exported(dreamvm, N, A)]),
    NativeFs = [{spawn_link, 2}, {spawn_link, 3}, {get_state, 1}, {get_state, 2},
                {inspect_state, 1}, {inspect_state, 2}, {info, 0}, {info, 1},
                {resource_info, 0}, {resource_info, 1}],
    NativeExports = dreamvm_native:module_info(exports),
    Pr("native_exported", [F || F <- NativeFs, not lists:member(F, NativeExports)]),
    halt(0).
"#;

#[test]
fn dreamvm_info_functions_answer_on_the_cli_vm() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_dreamvm_info requires mise-pinned OTP");
        return;
    };
    let script = executable_tempfile(
        "dreamvm-info",
        ".escript",
        format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{PROBE_BODY}\n"),
    );
    let out = std::process::Command::new(support::dream_bin())
        .arg("escript")
        .arg(&*script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn dreamvm escript");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines = support::tagged_lines(&stdout, '=').join("\n");

    let expected = [
        "info_keys=[application_bundle_sha256,applications,elixir_archive_sha256,generated,lockfile_sha256,manifest_sha256,natives,otp_archive_sha256,runtime_profile,rust_target]",
        "generated=false",
        "applications=[]",
        "natives=[]",
        "provenance=[undefined,undefined,undefined,undefined,undefined,undefined,undefined]",
        "dynamic=true",
        "resources_is_map=true",
        "unregistered=undefined",
        "non_atom={error,badarg}",
        "blocking_pool={[in_flight,pool_size],true,true}",
        "native_info_cohorts=true",
        "native_info_beam_pid=undefined",
        "native_info_bad={error,badarg}",
        "code_info_is_map=true",
        "code_info_missing=undefined",
        "code_info_bad={error,badarg}",
        "exported=[]",
        "function_exported=[]",
        "native_exported=[]",
    ]
    .join("\n");
    assert_eq!(
        lines,
        expected,
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
