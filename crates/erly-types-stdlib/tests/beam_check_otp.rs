//! OTP 29 and Elixir 1.20 integration tests for `erly_types_stdlib::beam_check`.

#![cfg(feature = "beam-check")]
#![allow(missing_docs)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_test::toolchain::{ElixirInstallation, OtpInstallation, output_bounded};
use erly_beam::{BeamError, is_spec_verified};
use erly_symbols::Atom;
use erly_types_stdlib::beam_check::{
    BeamModuleInput, SpecDiagnosticKind, check_beam_modules, verify_and_stamp_modules,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "erly_types_beam_check_{prefix}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn compile_erlang(dir: &std::path::Path, file_name: &str, src: &str) -> Vec<u8> {
    let erl_path = dir.join(file_name);
    fs::write(&erl_path, src).expect("write erl");
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let erlc = otp.executable("erlc").expect("resolve erlc executable");
    let mut cmd = Command::new(erlc);
    cmd.arg("+debug_info").arg("-o").arg(dir).arg(&erl_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "erlc failed on {file_name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stem = file_name.strip_suffix(".erl").expect(".erl suffix");
    fs::read(dir.join(format!("{stem}.beam"))).expect("read beam")
}

fn compile_elixir(dir: &std::path::Path, file_name: &str, src: &str, beam_mod: &str) -> Vec<u8> {
    let ex_path = dir.join(file_name);
    fs::write(&ex_path, src).expect("write ex");
    let elixir = ElixirInstallation::discover().expect("pinned Elixir installation");
    let elixirc_name = if cfg!(windows) {
        "elixirc.bat"
    } else {
        "elixirc"
    };
    let elixirc = elixir
        .executable(elixirc_name)
        .expect("resolve elixirc executable");
    let mut cmd = Command::new(elixirc);
    cmd.arg("-o").arg(dir).arg(&ex_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "elixirc failed on {file_name}: stderr={} stdout={}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    fs::read(dir.join(format!("{beam_mod}.beam"))).expect("read elixir beam")
}

#[test]
fn erlang_clean_cross_module_types_and_behaviour_pass_and_stamp() {
    let dir = TempDirGuard::new("erl_clean");
    let beh_beam = compile_erlang(
        &dir.0,
        "store_beh.erl",
        r#"
-module(store_beh).
-type key() :: binary().
-export_type([key/0]).
-callback fetch(key()) -> {ok, integer()} | error.
-callback optional_hook(term()) -> ok.
-optional_callbacks([optional_hook/1]).
"#,
    );
    let impl_beam = compile_erlang(
        &dir.0,
        "mem_store.erl",
        r#"
-module(mem_store).
-behaviour(store_beh).
-export([fetch/1]).
-spec fetch(store_beh:key()) -> {ok, non_neg_integer()} | error.
fetch(_Key) -> {ok, 1}.
"#,
    );

    let inputs = [
        BeamModuleInput::new(Atom::known("store_beh"), &beh_beam),
        BeamModuleInput::new(Atom::known("mem_store"), &impl_beam),
    ];
    let verified = verify_and_stamp_modules(&inputs).expect("verify clean erlang");
    assert!(
        verified.summary.is_clean(),
        "unexpected diagnostics: {:?}",
        verified.summary.diagnostics
    );
    assert_eq!(verified.summary.checked_modules, 2);
    assert_eq!(verified.summary.checked_behaviours, 1);
    assert_eq!(verified.summary.checked_specs, 1);
    for m in &verified.modules {
        assert!(m.spec_verified);
        assert!(is_spec_verified(&m.beam_bytes).expect("stamped attribute"));
    }
}

#[test]
fn erlang_reports_missing_callback_type_mismatch_and_unresolved_remote_type() {
    let dir = TempDirGuard::new("erl_diags");
    let beh_beam = compile_erlang(
        &dir.0,
        "codec_beh.erl",
        r#"
-module(codec_beh).
-callback encode(binary()) -> binary().
-callback decode(binary()) -> {ok, term()} | error.
"#,
    );
    // Missing decode/1, encode/1 takes integer() instead of binary(), and bad_remote/1 uses unknown_mod:foo().
    let bad_impl = compile_erlang(
        &dir.0,
        "bad_codec.erl",
        r#"
-module(bad_codec).
-behaviour(codec_beh).
-export([encode/1, bad_remote/1]).
-spec encode(integer()) -> binary().
encode(_X) -> <<>>.
-spec bad_remote(unknown_mod:foo()) -> ok.
bad_remote(_) -> ok.
"#,
    );

    let inputs = [
        BeamModuleInput::new(Atom::known("codec_beh"), &beh_beam),
        BeamModuleInput::new(Atom::known("bad_codec"), &bad_impl),
    ];
    let summary = check_beam_modules(&inputs).expect("check bad erlang");
    assert!(!summary.is_clean());
    assert!(summary.diagnostics.iter().any(|d| {
        d.module.as_str() == "bad_codec"
            && d.function.as_str() == "decode"
            && d.arity == 1
            && d.kind == SpecDiagnosticKind::MissingCallback
    }));
    assert!(summary.diagnostics.iter().any(|d| {
        d.module.as_str() == "bad_codec"
            && d.function.as_str() == "encode"
            && d.arity == 1
            && d.kind == SpecDiagnosticKind::CallbackSpecMismatch
    }));
    assert!(summary.diagnostics.iter().any(|d| {
        d.module.as_str() == "bad_codec"
            && d.function.as_str() == "bad_remote"
            && d.arity == 1
            && d.kind == SpecDiagnosticKind::UnresolvedRemoteType
    }));
}

#[test]
fn elixir_clean_behaviour_with_private_defp_passes_without_exck_false_positives() {
    let dir = TempDirGuard::new("ex_clean");
    let beh_beam = compile_elixir(
        &dir.0,
        "worker_beh.ex",
        r#"
defmodule WorkerBeh do
  @callback run(binary()) :: {:ok, integer()}
end
"#,
        "Elixir.WorkerBeh",
    );
    let impl_beam = compile_elixir(
        &dir.0,
        "my_worker.ex",
        r#"
defmodule MyWorker do
  @behaviour WorkerBeh

  @impl true
  @spec run(String.t()) :: {:ok, non_neg_integer()}
  def run(input) do
    {:ok, helper(input)}
  end

  defp helper(s) do
    byte_size(s)
  end
end
"#,
        "Elixir.MyWorker",
    );

    let inputs = [
        BeamModuleInput::new(Atom::known("Elixir.WorkerBeh"), &beh_beam),
        BeamModuleInput::new(Atom::known("Elixir.MyWorker"), &impl_beam),
    ];
    let verified = verify_and_stamp_modules(&inputs).expect("verify clean elixir");
    assert!(
        verified.summary.is_clean(),
        "unexpected Elixir diagnostics: {:?}",
        verified.summary.diagnostics
    );
    assert_eq!(verified.summary.checked_behaviours, 1);
    assert!(verified.modules.iter().all(|m| m.spec_verified));
}

#[test]
fn elixir_reports_callback_mismatch_and_missing_callback() {
    let dir = TempDirGuard::new("ex_bad");
    let beh_beam = compile_elixir(
        &dir.0,
        "bad_beh.ex",
        r#"
defmodule BadBeh do
  @callback parse(binary()) :: {:ok, integer()}
  @callback format(integer()) :: binary()
end
"#,
        "Elixir.BadBeh",
    );
    let bad_impl = compile_elixir(
        &dir.0,
        "bad_impl.ex",
        r#"
defmodule BadImpl do
  @behaviour BadBeh

  @spec parse(integer()) :: {:ok, integer()}
  def parse(x), do: {:ok, x}
end
"#,
        "Elixir.BadImpl",
    );

    let inputs = [
        BeamModuleInput::new(Atom::known("Elixir.BadBeh"), &beh_beam),
        BeamModuleInput::new(Atom::known("Elixir.BadImpl"), &bad_impl),
    ];
    let summary = check_beam_modules(&inputs).expect("check bad elixir");
    assert!(!summary.is_clean());
    assert!(summary.diagnostics.iter().any(|d| {
        d.module.as_str() == "Elixir.BadImpl"
            && d.function.as_str() == "parse"
            && d.arity == 1
            && d.kind == SpecDiagnosticKind::CallbackSpecMismatch
    }));
    assert!(summary.diagnostics.iter().any(|d| {
        d.module.as_str() == "Elixir.BadImpl"
            && d.function.as_str() == "format"
            && d.arity == 1
            && d.kind == SpecDiagnosticKind::MissingCallback
    }));
}

#[test]
fn overloaded_callback_catches_omitted_clause_allows_union_collapse_and_resolves_opaque() {
    let dir = TempDirGuard::new("overloaded_and_opaque");
    let beh_beam = compile_erlang(
        &dir.0,
        "ov_beh.erl",
        r#"
-module(ov_beh).
-opaque token() :: binary().
-export_type([token/0]).
-callback parse(integer()) -> ok;
               (binary()) -> error.
-callback auth(token()) -> ok.
"#,
    );

    // Implementation omits the `(binary()) -> error` clause on parse/1!
    let omitted_impl = compile_erlang(
        &dir.0,
        "ov_omitted.erl",
        r#"
-module(ov_omitted).
-behaviour(ov_beh).
-export([parse/1, auth/1]).
-spec parse(integer()) -> ok.
parse(N) when is_integer(N) -> ok.
-spec auth(ov_beh:token()) -> ok.
auth(_Tok) -> ok.
"#,
    );

    let omit_summary = check_beam_modules(&[
        BeamModuleInput::new(Atom::known("ov_beh"), &beh_beam),
        BeamModuleInput::new(Atom::known("ov_omitted"), &omitted_impl),
    ])
    .expect("check omitted clause");
    assert!(omit_summary.diagnostics.iter().any(|d| {
        d.module.as_str() == "ov_omitted"
            && d.function.as_str() == "parse"
            && d.arity == 1
            && d.kind == SpecDiagnosticKind::CallbackSpecMismatch
    }));
    // Opaque remote type `ov_beh:token()` must resolve cleanly without UnresolvedRemoteType!
    assert!(
        !omit_summary
            .diagnostics
            .iter()
            .any(|d| d.kind == SpecDiagnosticKind::UnresolvedRemoteType)
    );

    // Implementation collapsing both clauses into one union spec passes cleanly.
    let collapsed_impl = compile_erlang(
        &dir.0,
        "ov_collapsed.erl",
        r#"
-module(ov_collapsed).
-behaviour(ov_beh).
-export([parse/1, auth/1]).
-spec parse(integer() | binary()) -> ok | error.
parse(N) when is_integer(N) -> ok;
parse(_) -> error.
-spec auth(ov_beh:token()) -> ok.
auth(_Tok) -> ok.
"#,
    );

    let clean_summary = check_beam_modules(&[
        BeamModuleInput::new(Atom::known("ov_beh"), &beh_beam),
        BeamModuleInput::new(Atom::known("ov_collapsed"), &collapsed_impl),
    ])
    .expect("check union-collapsed clause");
    assert!(
        clean_summary.is_clean(),
        "union-collapsed impl should satisfy overloaded callback: {:?}",
        clean_summary.diagnostics
    );
}

#[test]
fn spec_check_error_exposes_typed_source_chain() {
    // A non-.beam payload fails parsing; the returned error must expose the
    // underlying `BeamError` through the standard `Error::source` chain.
    let err = check_beam_modules(&[BeamModuleInput::new(
        Atom::known("not_really_a_module"),
        b"FOR1\x00\x00\x00\x08BEAMgarbage",
    )])
    .expect_err("corrupt container must fail");
    let source = std::error::Error::source(&err).expect("typed cause exposed via source()");
    assert!(
        source.downcast_ref::<BeamError>().is_some(),
        "source chain should reach the underlying BeamError, got: {err}"
    );
}
