//! Acceptance: a `dreamvm` binary built with the `embedded-otp` feature
//! (default ON) boots with NO OTP install reachable on disk -- proving the
//! single-binary, self-contained boot path.
//!
//! ## What this asserts
//!
//! `dreamvm erl -noshell -eval ...` observes the embedded `erlang` wrapper as
//! preloaded and executes it when:
//!   - `DREAM_OTP_ROOT` is UNSET, and
//!   - no working `erl` is on PATH (so the legacy mise/system discovery has
//!     nothing to find), and
//!   - no `--otp-root` is passed.
//!
//! With those three conditions the only OTP source is the embedded blob; a
//! clean preloaded-wrapper transcript means kernel/stdlib/etc. loaded from
//! memory and the interpreted boot sequence ran end to end. If the binary had
//! silently fallen back to a
//! disk install, hiding `erl` from PATH would not change the outcome -- the
//! point is that here there is nothing on disk to fall back to.
//!
//! ## `#[ignore]`
//!
//! Like the sibling `dream_erl_smoke` acceptance tests, this spawns the real
//! daemon binary and is gated behind `--ignored` / `just acceptance` so it does
//! not flake under parallel `cargo test` load. It additionally requires the
//! binary to have been built with the `embedded-otp` feature; when that feature
//! is off the test skips cleanly (the embed is absent by design).

#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Output};

/// Run the embedded boot with a sanitised environment (no `DREAM_OTP_ROOT`, a
/// PATH that carries no `erl`) and return the combined stdout/stderr + status.
fn run_embedded_boot(bin: &std::path::Path) -> (String, std::process::ExitStatus) {
    let out = Command::new(bin)
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(
            "io:format(\"PRELOADED|~p~n\", \
             [{code:which(erlang),code:ensure_loaded(erlang),\
               erlang:garbage_collect(self())}]),halt(0).",
        )
        // A clean env: keep only HOME/TERM, force a PATH with no `erl`, and make
        // sure DREAM_OTP_ROOT / DREAM_EMBED_OTP_ROOT cannot leak in.
        .env_clear()
        .env(
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/root".into()),
        )
        .env("TERM", "dumb")
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("spawn dreamvm erl");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (combined, out.status)
}

/// True when this `dreamvm` binary carries an embedded OTP set. Probed by
/// running the embedded boot with no disk OTP: a build WITHOUT the feature
/// prints the "this build has no embedded OTP" usage error and exits non-zero,
/// which we detect so the test can skip cleanly rather than fail.
fn binary_has_embedded_otp(combined: &str, status: &std::process::ExitStatus) -> bool {
    !status.success() && combined.contains("no embedded OTP")
}

#[test]
#[ignore = "daemon-spawn; requires the embedded-otp feature; run via `cargo test -- --ignored` or `just acceptance`"]
fn embedded_otp_boots_with_no_disk_otp() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());

    let (combined, status) = run_embedded_boot(&bin);

    if binary_has_embedded_otp(&combined, &status) {
        eprintln!(
            "skip: embedded_otp_boots_with_no_disk_otp -- this binary was built \
             --no-default-features (no embedded OTP). Build with the default \
             `embedded-otp` feature to exercise the self-contained boot."
        );
        return;
    }

    assert!(
        status.success(),
        "embedded boot exited non-zero ({status:?}); output:\n{combined}"
    );
    assert!(
        combined.contains("PRELOADED|{preloaded,{module,erlang},true}"),
        "embedded `dreamvm erl -noshell -eval` must report and execute the \
         preloaded erlang wrapper using the embedded OTP set (no disk OTP \
         reachable); output:\n{combined}"
    );
}

fn counterfactual_boot(
    bin: &std::path::Path,
    log: &std::path::Path,
    image_enabled: bool,
) -> Output {
    let eval = r#"Mods=[application,code,erl_eval,file,lists,maps],
Meta=[{M,code:which(M),M:module_info(md5)} || M <- Mods],
Closure=(fun(X)->X+1 end)(41),
Stack=try (fun()->erlang:error(counterfactual) end)()
      catch error:counterfactual:S -> [{M,F} || {M,F,_,_} <- S] end,
{ok,Cwd}=file:get_cwd(),
Compressed=iolist_to_binary(zlib:compress(<<"boot-image">>)),
io:format("~0p~n",[{Meta,Closure,Stack,is_list(Cwd),byte_size(Compressed)}]),halt(0)."#;
    let mut command = Command::new(bin);
    no_disk_otp_env(&mut command)
        .env(
            "DREAM_LOG",
            "dreamvm_code_server::load=trace,dreamvm_code_server::boot_image=debug",
        )
        .env("DREAM_LOG_FORMAT", "json")
        .env("DREAM_LOG_FILE", log)
        .args(["erl", "-noshell", "-eval", eval]);
    if image_enabled {
        command.env("DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE", "1");
    }
    command.output().expect("spawn boot-image counterfactual")
}

fn admission_modules(log: &std::path::Path, admission: &str) -> Vec<String> {
    std::fs::read_to_string(log)
        .expect("read boot-image diagnostic log")
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|event| {
            let fields = event.get("fields")?;
            if event.get("target")?.as_str()? == "dreamvm_code_server::load"
                && fields.get("message")?.as_str()? == "module prepared"
                && fields.get("admission")?.as_str()? == admission
            {
                fields.get("module")?.as_str().map(str::to_owned)
            } else {
                None
            }
        })
        .collect()
}

/// The stock executable's production raw-archive path produces the same
/// observable boot result as the internal image-enabled comparison. The
/// enabled trace proves that `erl_eval` came from the accepted image before
/// executing the closure and projected stacktrace; `zlib:compress/1` adds a
/// stable real native-backed observation.
#[test]
#[ignore = "daemon-spawn; requires the embedded-otp feature; run via `cargo test -- --ignored` or `just acceptance`"]
fn embedded_boot_image_and_raw_counterfactual_have_the_same_transcript() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());
    if skip_if_no_embedded_otp(&bin) {
        return;
    }
    let scratch = tempfile::TempDir::new().unwrap();
    let enabled_log = scratch.path().join("enabled.jsonl");
    let disabled_log = scratch.path().join("disabled.jsonl");
    let enabled = counterfactual_boot(&bin, &enabled_log, true);
    let disabled = counterfactual_boot(&bin, &disabled_log, false);

    assert!(
        enabled.status.success(),
        "enabled boot failed: {:?}",
        enabled.status
    );
    assert!(
        disabled.status.success(),
        "disabled boot failed: {:?}",
        disabled.status
    );
    assert_eq!(
        enabled.stdout, disabled.stdout,
        "same-binary boot transcript diverged"
    );
    assert_eq!(
        enabled.stderr, disabled.stderr,
        "same-binary boot diagnostics diverged"
    );
    assert!(
        admission_modules(&enabled_log, "accepted")
            .iter()
            .any(|module| module == "erl_eval"),
        "enabled boot did not accept erl_eval from the image"
    );
    assert!(admission_modules(&disabled_log, "accepted").is_empty());
    assert!(
        admission_modules(&disabled_log, "not_considered")
            .iter()
            .any(|module| module == "erl_eval"),
        "disabled boot did not prepare erl_eval from raw BEAM"
    );
}

/// Apply the sanitised, no-disk-OTP environment to `cmd` (no `DREAM_OTP_ROOT`,
/// a PATH with no `erl`), so the embedded set is the only OTP source.
fn no_disk_otp_env(cmd: &mut Command) -> &mut Command {
    cmd.env_clear()
        .env(
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/root".into()),
        )
        .env("TERM", "dumb")
        .env("PATH", "/usr/bin:/bin")
}

/// Skip the calling test (returning `true`) when this binary has no embedded
/// OTP (a `--no-default-features` build), so the suite is a clean no-op there.
fn skip_if_no_embedded_otp(bin: &std::path::Path) -> bool {
    let (combined, status) = run_embedded_boot(bin);
    if binary_has_embedded_otp(&combined, &status) {
        eprintln!("skip: this binary was built --no-default-features (no embedded OTP)");
        return true;
    }
    false
}

/// `erlc` resolves `-include_lib("kernel/include/file.hrl")` from the EMBEDDED
/// set (no disk OTP) and compiles a real `.beam`. The include resolves via
/// `code:lib_dir(kernel)` -> the virtual embedded root + `file:open`, which is
/// served from the in-memory blob. RED before include/ was packed (the record
/// was undefined); GREEN after.
#[test]
#[ignore = "daemon-spawn; requires the embedded-otp feature; run via `cargo test -- --ignored` or `just acceptance`"]
fn embedded_erlc_resolves_include_lib() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());
    if skip_if_no_embedded_otp(&bin) {
        return;
    }

    let scratch = tempfile::TempDir::new().unwrap();
    let src = scratch.path().join("inc_probe.erl");
    // `tuple_size(#file_info{})` exercises the record from kernel/include/file.hrl
    // without depending on `record_info/2` (which DREAM's erlc does not fold).
    std::fs::write(
        &src,
        b"-module(inc_probe).\n\
          -include_lib(\"kernel/include/file.hrl\").\n\
          -export([rec_size/0]).\n\
          rec_size() -> tuple_size(#file_info{}).\n",
    )
    .unwrap();

    let out = no_disk_otp_env(&mut Command::new(&bin))
        .arg("erlc")
        .arg(&src)
        .current_dir(scratch.path())
        .output()
        .expect("spawn dreamvm erlc");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "embedded erlc exited non-zero ({:?}); the `-include_lib` header must \
         resolve from the embedded set. Output:\n{combined}",
        out.status
    );
    assert!(
        scratch.path().join("inc_probe.beam").is_file(),
        "embedded erlc must write inc_probe.beam (the kernel/include/file.hrl \
         header read from the embedded blob). Output:\n{combined}"
    );
}

/// `code:priv_dir(App)` resolves to the embedded virtual path and a file under
/// it reads back -- proving `priv/` data is served from the embedded set. RED
/// before priv/ was packed (enoent); GREEN after.
#[test]
#[ignore = "daemon-spawn; requires the embedded-otp feature; run via `cargo test -- --ignored` or `just acceptance`"]
fn embedded_priv_dir_file_reads_back() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());
    if skip_if_no_embedded_otp(&bin) {
        return;
    }

    // `common_test` ships `priv/ct_default.css`; resolve priv_dir + read it
    // through both `file:read_file` and `erl_prim_loader:get_file`.
    let eval = "PD=code:priv_dir(common_test),\
                F=filename:join(PD,\"ct_default.css\"),\
                {ok,B}=file:read_file(F),\
                {ok,B2,_}=erl_prim_loader:get_file(F),\
                io:format(\"PRIV ~p ~p~n\",[byte_size(B),byte_size(B2)]),halt(0).";
    let out = no_disk_otp_env(&mut Command::new(&bin))
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(eval)
        .output()
        .expect("spawn dreamvm erl");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success() && combined.contains("PRIV "),
        "code:priv_dir + file:read_file/erl_prim_loader:get_file must read a \
         priv/ file from the embedded set; output:\n{combined}"
    );
}

/// `file:copy/2` with a *bare filename* source inside the embedded set copies
/// it out, matching every other read path.
///
/// This is the exact shape `ct_logs` uses: before Common Test will start it
/// copies four `priv` assets (`ct_default.css` and three jQuery scripts) into
/// the log directory. The sibling test above passes with `file:read_file` and
/// `erl_prim_loader:get_file`, which is precisely why this gap survived --
/// `code:lib_dir`, `filelib:is_regular`, `file:open`, `file:read_file`, and
/// even `file:copy/2` between two already-open handles all resolved the
/// embedded path, while the bare-filename copy opened its source with a raw
/// `File::open` that cannot see the archive and answered `enoent`. The
/// observable cost was that `ct:run_test/1` could not run at all on a
/// self-contained executable.
#[test]
#[ignore = "daemon-spawn; requires the embedded-otp feature; run via `cargo test -- --ignored` or `just acceptance`"]
fn embedded_priv_file_copies_out_by_filename() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());
    let dest = std::env::temp_dir().join(format!("dream-embedded-copy-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dest);

    let eval = format!(
        "Src=filename:join([code:lib_dir(common_test),\"priv\",\"ct_default.css\"]),\
         Dst=filename:join(\"{}\",\"ct_default.css\"),\
         R=file:copy(Src,Dst),\
         io:format(\"COPY ~p ~p~n\",[R,filelib:is_regular(Dst)]),halt(0).",
        dest.display()
    );
    let out = no_disk_otp_env(&mut Command::new(&bin))
        .args(["erl", "-noshell", "-eval", &eval])
        .output()
        .expect("spawn dreamvm erl");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&dest);

    assert!(
        combined.contains("COPY {ok,") && combined.contains("true"),
        "file:copy/2 must resolve an embedded-archive source by filename and \
         write a real destination; output:\n{combined}"
    );
}
