//! OTP 29 and Elixir 1.20 integration tests for `erly_types_stdlib::beam_check`.

#![cfg(feature = "beam-check")]
#![allow(missing_docs)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_test_toolchain::{ElixirInstallation, OtpInstallation, output_bounded};
use erly_beam::{BeamError, is_spec_verified};
use erly_symbols::Atom;
use erly_types_stdlib::beam_check::{
    BeamModuleInput, SpecCheckError, SpecDiagnosticKind, check_beam_modules,
    verify_and_stamp_modules,
};

fn no_library(_module: &Atom) -> Option<Vec<u8>> {
    None
}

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
    let elixir = ElixirInstallation::discover().expect("Elixir installation");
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
    let verified = verify_and_stamp_modules(&inputs, &no_library).expect("verify clean erlang");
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
    let summary = check_beam_modules(&inputs, &no_library).expect("check bad erlang");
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
    let verified = verify_and_stamp_modules(&inputs, &no_library).expect("verify clean elixir");
    assert!(
        verified.summary.is_clean(),
        "unexpected Elixir diagnostics: {:?}",
        verified.summary.diagnostics
    );
    assert_eq!(verified.summary.checked_behaviours, 1);
    assert!(verified.modules.iter().all(|m| m.spec_verified));
    // The stamped {dreamvm_spec_verified, [true]} attribute must be
    // present in each emitted .beam, as in the Erlang positive case.
    for m in &verified.modules {
        assert!(is_spec_verified(&m.beam_bytes).expect("stamped attribute"));
    }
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
    let summary = check_beam_modules(&inputs, &no_library).expect("check bad elixir");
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

    let omit_summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("ov_beh"), &beh_beam),
            BeamModuleInput::new(Atom::known("ov_omitted"), &omitted_impl),
        ],
        &no_library,
    )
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

    let clean_summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("ov_beh"), &beh_beam),
            BeamModuleInput::new(Atom::known("ov_collapsed"), &collapsed_impl),
        ],
        &no_library,
    )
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
    let err = check_beam_modules(
        &[BeamModuleInput::new(
            Atom::known("not_really_a_module"),
            b"FOR1\x00\x00\x00\x08BEAMgarbage",
        )],
        &no_library,
    )
    .expect_err("corrupt container must fail");
    let source = std::error::Error::source(&err).expect("typed cause exposed via source()");
    assert!(
        source.downcast_ref::<BeamError>().is_some(),
        "source chain should reach the underlying BeamError, got: {err}"
    );
}

#[test]
fn duplicate_module_labels_are_rejected() {
    let dir = TempDirGuard::new("dup");
    let beam = compile_erlang(
        &dir.0,
        "dup_mod.erl",
        r#"
-module(dup_mod).
-export([f/0]).
-spec f() -> ok.
f() -> ok.
"#,
    );
    let err = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("dup_mod"), &beam),
            BeamModuleInput::new(Atom::known("dup_mod"), &beam),
        ],
        &no_library,
    )
    .expect_err("a repeated module identity has no coherent admission rule");
    assert!(
        matches!(err, SpecCheckError::DuplicateModule { .. }),
        "expected DuplicateModule, got: {err}"
    );
}

#[test]
fn label_mismatch_with_artifact_identity_is_rejected() {
    let dir = TempDirGuard::new("mismatch");
    let beam = compile_erlang(
        &dir.0,
        "mem_store.erl",
        r#"
-module(mem_store).
-export([f/0]).
-spec f() -> ok.
f() -> ok.
"#,
    );
    let err = check_beam_modules(
        &[BeamModuleInput::new(Atom::known("wrong_label"), &beam)],
        &no_library,
    )
    .expect_err("the input label must match the artifact's module identity");
    let SpecCheckError::ModuleMismatch { module, artifact } = &err else {
        panic!("expected ModuleMismatch, got: {err}");
    };
    assert_eq!(module.as_str(), "wrong_label");
    // OTP `beam_lib` reads the module name from the first atom-table entry.
    assert_eq!(artifact.as_str(), "mem_store");
}

/// Overwrite one `ExpT` entry's wire arity in place (the chunk size is
/// unchanged, so the container stays structurally parseable).
fn patch_expt_arity(beam: &[u8], entry: usize, new_arity: u32) -> Vec<u8> {
    let pos = beam
        .windows(4)
        .position(|w| w == b"ExpT")
        .expect("ExpT chunk present");
    let data_start = pos + 8;
    let count = u32::from_be_bytes(beam[data_start..data_start + 4].try_into().unwrap());
    assert!(entry < count as usize, "entry out of range");
    let mut out = beam.to_vec();
    let arity_off = data_start + 4 + entry * 12 + 4;
    out[arity_off..arity_off + 4].copy_from_slice(&new_arity.to_be_bytes());
    out
}

#[test]
fn export_arity_beyond_beam_maximum_is_a_typed_error() {
    let dir = TempDirGuard::new("wide_arity");
    let beam = compile_erlang(
        &dir.0,
        "arity_mod.erl",
        r#"
-module(arity_mod).
-export([f/0]).
-spec f() -> ok.
f() -> ok.
"#,
    );
    let patched = patch_expt_arity(&beam, 0, 300);
    let err = check_beam_modules(
        &[BeamModuleInput::new(Atom::known("arity_mod"), &patched)],
        &no_library,
    )
    .expect_err("an export arity the BEAM format cannot represent must fail loudly");
    let SpecCheckError::UnsupportedExportArity { arity, .. } = &err else {
        panic!("expected UnsupportedExportArity, got: {err}");
    };
    assert_eq!(*arity, 300);
}

fn deep_nested_tuple(leaf: &str, wrappers: usize) -> String {
    let mut s = leaf.to_owned();
    for _ in 0..wrappers {
        s = format!("{{{s}}}");
    }
    s
}

#[test]
fn over_wide_remote_type_application_reports_unresolved_width() {
    let dir = TempDirGuard::new("wide_app");
    // Provider exports t/255; the reference applies it with 256 arguments.
    // The old checker narrowed the application to the arity-255 identity,
    // classified it as resolved against the provider's export table, and
    // reported nothing.
    let params = (1..=255)
        .map(|i| format!("P{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let body = format!(
        "{{{}}}",
        (1..=255)
            .map(|i| format!("P{i}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let provider = compile_erlang(
        &dir.0,
        "wide_provider.erl",
        &format!(
            r#"
-module(wide_provider).
-export([f/0]).
-export_type([t/255]).
-type t({params}) :: {body}.
-spec f() -> t({terms255}).
f() -> undefined.
"#,
            params = params,
            body = body,
            terms255 = (0..255).map(|_| "term()").collect::<Vec<_>>().join(",")
        ),
    );
    let args256 = (0..256).map(|_| "term()").collect::<Vec<_>>().join(",");
    let reference = compile_erlang(
        &dir.0,
        "wide_ref.erl",
        &format!(
            r#"
-module(wide_ref).
-export([g/0]).
-spec g() -> wide_provider:t({args256}).
g() -> ok.
"#
        ),
    );

    let summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("wide_provider"), &provider),
            BeamModuleInput::new(Atom::known("wide_ref"), &reference),
        ],
        &no_library,
    )
    .expect("check wide remote application");
    let diag = summary
        .diagnostics
        .iter()
        .find(|d| {
            d.module.as_str() == "wide_ref" && d.kind == SpecDiagnosticKind::UnresolvedRemoteType
        })
        .expect("the 256-argument application must stay unresolved");
    assert!(
        diag.message.contains("256"),
        "diagnostic should name the real application width: {}",
        diag.message
    );
}

/// A type declared, exported, and used remotely at arity 256 is an ordinary
/// OTP declaration: it resolves like any other.
#[test]
fn type_arity_past_255_is_declared_exported_and_resolved() {
    let dir = TempDirGuard::new("wide_type");
    let width = 256;
    let params = (1..=width)
        .map(|i| format!("P{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let body = format!("{{{params}}}");
    let provider = compile_erlang(
        &dir.0,
        "wide_type_provider.erl",
        &format!(
            r#"
-module(wide_type_provider).
-export([f/0]).
-export_type([t/{width}]).
-type t({params}) :: {body}.
-spec f() -> t({terms}).
f() -> undefined.
"#,
            terms = vec!["term()"; width].join(",")
        ),
    );
    let reference = compile_erlang(
        &dir.0,
        "wide_type_ref.erl",
        &format!(
            r#"
-module(wide_type_ref).
-export([g/0]).
-spec g() -> wide_type_provider:t({terms}).
g() -> ok.
"#,
            terms = vec!["term()"; width].join(",")
        ),
    );

    let summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("wide_type_provider"), &provider),
            BeamModuleInput::new(Atom::known("wide_type_ref"), &reference),
        ],
        &no_library,
    )
    .expect("a 256-parameter type declaration is checkable");
    assert!(
        summary
            .diagnostics
            .iter()
            .all(|d| d.kind != SpecDiagnosticKind::UnresolvedRemoteType),
        "a declared and exported 256-parameter type must resolve: {:?}",
        summary.diagnostics
    );
}

/// Same-length rename of the atom table's first entry (the module atom),
/// leaving every other chunk byte, including the `Dbgi` payload's inline
/// module name, untouched.
fn rename_module_atom_same_length(beam: &[u8], to: &str) -> Vec<u8> {
    let form_size = u32::from_be_bytes(beam[4..8].try_into().unwrap()) as usize;
    let mut pos = 12usize;
    let end = 12 + form_size;
    while pos + 8 <= end {
        let id = &beam[pos..pos + 4];
        let size = u32::from_be_bytes(beam[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let data_start = pos + 8;
        if id == b"AtU8" {
            let count = i32::from_be_bytes(beam[data_start..data_start + 4].try_into().unwrap());
            let (name_off, name_len) = if count >= 0 {
                (data_start + 5, beam[data_start + 4] as usize)
            } else {
                let b0 = beam[data_start + 4];
                if b0 & 0x08 != 0 {
                    (
                        data_start + 6,
                        (((b0 >> 4) & 0x07) as usize) << 8 | beam[data_start + 5] as usize,
                    )
                } else {
                    (data_start + 5, (b0 >> 4) as usize)
                }
            };
            let mut out = beam.to_vec();
            out[name_off..name_off + name_len].copy_from_slice(&to.as_bytes()[..name_len]);
            return out;
        }
        pos = data_start + size + ((4 - size % 4) % 4);
    }
    panic!("AtU8 chunk not found");
}

#[test]
fn dbgi_module_name_must_agree_with_the_artifact_identity() {
    let dir = TempDirGuard::new("dbgi_identity");
    let beam = compile_erlang(
        &dir.0,
        "mem_store.erl",
        r#"
-module(mem_store).
-export([f/0]).
-spec f() -> ok.
f() -> ok.
"#,
    );
    // Rebrand the container: atom table entry renamed, `Dbgi` metadata
    // still names `mem_store`. The label matches the renamed container, so
    // the atom-table check passes; the debug metadata check must reject.
    let patched = rename_module_atom_same_length(&beam, "mem_storx");
    let err = check_beam_modules(
        &[BeamModuleInput::new(Atom::known("mem_storx"), &patched)],
        &no_library,
    )
    .expect_err("debug metadata must agree with the artifact identity");
    let SpecCheckError::ModuleMismatch { module, artifact } = &err else {
        panic!("expected ModuleMismatch, got: {err}");
    };
    assert_eq!(module.as_str(), "mem_storx");
    assert_eq!(artifact.as_str(), "mem_store");
}

#[test]
fn elixir_dbgi_module_name_must_agree_with_the_artifact_identity() {
    let dir = TempDirGuard::new("ex_identity");
    let beam = compile_elixir(
        &dir.0,
        "id_beh.ex",
        r#"
defmodule IdBeh do
  @callback run(binary()) :: {:ok, integer()}
end
"#,
        "Elixir.IdBeh",
    );
    let patched = rename_module_atom_same_length(&beam, "Elixir.IdBem");
    let err = check_beam_modules(
        &[BeamModuleInput::new(Atom::known("Elixir.IdBem"), &patched)],
        &no_library,
    )
    .expect_err("Elixir metadata must agree with the artifact identity");
    let SpecCheckError::ModuleMismatch { module, artifact } = &err else {
        panic!("expected ModuleMismatch, got: {err}");
    };
    assert_eq!(module.as_str(), "Elixir.IdBem");
    assert_eq!(artifact.as_str(), "Elixir.IdBeh");
}

fn compile_erlang_stripped(dir: &std::path::Path, file_name: &str, src: &str) -> Vec<u8> {
    let erl_path = dir.join(file_name);
    fs::write(&erl_path, src).expect("write erl");
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let erlc = otp.executable("erlc").expect("resolve erlc executable");
    let mut cmd = Command::new(erlc);
    // No `+debug_info`: the artifact carries no spec evidence.
    cmd.arg("-o").arg(dir).arg(&erl_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "erlc failed on {file_name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stem = file_name.strip_suffix(".erl").expect(".erl suffix");
    fs::read(dir.join(format!("{stem}.beam"))).expect("read beam")
}

#[test]
fn stripped_modules_without_debug_evidence_are_never_stamped_or_counted() {
    let dir = TempDirGuard::new("stripped");
    let provider = compile_erlang_stripped(
        &dir.0,
        "bare_beh.erl",
        r#"
-module(bare_beh).
-callback run(term()) -> ok.
"#,
    );
    let impl_beam = compile_erlang_stripped(
        &dir.0,
        "bare_impl.erl",
        r#"
-module(bare_impl).
-behaviour(bare_beh).
-export([run/1]).
-spec run(term()) -> ok.
run(_) -> ok.
"#,
    );

    // The provider carries no typed callback evidence: the pair is skipped,
    // not counted, and nothing is diagnosable.
    let summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("bare_beh"), &provider),
            BeamModuleInput::new(Atom::known("bare_impl"), &impl_beam),
        ],
        &no_library,
    )
    .expect("check stripped batch");
    assert!(
        summary.is_clean(),
        "stripped batch must not invent diagnostics: {:?}",
        summary.diagnostics
    );
    assert_eq!(
        summary.checked_behaviours, 0,
        "a provider without callback metadata is not a checked pair"
    );

    let verified = verify_and_stamp_modules(
        &[
            BeamModuleInput::new(Atom::known("bare_beh"), &provider),
            BeamModuleInput::new(Atom::known("bare_impl"), &impl_beam),
        ],
        &no_library,
    )
    .expect("verify stripped batch");
    let inputs: std::collections::BTreeMap<&str, &[u8]> = [
        ("bare_beh", provider.as_slice()),
        ("bare_impl", impl_beam.as_slice()),
    ]
    .into_iter()
    .collect();
    for m in &verified.modules {
        assert!(
            !m.spec_verified,
            "{} has no debug metadata and must not be stamped",
            m.module.as_str()
        );
        assert!(
            !is_spec_verified(&m.beam_bytes).expect("inspect stripped bytes"),
            "{} must not carry the stamp",
            m.module.as_str()
        );
        assert_eq!(
            m.beam_bytes,
            inputs[m.module.as_str()],
            "an unstamped module with no state change must come back byte-identical"
        );
    }
}

#[test]
fn mixed_evidence_batch_stamps_only_inspected_modules() {
    let dir = TempDirGuard::new("mixed");
    let provider = compile_erlang(
        &dir.0,
        "mixed_beh.erl",
        r#"
-module(mixed_beh).
-callback run(term()) -> ok.
"#,
    );
    let impl_beam = compile_erlang_stripped(
        &dir.0,
        "mixed_impl.erl",
        r#"
-module(mixed_impl).
-behaviour(mixed_beh).
-export([run/1]).
-spec run(term()) -> ok.
run(_) -> ok.
"#,
    );

    let verified = verify_and_stamp_modules(
        &[
            BeamModuleInput::new(Atom::known("mixed_beh"), &provider),
            BeamModuleInput::new(Atom::known("mixed_impl"), &impl_beam),
        ],
        &no_library,
    )
    .expect("verify mixed batch");
    assert!(verified.summary.is_clean());
    let by_module: std::collections::BTreeMap<&str, bool> = verified
        .modules
        .iter()
        .map(|m| (m.module.as_str(), m.spec_verified))
        .collect();
    assert!(
        by_module["mixed_beh"],
        "provider has evidence and should be stamped"
    );
    assert!(
        !by_module["mixed_impl"],
        "impl was stripped and must not be stamped"
    );
}

#[test]
fn failed_recheck_removes_a_stale_verification_stamp() {
    let v1_dir = TempDirGuard::new("stale_v1");
    let v2_dir = TempDirGuard::new("stale_v2");
    let beh_v1 = compile_erlang(
        &v1_dir.0,
        "store_beh.erl",
        r#"
-module(store_beh).
-type key() :: binary().
-export_type([key/0]).
-callback fetch(key()) -> {ok, integer()} | error.
"#,
    );
    let impl_beam = compile_erlang(
        &v1_dir.0,
        "mem_store.erl",
        r#"
-module(mem_store).
-behaviour(store_beh).
-export([fetch/1]).
-spec fetch(store_beh:key()) -> {ok, non_neg_integer()} | error.
fetch(_Key) -> {ok, 1}.
"#,
    );

    // First run: impl is clean and stamped.
    let first = verify_and_stamp_modules(
        &[
            BeamModuleInput::new(Atom::known("store_beh"), &beh_v1),
            BeamModuleInput::new(Atom::known("mem_store"), &impl_beam),
        ],
        &no_library,
    )
    .expect("initial clean run");
    let stamped_impl = first
        .modules
        .iter()
        .find(|m| m.module.as_str() == "mem_store")
        .expect("impl output");
    assert!(stamped_impl.spec_verified);
    assert!(is_spec_verified(&stamped_impl.beam_bytes).expect("stamp present"));

    // Second run against a stricter behaviour revision of the same provider:
    // the impl now fails, and its previously stamped bytes must lose the
    // stale marker instead of shipping `spec_verified == false` alongside a
    // true stamp.
    let beh_v2 = compile_erlang(
        &v2_dir.0,
        "store_beh.erl",
        r#"
-module(store_beh).
-type key() :: binary().
-export_type([key/0]).
-callback fetch(key()) -> {ok, pos_integer()}.
"#,
    );
    let second = verify_and_stamp_modules(
        &[
            BeamModuleInput::new(Atom::known("store_beh"), &beh_v2),
            BeamModuleInput::new(Atom::known("mem_store"), &stamped_impl.beam_bytes.clone()),
        ],
        &no_library,
    )
    .expect("recheck against stricter callback");
    assert!(!second.summary.is_clean(), "mismatch must be reported");
    let rechecked = second
        .modules
        .iter()
        .find(|m| m.module.as_str() == "mem_store")
        .expect("impl output");
    assert!(!rechecked.spec_verified);
    assert!(
        !is_spec_verified(&rechecked.beam_bytes).expect("inspect rechecked bytes"),
        "a failed recheck must not retain the earlier true stamp"
    );
}

#[test]
fn stamping_is_idempotent_and_never_rewrites_unchanged_state() {
    let dir = TempDirGuard::new("idempotent_stamp");
    let beh_beam = compile_erlang(
        &dir.0,
        "idem_beh.erl",
        r#"
-module(idem_beh).
-callback run(term()) -> ok.
"#,
    );
    let impl_beam = compile_erlang(
        &dir.0,
        "idem_impl.erl",
        r#"
-module(idem_impl).
-behaviour(idem_beh).
-export([run/1]).
-spec run(term()) -> ok.
run(_) -> ok.
"#,
    );

    // First run stamps both modules.
    let first = verify_and_stamp_modules(
        &[
            BeamModuleInput::new(Atom::known("idem_beh"), &beh_beam),
            BeamModuleInput::new(Atom::known("idem_impl"), &impl_beam),
        ],
        &no_library,
    )
    .expect("first stamping run");
    assert!(first.modules.iter().all(|m| m.spec_verified));
    let beh_stamped = &first
        .modules
        .iter()
        .find(|m| m.module.as_str() == "idem_beh")
        .expect("beh output")
        .beam_bytes;
    assert_ne!(
        beh_stamped.as_slice(),
        beh_beam.as_slice(),
        "first run stamps"
    );

    // Second run over the already stamped bytes: byte-identical outputs,
    // no re-encode.
    let second = verify_and_stamp_modules(
        &[
            BeamModuleInput::new(Atom::known("idem_beh"), beh_stamped),
            BeamModuleInput::new(
                Atom::known("idem_impl"),
                &first
                    .modules
                    .iter()
                    .find(|m| m.module.as_str() == "idem_impl")
                    .expect("impl output")
                    .beam_bytes,
            ),
        ],
        &no_library,
    )
    .expect("idempotent re-run");
    assert!(second.summary.is_clean());
    assert!(second.modules.iter().all(|m| m.spec_verified));
    for m in &second.modules {
        let input = first
            .modules
            .iter()
            .find(|o| o.module == m.module)
            .expect("first-run output")
            .beam_bytes
            .clone();
        assert_eq!(
            m.beam_bytes, input,
            "an already stamped clean module must come back byte-identical"
        );
    }
}

#[test]
fn a_failing_never_stamped_module_returns_its_input_bytes() {
    let dir = TempDirGuard::new("unstamped_fail");
    let beh_beam = compile_erlang(
        &dir.0,
        "strict_beh.erl",
        r#"
-module(strict_beh).
-callback run(term()) -> ok.
"#,
    );
    let bad_impl = compile_erlang(
        &dir.0,
        "strict_impl.erl",
        r#"
-module(strict_impl).
-behaviour(strict_beh).
-export([run/1]).
-spec run(term()) -> error.
run(_) -> error.
"#,
    );

    let verified = verify_and_stamp_modules(
        &[
            BeamModuleInput::new(Atom::known("strict_beh"), &beh_beam),
            BeamModuleInput::new(Atom::known("strict_impl"), &bad_impl),
        ],
        &no_library,
    )
    .expect("verify failing unstamped batch");
    let impl_out = verified
        .modules
        .iter()
        .find(|m| m.module.as_str() == "strict_impl")
        .expect("impl output");
    assert!(!impl_out.spec_verified);
    assert_eq!(
        impl_out.beam_bytes,
        bad_impl.as_slice(),
        "a failing module that never carried a stamp must come back byte-identical"
    );
}

#[test]
fn empty_domain_diagnostics_name_their_clause() {
    let dir = TempDirGuard::new("empty_clauses");
    let beam = compile_erlang(
        &dir.0,
        "empty_clauses.erl",
        r#"
-module(empty_clauses).
-export([g/1]).
-spec g(none()) -> ok;
        (none()) -> ok.
g(X) -> X.
"#,
    );
    let summary = check_beam_modules(
        &[BeamModuleInput::new(Atom::known("empty_clauses"), &beam)],
        &no_library,
    )
    .expect("check empty-domain spec");
    let msgs: Vec<&str> = summary
        .diagnostics
        .iter()
        .filter(|d| d.kind == SpecDiagnosticKind::EmptySpecDomain)
        .map(|d| d.message.as_str())
        .collect();
    assert!(
        msgs.iter().any(|m| m.contains("clause 1 argument 1")),
        "clause 1 diagnostic missing: {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("clause 2 argument 1")),
        "clause 2 diagnostic missing: {msgs:?}"
    );
}

#[test]
fn unresolved_remote_diagnostics_name_their_occurrence() {
    let dir = TempDirGuard::new("remote_occurrence");
    let beam = compile_erlang(
        &dir.0,
        "two_unresolved.erl",
        r#"
-module(two_unresolved).
-export([h/1]).
-spec h(unknown_mod:foo()) ->
    unknown_mod:bar().
h(X) -> X.
"#,
    );
    let summary = check_beam_modules(
        &[BeamModuleInput::new(Atom::known("two_unresolved"), &beam)],
        &no_library,
    )
    .expect("check unresolved remote types");
    let mut msgs: Vec<&str> = summary
        .diagnostics
        .iter()
        .filter(|d| d.kind == SpecDiagnosticKind::UnresolvedRemoteType)
        .map(|d| d.message.as_str())
        .collect();
    msgs.sort_unstable();
    assert_eq!(msgs.len(), 2, "both occurrences must be reported: {msgs:?}");
    assert_ne!(
        msgs[0], msgs[1],
        "occurrences on different lines must be distinguishable: {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("line 4")),
        "argument occurrence position missing: {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("line 5")),
        "result occurrence position missing: {msgs:?}"
    );
}

#[test]
fn deep_concrete_leaf_facts_survive_the_widening_cutoff() {
    let dir = TempDirGuard::new("deep_widen");
    // Leaf sits at depth 17 (17 nested wrappers). Widening used to cut off
    // at depth 16 and collapse the enclosing tuple to top, so two clauses
    // differing only in that leaf widened to identical shapes and the
    // union-collapse fallback accepted a partition violation.
    let ok_shape = deep_nested_tuple("ok", 17);
    let error_shape = deep_nested_tuple("error", 17);
    let beh_beam = compile_erlang(
        &dir.0,
        "deep_beh.erl",
        &format!(
            r#"
-module(deep_beh).
-callback f(integer()) -> {ok_shape};
           (binary())  -> {error_shape}.
"#
        ),
    );
    let bad_impl = compile_erlang(
        &dir.0,
        "deep_impl_bad.erl",
        &format!(
            r#"
-module(deep_impl_bad).
-behaviour(deep_beh).
-export([f/1]).
-spec f(integer() | binary()) -> {error_shape}.
f(_) -> error.
"#
        ),
    );

    let summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("deep_beh"), &beh_beam),
            BeamModuleInput::new(Atom::known("deep_impl_bad"), &bad_impl),
        ],
        &no_library,
    )
    .expect("check deep-type callback");
    assert!(
        summary.diagnostics.iter().any(|d| {
            d.module.as_str() == "deep_impl_bad"
                && d.function.as_str() == "f"
                && d.kind == SpecDiagnosticKind::CallbackSpecMismatch
        }),
        "a concrete leaf past any depth must keep its facts: {:?}",
        summary.diagnostics
    );
}

#[test]
fn deep_concrete_union_facts_survive_the_widening_cutoff() {
    let dir = TempDirGuard::new("deep_union");
    // The discriminating union sits at depth 16. Widening used to collapse
    // it to top, accepting a third atom outside the declared domain.
    let domain = deep_nested_tuple("ok | error", 16);
    let outside = deep_nested_tuple("banana", 16);
    let beh_beam = compile_erlang(
        &dir.0,
        "deep_union_beh.erl",
        &format!(
            r#"
-module(deep_union_beh).
-callback u(integer()) -> {domain}.
"#
        ),
    );
    let bad_impl = compile_erlang(
        &dir.0,
        "deep_union_impl.erl",
        &format!(
            r#"
-module(deep_union_impl).
-behaviour(deep_union_beh).
-export([u/1]).
-spec u(integer()) -> {outside}.
u(_) -> banana.
"#
        ),
    );

    let summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("deep_union_beh"), &beh_beam),
            BeamModuleInput::new(Atom::known("deep_union_impl"), &bad_impl),
        ],
        &no_library,
    )
    .expect("check deep-union callback");
    assert!(
        summary.diagnostics.iter().any(|d| {
            d.module.as_str() == "deep_union_impl"
                && d.function.as_str() == "u"
                && d.kind == SpecDiagnosticKind::CallbackSpecMismatch
        }),
        "a concrete union past any depth must keep its members: {:?}",
        summary.diagnostics
    );
}

#[test]
fn deep_zero_arity_user_type_facts_survive_the_widening_cutoff() {
    let dir = TempDirGuard::new("deep_alias");
    // Zero-arity local aliases sit at depth 16. Widening used to collapse
    // them to top, accepting the wrong alias for the integer partition.
    let good_shape = deep_nested_tuple("good()", 16);
    let bad_shape = deep_nested_tuple("bad()", 16);
    let beh_beam = compile_erlang(
        &dir.0,
        "deep_alias_beh.erl",
        &format!(
            r#"
-module(deep_alias_beh).
-type good() :: ok.
-type bad() :: error.
-callback v(integer()) -> {good_shape};
           (binary())  -> {bad_shape}.
"#
        ),
    );
    let bad_impl = compile_erlang(
        &dir.0,
        "deep_alias_impl.erl",
        &format!(
            r#"
-module(deep_alias_impl).
-behaviour(deep_alias_beh).
-type bad() :: error.
-export([v/1]).
-spec v(integer() | binary()) -> {bad_shape}.
v(_) -> error.
"#
        ),
    );

    let summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("deep_alias_beh"), &beh_beam),
            BeamModuleInput::new(Atom::known("deep_alias_impl"), &bad_impl),
        ],
        &no_library,
    )
    .expect("check deep-alias callback");
    assert!(
        summary.diagnostics.iter().any(|d| {
            d.module.as_str() == "deep_alias_impl"
                && d.function.as_str() == "v"
                && d.kind == SpecDiagnosticKind::CallbackSpecMismatch
        }),
        "a zero-arity alias past any depth must keep its identity: {:?}",
        summary.diagnostics
    );
}

#[test]
fn exported_otp_stdlib_types_resolve_with_their_provider_outside_the_batch() {
    let dir = TempDirGuard::new("otp_remote");
    // Every identity below is declared and exported by OTP 29.1.2 modules
    // that are not part of the checked batch: erlang:dynamic/0 and
    // erlang:record/0 (intrinsic self-referential markers), the exported
    // opaques erlang:prepared_code/0, erlang:dist_handle/0,
    // maps:iterator/2, binary:cp/0, erl_anno:anno/0,
    // ets:compiled_match_spec/0, qlc:query_handle/0, and the transparent
    // dets:tab_name/0.
    let beam = compile_erlang(
        &dir.0,
        "otp_remote_types.erl",
        r#"
-module(otp_remote_types).
-export([covers/1]).
-spec covers(
    erlang:dynamic() | erlang:record() | erlang:prepared_code() | erlang:dist_handle()
  | maps:iterator(term(), term()) | binary:cp() | erl_anno:anno()
  | ets:compiled_match_spec() | qlc:query_handle() | dets:tab_name()
) -> ok.
covers(_) -> ok.
"#,
    );
    let control = compile_erlang(
        &dir.0,
        "still_unresolved.erl",
        r#"
-module(still_unresolved).
-export([h/1]).
-spec h(no_such_mod:no_type()) -> ok.
h(X) -> X.
"#,
    );

    let summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("otp_remote_types"), &beam),
            BeamModuleInput::new(Atom::known("still_unresolved"), &control),
        ],
        &no_library,
    )
    .expect("check exported OTP stdlib remote types");
    let unresolved: Vec<&str> = summary
        .diagnostics
        .iter()
        .filter(|d| d.kind == SpecDiagnosticKind::UnresolvedRemoteType)
        .map(|d| d.message.as_str())
        .collect();
    assert!(
        unresolved.iter().all(|m| m.contains("no_such_mod")),
        "exported OTP stdlib types must resolve with their provider outside \
         the batch, unexpected diagnostics: {unresolved:?}"
    );
    assert!(
        !unresolved.is_empty(),
        "the unknown control reference must stay unresolved"
    );
}

#[test]
fn corpus_opaque_and_external_exported_types_resolve_outside_the_batch() {
    let dir = TempDirGuard::new("otp_more_remote");
    // Exported `-opaque`s of covered corpus modules (verified against the
    // pinned OTP 29.1.2 sources).
    let corpus = compile_erlang(
        &dir.0,
        "otp_more_types.erl",
        r#"
-module(otp_more_types).
-export([covers/1]).
-spec covers(
    code:prepared_code() | erlang:nif_resource() | erlang:processes_iter_ref()
  | gb_sets:iter(term()) | gb_trees:iter(term(), term())
  | gen_event:request_id() | gen_event:request_id_collection()
  | gen_server:reply_tag() | gen_server:request_id() | gen_server:request_id_collection()
  | gen_statem:reply_tag() | gen_statem:request_id() | gen_statem:request_id_collection()
  | io_lib:continuation() | rand:exro928_state() | rand:exrop_state()
  | rand:exs1024_state() | rand:exs64_state() | rand:exsplus_state()
  | sys:dbg_opt() | timer:tref()
) -> ok.
covers(_) -> ok.
"#,
    );
    // Exported types of OTP providers outside the corpus that generated
    // signatures reference.
    let external = compile_erlang(
        &dir.0,
        "otp_external_types.erl",
        r#"
-module(otp_external_types).
-export([covers/1]).
-spec covers(
    erl_eval:binding_struct() | erl_parse:abstract_expr() | erl_parse:abstract_form()
  | erl_parse:error_info() | erl_scan:error_info() | erl_scan:options()
  | erl_scan:tokens_result() | gen_sctp:assoc_id() | gen_sctp:option()
  | gen_sctp:option_name() | gen_sctp:option_value() | gen_tcp:option()
  | gen_tcp:option_name() | gen_tcp:pktoptions_value() | gen_udp:option()
  | gen_udp:option_name() | logger_handler:config() | logger_handler:id()
  | logger_handler:olp_config() | socket:sockaddr() | socket:sockaddr_in6()
  | socket:socket() | zstd:compress_parameters() | zstd:decompress_parameters()
) -> ok.
covers(_) -> ok.
"#,
    );
    let control = compile_erlang(
        &dir.0,
        "still_unresolved_too.erl",
        r#"
-module(still_unresolved_too).
-export([h/1]).
-spec h(socket:no_such_sock_type()) -> ok.
h(X) -> X.
"#,
    );

    let summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("otp_more_types"), &corpus),
            BeamModuleInput::new(Atom::known("otp_external_types"), &external),
            BeamModuleInput::new(Atom::known("still_unresolved_too"), &control),
        ],
        &no_library,
    )
    .expect("check corpus opaque and external exported types");
    let unresolved: Vec<&str> = summary
        .diagnostics
        .iter()
        .filter(|d| d.kind == SpecDiagnosticKind::UnresolvedRemoteType)
        .map(|d| d.message.as_str())
        .collect();
    assert!(
        unresolved.iter().all(|m| m.contains("no_such_sock_type")),
        "every listed identity must resolve outside the batch: {unresolved:?}"
    );
    assert!(!unresolved.is_empty(), "the control must stay unresolved");
}

#[test]
fn remote_types_resolve_against_library_modules_outside_the_batch() {
    let dir = TempDirGuard::new("library_remote");
    let beam = compile_elixir(
        &dir.0,
        "greeter.ex",
        r#"
defmodule Greeter do
  @spec greet(String.t(), Inspect.Opts.t()) :: String.t()
  def greet(name, _opts), do: "hello " <> name
end
"#,
        "Elixir.Greeter",
    );
    let inputs = [BeamModuleInput::new(Atom::known("Elixir.Greeter"), &beam)];

    let unresolved = check_beam_modules(&inputs, &no_library).expect("check without library");
    let unresolved: Vec<&str> = unresolved
        .diagnostics
        .iter()
        .filter(|d| d.kind == SpecDiagnosticKind::UnresolvedRemoteType)
        .map(|d| d.message.as_str())
        .collect();
    assert!(
        unresolved
            .iter()
            .any(|m| m.contains("Elixir.Inspect.Opts:t/0")),
        "without the library the remote type stays unresolved: {unresolved:?}"
    );

    let elixir_ebin = ElixirInstallation::discover()
        .expect("pinned Elixir installation")
        .root()
        .join("lib/elixir/ebin");
    let library =
        |module: &Atom| fs::read(elixir_ebin.join(format!("{}.beam", module.as_str()))).ok();
    let summary = check_beam_modules(&inputs, &library).expect("check with the Elixir library");
    assert!(summary.is_clean(), "{:?}", summary.diagnostics);
}

#[test]
fn remote_library_type_bodies_lower_for_callback_compat_and_emptiness() {
    let dir = TempDirGuard::new("library_body_lowering");
    let lib_beam = compile_erlang(
        &dir.0,
        "lib_types.erl",
        r#"
-module(lib_types).
-export_type([str_alias/0, empty_alias/0]).
-type str_alias() :: binary().
-type empty_alias() :: none().
-type private_only() :: integer().
-export([keep/1]).
-spec keep(private_only()) -> ok.
keep(_) -> ok.
"#,
    );
    let beh_beam = compile_erlang(
        &dir.0,
        "beh_str.erl",
        r#"
-module(beh_str).
-callback format(any()) -> binary().
"#,
    );
    let impl_beam = compile_erlang(
        &dir.0,
        "impl_str.erl",
        r#"
-module(impl_str).
-behaviour(beh_str).
-export([format/1]).
-spec format(any()) -> lib_types:str_alias().
format(_) -> <<"ok">>.
"#,
    );
    let empty_beam = compile_erlang(
        &dir.0,
        "uses_empty_lib_type.erl",
        r#"
-module(uses_empty_lib_type).
-export([dead/1, private_use/1]).
-spec dead(lib_types:empty_alias()) -> ok.
dead(_) -> ok.
-spec private_use(lib_types:private_only()) -> ok.
private_use(_) -> ok.
"#,
    );

    let library = |module: &Atom| {
        if module.as_str() == "lib_types" {
            Some(lib_beam.clone())
        } else {
            None
        }
    };

    // 1. Implementation returning `lib_types:str_alias()` satisfies `-callback format(any()) -> binary()`.
    let cb_summary = check_beam_modules(
        &[
            BeamModuleInput::new(Atom::known("impl_str"), &impl_beam),
            BeamModuleInput::new(Atom::known("beh_str"), &beh_beam),
        ],
        &library,
    )
    .expect("check behaviour + impl with library");
    assert!(
        cb_summary.is_clean(),
        "lib_types:str_alias() == binary() must satisfy callback: {:?}",
        cb_summary.diagnostics
    );

    // 2. Uninhabited remote library alias triggers EmptySpecDomain, and unexported private type stays UnresolvedRemoteType.
    let empty_summary = check_beam_modules(
        &[BeamModuleInput::new(
            Atom::known("uses_empty_lib_type"),
            &empty_beam,
        )],
        &library,
    )
    .expect("check empty + private library types");
    assert!(
        empty_summary
            .diagnostics
            .iter()
            .any(|d| d.kind == SpecDiagnosticKind::EmptySpecDomain && d.function.as_str() == "dead"),
        "expected EmptySpecDomain for lib_types:empty_alias(), got: {:?}",
        empty_summary.diagnostics
    );
    assert!(
        empty_summary.diagnostics.iter().any(|d| {
            d.kind == SpecDiagnosticKind::UnresolvedRemoteType
                && d.function.as_str() == "private_use"
        }),
        "expected UnresolvedRemoteType for unexported lib_types:private_only(), got: {:?}",
        empty_summary.diagnostics
    );
}
