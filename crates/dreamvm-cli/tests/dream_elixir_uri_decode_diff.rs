//! Differential pin for Elixir's `URI` percent-decoding on DREAM vs the pinned
//! OTP 29.0.1 + Elixir 1.20.0-rc.6.
//!
//! ## The `bs_match` / `get_tail` position regression this guards
//!
//! Elixir's `URI.decode/1`, `URI.decode_www_form/1` and `URI.decode_query/1`
//! all route through `URI.unpercent/3`, whose `%XX` clause compiles to a
//! `bs_match` command list that:
//!
//!   1. peels the leading `?%` byte off the match context, then
//!   2. runs a `get_tail` command to bind the remaining bits as `tail`, then
//!   3. CONTINUES reading the SAME match context register with a standalone
//!      `bs_get_integer2` to extract the two hex digits.
//!
//! OTP's `get_tail` builds the tail sub-bitstring from `start..end` WITHOUT
//! advancing `start` (`erts_build_sub_bitstring`; `get_bs_get_tail_shared` in
//! the JIT). DREAM's `bs_match` `GetTail` command advanced the committed
//! context to the end of the binary, so the follow-on `bs_get_integer2` read
//! from end-of-input, failed, and `unpercent` fell through to its `else`
//! branch -- leaving every `%XX` escape un-decoded. `URI.decode("a%20b")`
//! returned `"a%20b"` instead of `"a b"`.
//!
//! The standalone `bs_get_tail` opcode already had this fix (the "P0 HTTP/2
//! fix" in `dreamvm-interp::dispatch::binary::get_tail`); the `bs_match`
//! command-list form of `get_tail` did not. The `dreamvm-interp` unit test
//! `bs_match_get_tail_then_read_preserves_position` pins the interp invariant;
//! this differential pins the end-to-end Elixir-level contract.
//!
//! ## Why `#[ignore]`
//!
//! Each run boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP
//! reference. Run explicitly with `cargo test -p dreamvm-cli --test
//! dream_elixir_uri_decode_diff -- --ignored`.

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

/// Each line prints `label => inspect(value)`. Every entry exercises the
/// `unpercent` `get_tail`-then-continue bytecode path through a different
/// `URI` entry point so a regression in that interp path shows up loud.
const BATTERY: &str = r#"
defmodule B do
  def t(label, fun) do
    res = inspect(fun.(), limit: :infinity, printable_limit: :infinity)
    IO.puts(label <> " => " <> res)
  end
end

# URI.decode/1 -- the rfc3986 unpercent path
B.t("decode.space", fn -> URI.decode("a%20b") end)
B.t("decode.slash", fn -> URI.decode("foo%2Fbar") end)
B.t("decode.upper", fn -> URI.decode("%41%42%43") end)
B.t("decode.lower", fn -> URI.decode("%6a") end)
B.t("decode.mixed", fn -> URI.decode("p%2Fa%2Bb") end)
B.t("decode.trailing", fn -> URI.decode("end%20") end)
B.t("decode.leading", fn -> URI.decode("%20end") end)
B.t("decode.bad_hex", fn -> URI.decode("%zz") end)
B.t("decode.truncated", fn -> URI.decode("%2") end)
B.t("decode.plain", fn -> URI.decode("nothing") end)
B.t("decode.utf8", fn -> URI.decode("caf%C3%A9") |> String.to_charlist() end)

# URI.decode_www_form/1 -- unpercent with `+`-as-space
B.t("www.space", fn -> URI.decode_www_form("a+b") end)
B.t("www.amp", fn -> URI.decode_www_form("a%26b") end)
B.t("www.mixed", fn -> URI.decode_www_form("x+y%3Dz") end)
B.t("www.truncated", fn -> URI.decode_www_form("%2") end)

# URI.decode_query/1 -- decode through the pair splitter
B.t("query.basic", fn -> URI.decode_query("a=%41&b=%42") end)
B.t("query.plus", fn -> URI.decode_query("a=x+y") end)
B.t("query.escaped_key", fn -> URI.decode_query("a%2Fb=1") end)
B.t("query.repeated", fn -> URI.decode_query("k=%31&k=%32") end)
"#;

#[test]
#[ignore = "boots the full Elixir runtime on DREAM (~1.5s); run with --ignored"]
fn elixir_uri_decode_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: elixir_uri_decode_matches_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };

    let script_path = std::env::temp_dir().join(format!(
        "dream_elixir_uri_decode_{}.exs",
        std::process::id()
    ));
    std::fs::write(&script_path, BATTERY).expect("write battery .exs");

    // Reference: pinned OTP + Elixir.
    let mut sys = Command::new(elixir_root.join("bin").join("elixir"));
    sys.arg(&script_path)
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
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));
    let _ = std::fs::remove_file(&script_path);

    assert!(
        !actual.timed_out,
        "dream elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dream elixir stderr:\n{}", actual.stderr);

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM URI-decode output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
