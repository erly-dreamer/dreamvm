//! Differential sweep of Elixir `File` copy operations on DREAM vs the pinned
//! OTP 29.0.1 + Elixir 1.20.0-rc.6.
//!
//! ## The `File.cp` regression this guards
//!
//! Elixir's `File.cp/2,3` (and therefore `File.cp!`, `File.cp_r`) opens the
//! destination with the `{Filename, [:exclusive]}` tuple form of
//! `:file.copy/2` (`lib/elixir/lib/file.ex` `do_cp_file/4`). DREAM's interp
//! intercepts `file:copy/2,3` with a bare-filename -> bare-filename fast path;
//! that fast path previously fed the `{Name, Opts}` tuple straight into
//! `prim_file:read_file/1`, which returns `{error, badarg}`. The result: EVERY
//! `File.cp` / `File.cp!` / `File.cp_r` raised or returned `{:error, :badarg}`
//! where OTP copies the file -- a silent BEAM divergence in a surface that is
//! in every mix task, release build, and CLI tool.
//!
//! OTP's `file:copy_int/3` accepts each of Source/Destination as a bare
//! filename, an open-file Pid, a `#file_descriptor{}`, or a `{Filename, Modes}`
//! tuple. The fix makes DREAM's intercept fall through to `file.beam` for any
//! non-bare-filename argument (matching the existing Pid fall-through), so the
//! real `copy_int` machinery (file_server open + `prim_file:copy/3`) drives the
//! `{Name, Opts}` form. The `dispatch_file_bif_copy*_tuple_*` unit tests in
//! `dreamvm-interp` pin the intercept decision; this differential pins the
//! end-to-end Elixir-level contract.
//!
//! ## Encoding discipline
//!
//! Both VMs run with `ELIXIR_ERL_OPTIONS=+fnu` (matching the other
//! `dream_elixir_*_diff` batteries) so standard_io is `latin1` on both and the
//! `inspect`-rendered output is byte-identical.
//!
//! ## Why `#[ignore]`
//!
//! Each run boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP
//! reference. Run explicitly with
//! `cargo test -p dreamvm-cli --test dream_elixir_file_ops_diff -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn mise_elixir_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/elixir/1.20.0-rc.6-otp-29");
    root.join("lib")
        .join("elixir")
        .join("ebin")
        .is_dir()
        .then_some(root)
}

/// PATH pinned to the explicit OTP 29.0.1 + Elixir 1.20.0-rc.6 install bins.
///
/// The pinned `bin/elixir` resolves `erl` from PATH (ERL_EXEC="erl"), so the
/// oracle must front-load the pinned `erl`. Without this the oracle silently
/// inherits whatever `erl`/`elixir` the ambient mise context resolves -- and
/// `mise exec elixir` from outside the project tree falls back to a GLOBAL
/// default (Elixir 1.19.4 / OTP 28), the WRONG oracle. Pin explicitly so no
/// ambient-PATH drift can swap the reference version under us.
fn oracle_path(otp_root: &Path, elixir_root: &Path) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![otp_root.join("bin"), elixir_root.join("bin")];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

/// The File-copy battery. Each VM gets its OWN scratch dir (passed as argv[0])
/// so the two runs never share filesystem state. Every probe prints
/// `label => inspect(value)`; paths are stripped to basenames so the absolute
/// scratch-dir prefix does not leak into the compared output.
const BATTERY: &str = r#"
[base | _] = System.argv()
src = Path.join(base, "src.txt")
File.write!(src, "the quick brown fox\n")

t = fn label, fun ->
  res = try do
    inspect(fun.(), limit: :infinity)
  rescue
    e -> "RAISE " <> inspect(e.__struct__)
  end
  IO.puts(label <> " => " <> res)
end

# :file.copy with the {Name, Opts} tuple forms the fix targets (the exact
# shapes File.cp uses internally).
t.("copy_str_to_tuple_excl", fn -> :file.copy(src, {Path.join(base, "a.txt"), [:exclusive]}) end)
t.("copy_tuple_to_str", fn -> :file.copy({src, [:read]}, Path.join(base, "b.txt")) end)
t.("copy_tuple_to_tuple", fn -> :file.copy({src, [:read]}, {Path.join(base, "c.txt"), [:write]}) end)
t.("copy_tuple_empty_opts", fn -> :file.copy(src, {Path.join(base, "d.txt"), []}) end)
# bare-filename fast path stays correct
t.("copy_plain", fn -> :file.copy(src, Path.join(base, "e.txt")) end)
# :file.copy/3 with a byte cap through the tuple form
t.("copy_tuple_capped", fn -> :file.copy(src, {Path.join(base, "f.txt"), []}, 3) end)

# Elixir File.cp / cp! / cp_r (all route through the tuple form above)
t.("File.cp", fn -> File.cp(src, Path.join(base, "cp.txt")) end)
t.("File.cp_content", fn -> File.read!(Path.join(base, "cp.txt")) end)
t.("File.cp!", fn -> File.cp!(src, Path.join(base, "cpb.txt")) end)
t.("File.cp_overwrite", fn ->
  d = Path.join(base, "ow.txt")
  File.write!(d, "old contents that are longer\n")
  File.cp!(src, d)
  File.read!(d)
end)
t.("File.cp_enoent", fn -> File.cp(Path.join(base, "nope.txt"), Path.join(base, "x.txt")) end)
t.("File.cp_bang_enoent", fn -> File.cp!(Path.join(base, "nope.txt"), Path.join(base, "y.txt")) end)

# File.cp_r over a directory tree
t.("File.cp_r_status", fn ->
  d = Path.join(base, "tree")
  File.mkdir_p!(Path.join(d, "sub"))
  File.write!(Path.join(d, "top.txt"), "top\n")
  File.write!(Path.join(d, "sub/deep.txt"), "deep\n")
  File.cp_r(d, Path.join(base, "tree_copy")) |> elem(0)
end)
t.("File.cp_r_top", fn -> File.read!(Path.join(base, "tree_copy/top.txt")) end)
t.("File.cp_r_deep", fn -> File.read!(Path.join(base, "tree_copy/sub/deep.txt")) end)
"#;

#[test]
#[ignore = "boots the full Elixir runtime on DREAM (~1.5s); run with --ignored"]
fn elixir_file_copy_battery_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: elixir_file_copy_battery_matches_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };

    let script_path = std::env::temp_dir().join(format!(
        "dream_elixir_file_ops_battery_{}.exs",
        std::process::id()
    ));
    std::fs::write(&script_path, BATTERY).expect("write battery .exs");

    // Per-engine scratch dirs: the two runs must not share filesystem state
    // (an `:exclusive` open would otherwise see the other VM's file).
    let otp_scratch =
        std::env::temp_dir().join(format!("dream_fileops_otp_{}", std::process::id()));
    let dream_scratch =
        std::env::temp_dir().join(format!("dream_fileops_dream_{}", std::process::id()));
    std::fs::create_dir_all(&otp_scratch).expect("otp scratch");
    std::fs::create_dir_all(&dream_scratch).expect("dream scratch");

    // Reference: pinned OTP + Elixir.
    let mut sys = Command::new(elixir_root.join("bin").join("elixir"));
    sys.arg(&script_path)
        .arg(&otp_scratch)
        .env("PATH", oracle_path(&otp_root, &elixir_root))
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(!reference.timed_out, "system elixir timed out");
    assert_eq!(
        reference.code, 0,
        "system elixir stderr:\n{}",
        reference.stderr
    );

    // DREAM consuming the same pinned Elixir ebins.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("elixir")
        .arg(&script_path)
        .arg(&dream_scratch)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));

    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_dir_all(&otp_scratch);
    let _ = std::fs::remove_dir_all(&dream_scratch);

    assert!(
        !actual.timed_out,
        "dream elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dream elixir stderr:\n{}", actual.stderr);

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM Elixir File-copy output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
