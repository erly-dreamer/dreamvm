//! Proves that reloading an `@on_load` Rustler NIF wrapper `.beam` module:
//! 1. In standard/release mode (`VmConfig::new()`): returns OTP's exact
//!    `on_load_failure` (backed by `{error, {upgrade, "Upgrade not supported by this NIF library."}}`),
//!    preserving 100% stock OTP parity!
//! 2. In dev mode (`VmConfig::new().enable_dev_reload()`): rebinds idempotently across `.beam`
//!    reloads so editing Elixir/Erlang wrapper functions or comments hot-reloads cleanly!

#![cfg(feature = "beam-std")]
#![forbid(unsafe_code)]

extern crate dreamvm_rustler_shim as rustler;

use std::process::Command;
use std::time::Duration;

use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::Bytes;
use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
use erly_symbols::Atom;

#[rustler::nif]
fn dev_on_load_double(x: i64) -> i64 {
    x * 2
}

rustler::init!("dev_rustler_wrapper_mod");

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

    let wrapper_v1 = compile_erl_bytes(
        &otp,
        "dev_rustler_wrapper_mod",
        r#"
-module(dev_rustler_wrapper_mod).
-on_load(init/0).
-export([dev_on_load_double/1, helper_version/0]).

init() ->
    erlang:load_nif("priv/dev_rustler_wrapper_mod", 0).

dev_on_load_double(_X) ->
    erlang:nif_error(nif_not_loaded).

helper_version() -> 10.
"#,
    );

    let wrapper_v2 = compile_erl_bytes(
        &otp,
        "dev_rustler_wrapper_mod",
        r#"
-module(dev_rustler_wrapper_mod).
-on_load(init/0).
-export([dev_on_load_double/1, helper_version/0]).

init() ->
    erlang:load_nif("priv/dev_rustler_wrapper_mod", 0).

dev_on_load_double(_X) ->
    erlang:nif_error(nif_not_loaded).

helper_version() -> 20.
"#,
    );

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

/// A `dreamvm dev` crate generation registers its NIFs process-wide. A VM
/// that is not in dev-reload mode must not see them: loading such a module's
/// library fails as in OTP, and its NIF stubs keep their Erlang bodies.
#[test]
fn standard_vm_ignores_nifs_registered_by_a_dev_crate_generation() {
    use dreamvm_core_bif::registry::{CoreBifRegistration, CoreBifRegistry};

    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    // The dev rows answer 42 for any call, so a call that reaches them is visible.
    fn dev_answer<'call>(
        _env: &mut dreamvm_core_bif::CoreBifEnv<'_, 'call, '_>,
        _args: &[dreamvm_core_bif::BifVal<'call>],
    ) -> dreamvm_core_bif::BifRet<'call> {
        dreamvm_core_bif::BifRet::ok(dreamvm_core_bif::BifVal::small(42))
    }
    let linked = rustler::core_rustler::runtime::lookup_registered_core_bif(
        "dev_rustler_wrapper_mod",
        "dev_on_load_double",
        1,
    )
    .expect("linked NIF registration");
    for module in ["dev_only_load_mod", "dev_only_stub_mod"] {
        let row: &'static CoreBifRegistration = Box::leak(Box::new(CoreBifRegistration {
            module,
            function: "dev_only_double",
            func: dev_answer,
            ..*linked
        }));
        assert!(CoreBifRegistry::upsert_dev_bif(row, "dev_only_crate", 1).is_some());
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
