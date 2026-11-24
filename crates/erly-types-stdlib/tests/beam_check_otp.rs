//! OTP 29 and Elixir 1.20 integration tests for `erly_types_stdlib::beam_check`.

#![cfg(feature = "beam-check")]
#![allow(missing_docs)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use erly_beam::is_spec_verified;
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
    let erlc = std::env::var("ERLC").unwrap_or_else(|_| String::from("erlc"));
    let out = Command::new(erlc)
        .arg("+debug_info")
        .arg("-o")
        .arg(dir)
        .arg(&erl_path)
        .output()
        .expect("spawn erlc");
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
    let elixirc = std::env::var("ELIXIRC").unwrap_or_else(|_| String::from("elixirc"));
    let out = Command::new(elixirc)
        .arg("-o")
        .arg(dir)
        .arg(&ex_path)
        .output()
        .expect("spawn elixirc");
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
