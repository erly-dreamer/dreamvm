//! Proves that reloading an `@on_load` Rustler NIF wrapper `.beam` module:
//! 1. In standard/release mode (`VmConfig::new()`): returns OTP's exact
//!    `on_load_failure` (backed by `{error, {upgrade, "Upgrade not supported by this NIF library."}}`),
//!    preserving 100% stock OTP parity!
//! 2. In dev mode (`VmConfig::new().enable_dev_reload()`): rebinds idempotently across `.beam`
//!    reloads so editing Elixir/Erlang wrapper functions or comments hot-reloads cleanly!
//! 3. With only preloaded crates (`dreamvm run`, `dreamvm test`): keeps OTP's refusal while the
//!    crates' functions resolve.

#![cfg(feature = "beam-std")]
#![forbid(unsafe_code)]

extern crate dreamvm_rustler_shim as rustler;

use dreamvm_core_bif::BIF_RAW;
use std::process::Command;
use std::time::Duration;

use dreamvm_core_bif::registry::{CoreBifRegistration, CoreBifRegistry};
use dreamvm_host_runtime::core_vm::{ExecOutcome, VmIsolate};
use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::Bytes;
use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
use erly_symbols::Atom;

#[rustler::nif]
fn dev_on_load_double(x: i64) -> i64 {
    x * 2
}

struct Held(i64);

#[rustler::resource_impl]
impl rustler::Resource for Held {}

#[rustler::nif]
fn dev_on_load_hold(x: i64) -> rustler::ResourceArc<Held> {
    rustler::ResourceArc::new(Held(x))
}

#[rustler::nif]
fn dev_on_load_held(held: rustler::ResourceArc<Held>) -> i64 {
    held.0
}

rustler::init!("dev_rustler_wrapper_mod");

/// The NIF wrapper module, whose `helper_version/0` returns `version`.
fn wrapper(otp: &OtpInstallation, version: i64) -> Vec<u8> {
    let source = r#"
-module(dev_rustler_wrapper_mod).
-on_load(init/0).
-export([dev_on_load_double/1, dev_on_load_hold/1, dev_on_load_held/1, helper_version/0]).

init() ->
    erlang:load_nif("priv/dev_rustler_wrapper_mod", 0).

dev_on_load_double(_X) -> erlang:nif_error(nif_not_loaded).
dev_on_load_hold(_X) -> erlang:nif_error(nif_not_loaded).
dev_on_load_held(_R) -> erlang:nif_error(nif_not_loaded).

helper_version() -> VERSION.
"#;
    let source = source.replace("VERSION", &version.to_string());
    compile_erl_bytes(otp, "dev_rustler_wrapper_mod", &source)
}

/// Registers `module:dev_only_double/1` as a loaded crate would. It answers 42
/// for any call, so a call that reaches it is visible.
fn register_dev_row(module: &'static str) {
    fn dev_answer<'call>(
        _env: &mut dreamvm_core_bif::CoreBifEnv<'_, 'call, '_>,
        _args: &[dreamvm_core_bif::BifVal<'call>],
    ) -> dreamvm_core_bif::BifRet<'call> {
        dreamvm_core_bif::BifRet::ok(dreamvm_core_bif::BifVal::small(BIF_RAW, 42))
    }
    let linked = rustler::core_rustler::runtime::lookup_registered_core_bif(
        "dev_rustler_wrapper_mod",
        "dev_on_load_double",
        1,
    )
    .expect("linked NIF registration");
    let row: &'static CoreBifRegistration = Box::leak(Box::new(CoreBifRegistration {
        module,
        function: "dev_only_double",
        func: dev_answer,
        ..*linked
    }));
    assert!(CoreBifRegistry::upsert_dev_bif(row, "dev_only_crate", 1).is_some());
}

fn compile_erl_bytes(otp: &OtpInstallation, mod_name: &str, src: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().expect("tempdir");
    let erl_path = dir.path().join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).expect("write erl");
    let erlc = otp.executable("erlc").expect("erlc path");
    let mut cmd = Command::new(erlc);
    cmd.arg("-o").arg(dir.path()).arg(&erl_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(10));
    assert!(
        out.status.success(),
        "erlc failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.path().join(format!("{mod_name}.beam"))).expect("read beam")
}

#[test]
fn rustler_wrapper_reload_preserves_otp_upgrade_veto_in_standard_mode_and_lifts_in_dev_mode() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    let wrapper_v1 = wrapper(&otp, 10);
    let wrapper_v2 = wrapper(&otp, 20);

    let loader_driver = compile_erl_bytes(
        &otp,
        "dev_rustler_reload_driver",
        r#"
-module(dev_rustler_reload_driver).
-export([load_mod/1]).

load_mod(Bin) ->
    _ = (catch erlang:purge_module(dev_rustler_wrapper_mod)),
    Prep = erlang:prepare_loading(dev_rustler_wrapper_mod, Bin),
    case erlang:finish_loading([Prep]) of
        ok ->
            ok;
        {on_load, [dev_rustler_wrapper_mod]} ->
            Res = erlang:call_on_load_function(dev_rustler_wrapper_mod),
            erlang:finish_after_on_load(dev_rustler_wrapper_mod, Res =:= ok),
            case Res of
                ok -> ok;
                _ -> on_load_failure
            end;
        {on_load_failure, _} ->
            on_load_failure
    end.
"#,
    );

    // 1. Standard mode (`VmConfig::new()`): first load succeeds, reload is vetoed (`on_load_failure`)!
    let std_vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(loader_driver.clone()),
    )
    .expect("boot standard VM");
    let std_node = std_vm.node();

    let first_std: Atom = std_node
        .eval_blocking(
            "dev_rustler_reload_driver",
            "load_mod",
            &[Bytes::from(wrapper_v1.clone())],
            Duration::from_secs(5),
        )
        .expect("load v1 in standard VM");
    assert_eq!(first_std, atom("ok"));
    let doubled_std: i64 = std_node
        .eval_blocking(
            "dev_rustler_wrapper_mod",
            "dev_on_load_double",
            [21_i64],
            Duration::from_secs(5),
        )
        .expect("call NIF in standard VM");
    assert_eq!(doubled_std, 42);

    let reload_std: Atom = std_node
        .eval_blocking(
            "dev_rustler_reload_driver",
            "load_mod",
            &[Bytes::from(wrapper_v2.clone())],
            Duration::from_secs(5),
        )
        .expect("attempt reload v2 in standard VM");
    assert_eq!(
        reload_std,
        atom("on_load_failure"),
        "standard mode must preserve OTP NIF upgrade veto"
    );
    assert_eq!(std_vm.stop_blocking(), ShutdownOutcome::Drained);

    // 2. Dev mode (`VmConfig::new().enable_dev_reload()`): reload succeeds idempotently!
    let dev_vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(loader_driver),
    )
    .expect("boot dev VM");
    let dev_node = dev_vm.node();

    let first_dev: Atom = dev_node
        .eval_blocking(
            "dev_rustler_reload_driver",
            "load_mod",
            &[Bytes::from(wrapper_v1)],
            Duration::from_secs(5),
        )
        .expect("load v1 in dev VM");
    assert_eq!(first_dev, atom("ok"));

    let reload_dev: Atom = dev_node
        .eval_blocking(
            "dev_rustler_reload_driver",
            "load_mod",
            &[Bytes::from(wrapper_v2)],
            Duration::from_secs(5),
        )
        .expect("reload v2 in dev VM");
    assert_eq!(
        reload_dev,
        atom("ok"),
        "enable_dev_reload() must allow idempotent wrapper .beam reloads"
    );

    let helper_v2: i64 = dev_node
        .eval_blocking(
            "dev_rustler_wrapper_mod",
            "helper_version",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("call updated wrapper function");
    assert_eq!(helper_v2, 20);

    let doubled_dev: i64 = dev_node
        .eval_blocking(
            "dev_rustler_wrapper_mod",
            "dev_on_load_double",
            [50_i64],
            Duration::from_secs(5),
        )
        .expect("NIF remains bound after wrapper reload");
    assert_eq!(doubled_dev, 100);

    assert_eq!(dev_vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// `dreamvm run` and `dreamvm test` enable lookup of preloaded functions. Only
/// `dreamvm dev` also lets a reloaded NIF module rebind its library.
#[test]
fn preloaded_crates_resolve_without_lifting_the_nif_upgrade_veto() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };
    register_dev_row("preloaded_mod");
    let preloaded_mod = compile_erl_bytes(
        &otp,
        "preloaded_mod",
        r#"
-module(preloaded_mod).
-nifs([dev_only_double/1]).
-export([dev_only_double/1]).

dev_only_double(_X) -> erlang:nif_error(nif_not_loaded).
"#,
    );
    let literal = |beam: Vec<u8>| {
        let bytes: Vec<String> = beam.iter().map(u8::to_string).collect();
        format!("<<{}>>", bytes.join(","))
    };
    let driver = r#"
-module(preload_driver).
-export([preloaded/0, interactive/0]).
-define(WRAPPER, dev_rustler_wrapper_mod).

preloaded() ->
    42 = preloaded_mod:dev_only_double(1),
    ok = load(v1()),
    Held = ?WRAPPER:dev_on_load_hold(7),
    7 = ?WRAPPER:dev_on_load_held(Held),
    {error, {upgrade, "Upgrade not supported by this NIF library."}} = load(v2()),
    10 = ?WRAPPER:helper_version(),
    %% A purged library can load again, with new resource types.
    true = erlang:delete_module(?WRAPPER),
    true = register(erts_code_purger, self()),
    true = erts_internal:purge_module(?WRAPPER, prepare),
    true = erts_internal:purge_module(?WRAPPER, complete),
    ok = load(v2()),
    20 = ?WRAPPER:helper_version(),
    {'EXIT', {badarg, _}} = (catch ?WRAPPER:dev_on_load_held(Held)),
    ok.

interactive() ->
    42 = preloaded_mod:dev_only_double(1),
    ok = load(v1()),
    Held = ?WRAPPER:dev_on_load_hold(7),
    ok = load(v2()),
    20 = ?WRAPPER:helper_version(),
    7 = ?WRAPPER:dev_on_load_held(Held),
    ok.

load(Beam) ->
    Prepared = erts_internal:prepare_loading(?WRAPPER, Beam),
    {on_load, [?WRAPPER]} = erlang:finish_loading([Prepared]),
    Result = erlang:call_on_load_function(?WRAPPER),
    erlang:finish_after_on_load(?WRAPPER, Result =:= ok),
    Result.

v1() -> V1.
v2() -> V2.
"#
    .replace("V1", &literal(wrapper(&otp, 10)))
    .replace("V2", &literal(wrapper(&otp, 20)));
    let driver = compile_erl_bytes(&otp, "preload_driver", &driver);

    for (mode, allow_bypass) in [("preloaded", false), ("interactive", true)] {
        let mut vm = VmIsolate::new();
        vm.code_server().set_dev_reload_enabled(true);
        if allow_bypass {
            vm.allow_nif_upgrade_bypass();
        }
        vm.load_bytes(&preloaded_mod, "preloaded_mod").unwrap();
        vm.load_bytes(&driver, "preload_driver").unwrap();
        match vm.run_scheduled_etf("preload_driver", mode, &[]) {
            Ok(ExecOutcome::Value(_)) => {}
            other => panic!("{mode}: {other:?}"),
        }
    }
}

/// A `dreamvm dev` crate generation registers its NIFs process-wide. A VM
/// that is not in dev-reload mode must not see them: loading such a module's
/// library fails as in OTP, and its NIF stubs keep their Erlang bodies.
#[test]
fn standard_vm_ignores_nifs_registered_by_a_dev_crate_generation() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    for module in ["dev_only_load_mod", "dev_only_stub_mod"] {
        register_dev_row(module);
    }

    let load_mod = compile_erl_bytes(
        &otp,
        "dev_only_load_mod",
        r#"
-module(dev_only_load_mod).
-on_load(init/0).
-nifs([dev_only_double/1]).
-export([dev_only_double/1]).

init() ->
    erlang:load_nif("priv/dev_only_load_mod", 0).

dev_only_double(_X) ->
    erlang:nif_error(nif_not_loaded).
"#,
    );
    let stub_mod = compile_erl_bytes(
        &otp,
        "dev_only_stub_mod",
        r#"
-module(dev_only_stub_mod).
-nifs([dev_only_double/1]).
-export([dev_only_double/1, call_double/1]).

dev_only_double(_X) ->
    erlang:nif_error(nif_not_loaded).

call_double(X) ->
    try dev_only_double(X) of
        N when is_integer(N) -> ran_dev_native
    catch
        error:nif_not_loaded -> nif_not_loaded
    end.
"#,
    );
    let driver = compile_erl_bytes(
        &otp,
        "dev_only_driver",
        r#"
-module(dev_only_driver).
-export([load/1]).

load(Bin) ->
    case code:load_binary(dev_only_load_mod, "dev_only_load_mod.beam", Bin) of
        {module, _} -> loaded;
        {error, on_load_failure} -> on_load_failure;
        {error, Other} -> Other
    end.
"#,
    );

    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(driver)
            .with_beam_bytes(stub_mod),
    )
    .expect("boot standard VM");
    let node = vm.node();

    let loaded: Atom = node
        .eval_blocking(
            "dev_only_driver",
            "load",
            &[Bytes::from(load_mod)],
            Duration::from_secs(5),
        )
        .expect("load wrapper");
    assert_eq!(
        loaded,
        atom("on_load_failure"),
        "missing library must fail to load"
    );

    let called: Atom = node
        .eval_blocking(
            "dev_only_stub_mod",
            "call_double",
            [21_i64],
            Duration::from_secs(5),
        )
        .expect("call stub");
    assert_eq!(
        called,
        atom("nif_not_loaded"),
        "stub must keep its Erlang body"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
