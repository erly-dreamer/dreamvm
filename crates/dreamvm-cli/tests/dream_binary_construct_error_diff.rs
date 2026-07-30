//! Differential sweep of runtime binary-construction error messages on DREAM
//! vs the pinned OTP 29.0.1 + Elixir 1.20.0-rc.6.
//!
//! When a `<<...>>` segment is given a value of the wrong type, a bad size, a
//! sub-byte source, or a source shorter than the segment, C BEAM raises a
//! `badarg` carrying an EEP-54 `error_info` map on the top stack frame:
//!
//! ```erlang
//! #{cause => {Segment, Type, Error, Value},
//!   function => format_bs_fail, module => erl_erts_errors}
//! ```
//!
//! OTP's `erl_erts_errors:format_bs_fail/2` reads that `cause` and renders
//! "construction of binary failed: segment N of type 'T': <reason>" -- the
//! message every Elixir/Erlang program sees on a failed binary build. DREAM
//! previously raised a bare `badarg` with no `error_info`, so the same failure
//! rendered the generic "argument error".
//!
//! The fix (dreamvm-interp `bs_create_bin` dispatch + dreamvm-term
//! `BinaryBuilder`) attaches the `cause` tuple; since DREAM runs OTP's own
//! `erl_erts_errors.beam`, the formatter then produces the message byte-for-
//! byte with C BEAM. This battery pins that contract across every cause shape:
//! the segment `Type` atom (integer / binary / float / utf8 / utf16 / utf32),
//! the `Error` atom (type / size / unit / short), the offending `Value`, and
//! -- critically -- the source-level segment number, which the compiler bakes
//! into each segment and which survives literal-segment merging
//! (`<<"prefix", 1, 2, X::binary>>` reports segment 4 for a bad `X` even though
//! the merged bytecode holds only two segments).
//!
//! ## Runtime
//!
//! Each run boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP
//! reference, so this test is slower than the small launcher checks.

mod support;

use support::{elixir_root, otp_root};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// PATH front-loaded with the selected OTP and Elixir installations.
///
/// `bin/elixir` resolves `erl` from PATH, so the matching OTP bin directory
/// must come first. Release preflight verifies both selected versions against
/// `mise.toml`; this helper prevents the child process from switching to an
/// unrelated ambient installation.
fn oracle_path(otp_root: &Path, elixir_root: &Path) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![otp_root.join("bin"), elixir_root.join("bin")];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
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

/// Each line prints `label ||| Exception.message(e)` for a deliberately-bad
/// binary construction. `P.opaque/1` defeats the compiler's compile-time
/// segment checks so the failure happens at runtime (where the `error_info` is
/// attached), matching how a real bad runtime value reaches `bs_create_bin`.
const BATTERY: &str = r#"
defmodule P do
  def opaque(x), do: x
  def m(label, fun) do
    res = try do
      fun.()
      "NO_RAISE"
    rescue
      e -> Exception.message(e)
    end
    IO.puts(label <> " ||| " <> res)
  end
end

# type errors, one per segment Type atom
P.m("integer_type", fn -> x = P.opaque(:a); <<x::integer-size(8)>> end)
P.m("binary_type_atom", fn -> x = P.opaque(:error); <<"a", x::binary>> end)
P.m("binary_type_int", fn -> x = P.opaque(5); <<x::binary>> end)
P.m("float_type", fn -> x = P.opaque(:f); <<x::float>> end)
P.m("float_from_int_atom", fn -> x = P.opaque(3.5); <<x::integer>> end)
P.m("utf8_type", fn -> x = P.opaque(:notcp); <<x::utf8>> end)
P.m("utf16_type", fn -> x = P.opaque(:bad); <<x::utf16>> end)
P.m("utf32_type", fn -> x = P.opaque(:bad); <<x::utf32>> end)

# size errors (bad size operand: negative or non-integer)
P.m("size_neg", fn -> s = P.opaque("hi"); <<s::binary-size(P.opaque(-1))>> end)
P.m("size_atom", fn -> s = P.opaque("hi"); <<s::binary-size(P.opaque(:bad))>> end)
P.m("int_size_atom", fn -> x = P.opaque(5); <<x::integer-size(P.opaque(:bs))>> end)

# unit error (sub-byte source in a /binary segment) and short error
P.m("unit_subbyte", fn -> acc = P.opaque(<<1::1>>); <<acc::binary, 0>> end)
P.m("short", fn -> x = P.opaque("ab"); <<x::binary-size(P.opaque(100))>> end)

# segment numbering: a bad segment after earlier good segments, and after
# merged literals (the compiler folds "prefix", 1, 2 into one string segment,
# but OTP -- and now DREAM -- still report the source-level segment number).
P.m("seg3", fn -> a = "x"; b = "y"; c = P.opaque(:z); <<a::binary, b::binary, c::binary>> end)
P.m("seg_after_merge", fn -> x = P.opaque(:bad); <<"prefix", 1, 2, x::binary>> end)
"#;

#[test]
fn binary_construct_errors_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let script_path = support::tempfile("binary-construct-error", ".exs", BATTERY);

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
    // The DREAM half takes about 14 seconds in isolation but has exceeded
    // 40 seconds under the eight-way CLI subprocess lane in a full sweep.
    // Keep the child bound below nextest's 180-second whole-test watchdog.
    let actual = run_bounded(dream, Duration::from_secs(120));

    assert!(
        !actual.timed_out,
        "dreamvm elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dreamvm elixir stderr:\n{}", actual.stderr);

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM binary-construction error output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
