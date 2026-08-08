//! Differential sweep of the crypto-backed web primitives on DREAM vs the
//! pinned OTP 29.0.5 + Elixir 1.20.2: `Plug.Crypto` (sign/verify,
//! encrypt/decrypt, `MessageVerifier`, `MessageEncryptor`, `KeyGenerator`
//! PBKDF2, `secure_compare`, `non_executable_binary_to_term`), `Phoenix.Token`,
//! and single-node `Phoenix.PubSub` delivery.
//!
//! These modules sign/verify session cookies, CSRF tokens, LiveView tokens, and
//! channel messages -- security-critical, and they exercise DREAM's crypto BIFs
//! (`:crypto.pbkdf2_hmac`, `:crypto.mac`, AES-256-GCM via
//! `:crypto.crypto_one_time_aead`), the base64url codec, and
//! `:erlang.binary_to_term`'s `:safe` term-decode guard through a REAL consumer
//! rather than a synthetic harness.
//!
//! ## Two contracts, two shapes
//!
//! 1. **In-process battery (`selfcheck`).** Byte-exact derivations (PBKDF2 over
//!    fixed inputs, the deterministic `MessageVerifier` HMAC token), the
//!    error-shape surface (`{:error, :invalid}` / `{:error, :expired}` / `:error`
//!    / `ArgumentError` raises), and the single-node PubSub delivery flow. Both
//!    VMs must print byte-identical stdout.
//!
//! 2. **Cross-VM interop (`sign` -> `verify`).** The real-world contract: a token
//!    DREAM signs/encrypts must VERIFY on OTP, and vice versa, for the SAME
//!    secret. This is where a subtle GCM auth-tag, PBKDF2, HMAC, base64url, or
//!    term-encoding divergence surfaces that an in-process round-trip would hide
//!    (both sides would share the same bug). Run in BOTH directions.
//!
//! ## What `non_executable_binary_to_term` actually guards (verified vs OTP)
//!
//! `:safe` rejects creating new atoms and rejects funs (an `ArgumentError`), but
//! a pid is a valid term and is decoded, NOT rejected -- the guard is about
//! executable/unbounded-atom payloads, not identity terms. The battery pins this
//! exact OTP behaviour rather than the (incorrect) "no-pids" folklore.
//!
//! ## Fixtures
//!
//! The `plug_crypto`, `phoenix`, and `phoenix_pubsub` ebins come from the
//! committed `acceptance/phoenix_app` fixture's `_build/prod/lib` tree (built by
//! `just acceptance-fixtures` per ADR 0010; gitignored, not in VCS). Absent the
//! built tree or reference toolchain, the test skips.
//!
//! ## Runtime
//!
//! Each run boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP
//! reference several times for the cross-VM legs, so it is slower than the
//! small launcher checks.

mod support;

use support::{TempFile, elixir_root, otp_root, tempfile};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Locate `plug_crypto`, `phoenix`, and `phoenix_pubsub` ebins under the
/// acceptance Phoenix app's `_build/prod/lib/` tree. Returns `None` if any of
/// the three is missing (run `just acceptance-fixtures` first).
fn crypto_ebins() -> Option<Vec<PathBuf>> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lib = manifest
        .join("../../acceptance/phoenix_app/_build/prod/lib")
        .canonicalize()
        .ok()?;
    let ebins: Vec<PathBuf> = ["plug_crypto", "phoenix", "phoenix_pubsub"]
        .iter()
        .map(|dep| lib.join(dep).join("ebin"))
        .collect();
    ebins.iter().all(|e| e.is_dir()).then_some(ebins)
}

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

fn ebins_env(ebins: &[PathBuf]) -> String {
    ebins
        .iter()
        .map(|p| p.to_str().expect("utf-8 ebin path"))
        .collect::<Vec<_>>()
        .join(":")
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

/// Run the oracle `.exs` on the pinned OTP reference.
fn run_otp(script: &Path, args: &[&str], otp: &Path, elixir: &Path, ebins: &str) -> Run {
    let mut cmd = Command::new(elixir.join("bin").join("elixir"));
    cmd.arg(script)
        .args(args)
        .env("PATH", oracle_path(otp, elixir))
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("CRYPTO_EBINS", ebins);
    run_bounded(cmd, Duration::from_secs(60))
}

/// Run the oracle `.exs` on DREAM consuming the same pinned Elixir ebins.
fn run_dream(script: &Path, args: &[&str], otp: &Path, elixir: &Path, ebins: &str) -> Run {
    let mut cmd = Command::new(dream_bin());
    cmd.arg("elixir")
        .arg(script)
        .args(args)
        .env("DREAM_OTP_ROOT", otp)
        .env("DREAM_ELIXIR_ROOT", elixir)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("CRYPTO_EBINS", ebins)
        .env("RUST_LOG", "off");
    run_bounded(cmd, Duration::from_secs(120))
}

/// The oracle: a self-contained `.exs` exercising the full crypto-web surface.
///
/// `selfcheck` prints a deterministic battery (byte-exact derivations + error
/// shapes + PubSub delivery). `sign <path>` emits tokens this VM produced;
/// `verify <path>` reads + verifies them -- the cross-VM interop contract.
const ORACLE: &str = r#"
ebins = System.get_env("CRYPTO_EBINS", "") |> String.split(":", trim: true)
Enum.each(ebins, &Code.append_path/1)

# Plug.Crypto.sign/4 derives keys through an ETS cache owned by the
# :plug_crypto application; start it so the cache table exists.
{:ok, _} = Application.ensure_all_started(:plug_crypto)

secret = "this-is-a-very-very-long-secret-key-base-0123456789abcdef"
salt = "user salt"
sign_salt = "sign salt"
enc_salt = "enc salt"

hex = fn b -> Base.encode16(b, case: :lower) end

selfcheck = fn ->
  # --- KeyGenerator: PBKDF2 byte-exact ---
  k1 = Plug.Crypto.KeyGenerator.generate(secret, salt, iterations: 1000, length: 32, digest: :sha256)
  IO.puts("kdf.sha256.32.1000 => " <> hex.(k1))
  k2 = Plug.Crypto.KeyGenerator.generate(secret, salt, iterations: 1, length: 20, digest: :sha)
  IO.puts("kdf.sha.20.1 => " <> hex.(k2))
  k3 = Plug.Crypto.KeyGenerator.generate(secret, salt, iterations: 4096, length: 64, digest: :sha512)
  IO.puts("kdf.sha512.64.4096 => " <> hex.(k3))
  k4 = Plug.Crypto.KeyGenerator.generate("pw", "salt", iterations: 2, length: 16, digest: :sha256)
  IO.puts("kdf.short => " <> hex.(k4))

  # --- secure_compare (constant-time) ---
  IO.puts("seccmp.eq => " <> inspect(Plug.Crypto.secure_compare("abcabc", "abcabc")))
  IO.puts("seccmp.ne => " <> inspect(Plug.Crypto.secure_compare("abcabc", "abcabd")))
  IO.puts("seccmp.len => " <> inspect(Plug.Crypto.secure_compare("abc", "abcd")))
  IO.puts("seccmp.empty => " <> inspect(Plug.Crypto.secure_compare("", "")))

  # --- MessageVerifier: HMAC sign is deterministic -> byte-exact token ---
  mvkey = Plug.Crypto.KeyGenerator.generate(secret, sign_salt, length: 32)
  signed = Plug.Crypto.MessageVerifier.sign("hello payload", mvkey, :sha256)
  IO.puts("mv.sign.sha256 => " <> signed)
  IO.puts("mv.verify.ok => " <> inspect(Plug.Crypto.MessageVerifier.verify(signed, mvkey)))
  IO.puts("mv.verify.tampered => " <> inspect(Plug.Crypto.MessageVerifier.verify(signed <> "x", mvkey)))
  IO.puts("mv.verify.garbage => " <> inspect(Plug.Crypto.MessageVerifier.verify("not.a.token", mvkey)))

  # --- Plug.Crypto.sign/verify ---
  token = Plug.Crypto.sign(secret, sign_salt, {:user, 42, "data"})
  IO.puts("pc.verify.ok => " <> inspect(Plug.Crypto.verify(secret, sign_salt, token)))
  IO.puts("pc.verify.wrongsalt => " <> inspect(Plug.Crypto.verify(secret, "other salt", token)))
  IO.puts("pc.verify.tampered => " <> inspect(Plug.Crypto.verify(secret, sign_salt, token <> "z")))
  IO.puts("pc.verify.expired => " <> inspect(Plug.Crypto.verify(secret, sign_salt, token, max_age: -1)))
  IO.puts("pc.verify.maxage_ok => " <> inspect(Plug.Crypto.verify(secret, sign_salt, token, max_age: 1000)))

  # --- Plug.Crypto.encrypt/decrypt (AES-GCM, random IV) ---
  enc = Plug.Crypto.encrypt(secret, enc_salt, {:secret, [1, 2, 3]})
  IO.puts("pc.encrypt.roundtrip => " <> inspect(Plug.Crypto.decrypt(secret, enc_salt, enc)))
  IO.puts("pc.decrypt.wrongsalt => " <> inspect(Plug.Crypto.decrypt(secret, "bad", enc)))
  IO.puts("pc.decrypt.tampered => " <> inspect(Plug.Crypto.decrypt(secret, enc_salt, enc <> "z")))
  IO.puts("pc.decrypt.expired => " <> inspect(Plug.Crypto.decrypt(secret, enc_salt, enc, max_age: -1)))

  # --- MessageEncryptor (AES-GCM) ---
  ekey = Plug.Crypto.KeyGenerator.generate(secret, enc_salt, length: 32)
  skey = Plug.Crypto.KeyGenerator.generate(secret, sign_salt, length: 32)
  blob = Plug.Crypto.MessageEncryptor.encrypt("top secret", ekey, skey)
  IO.puts("me.roundtrip => " <> inspect(Plug.Crypto.MessageEncryptor.decrypt(blob, ekey, skey)))
  IO.puts("me.wrongkey => " <> inspect(Plug.Crypto.MessageEncryptor.decrypt(blob, :crypto.strong_rand_bytes(32), skey)))

  # --- non_executable_binary_to_term safety ---
  good = :erlang.term_to_binary({:ok, [1, 2, %{a: 1}], "str"})
  IO.puts("nebtt.good => " <> inspect(Plug.Crypto.non_executable_binary_to_term(good, [:safe])))
  funbin = :erlang.term_to_binary(fn x -> x + 1 end)
  rfun = try do
    Plug.Crypto.non_executable_binary_to_term(funbin, [:safe])
  rescue
    e -> "RAISE " <> inspect(e.__struct__)
  end
  IO.puts("nebtt.fun => " <> inspect(rfun))
  pidbin = :erlang.term_to_binary(self())
  rpid = try do
    Plug.Crypto.non_executable_binary_to_term(pidbin, [:safe])
  rescue
    e -> "RAISE " <> inspect(e.__struct__)
  end
  # a pid is a valid term and is NOT rejected by :safe (only funs are);
  # normalise the concrete pid number out so the line is VM-independent.
  IO.puts("nebtt.pid => " <> if(is_pid(rpid), do: "decoded-pid", else: inspect(rpid)))
  atombin = <<131, 100, 0, 11>> <> "zzznewatom1"
  ratom = try do
    Plug.Crypto.non_executable_binary_to_term(atombin, [:safe])
  rescue
    e -> "RAISE " <> inspect(e.__struct__)
  end
  IO.puts("nebtt.newatom => " <> inspect(ratom))

  # --- Phoenix.Token ---
  if Code.ensure_loaded?(Phoenix.Token) do
    ptok = Phoenix.Token.sign(secret, "user salt", 7)
    IO.puts("ptoken.verify.ok => " <> inspect(Phoenix.Token.verify(secret, "user salt", ptok, max_age: 1000)))
    IO.puts("ptoken.verify.expired => " <> inspect(Phoenix.Token.verify(secret, "user salt", ptok, max_age: -1)))
    IO.puts("ptoken.verify.tampered => " <> inspect(Phoenix.Token.verify(secret, "user salt", ptok <> "z", max_age: 1000)))
    IO.puts("ptoken.verify.wrongsalt => " <> inspect(Phoenix.Token.verify(secret, "bad", ptok, max_age: 1000)))
  else
    IO.puts("ptoken => SKIP (Phoenix.Token not loaded)")
  end

  # --- Phoenix.PubSub single-node delivery ---
  if Code.ensure_loaded?(Phoenix.PubSub) do
    {:ok, _} = :pg.start_link(Phoenix.PubSub)
    {:ok, _} = Phoenix.PubSub.Supervisor.start_link(name: :diff_pubsub, pool_size: 1)

    drain = fn -> receive do m -> m after 800 -> :none end end

    Phoenix.PubSub.subscribe(:diff_pubsub, "room:1")
    Phoenix.PubSub.broadcast(:diff_pubsub, "room:1", {:msg, "hi"})
    IO.puts("pubsub.broadcast => " <> inspect(drain.()))

    # broadcast_from self -> self excluded
    Phoenix.PubSub.subscribe(:diff_pubsub, "room:2")
    Phoenix.PubSub.broadcast_from(:diff_pubsub, self(), "room:2", {:bf, "x"})
    IO.puts("pubsub.bfrom.self => " <> inspect(drain.()))

    # broadcast_from a different sender -> self (a subscriber) delivered
    Phoenix.PubSub.broadcast_from(:diff_pubsub, spawn(fn -> :ok end), "room:2", {:bf, "y"})
    IO.puts("pubsub.bfrom.other => " <> inspect(drain.()))

    Phoenix.PubSub.unsubscribe(:diff_pubsub, "room:1")
    Phoenix.PubSub.broadcast(:diff_pubsub, "room:1", {:msg, "after-unsub"})
    IO.puts("pubsub.unsub => " <> inspect(drain.()))

    Phoenix.PubSub.subscribe(:diff_pubsub, "room:3")
    Phoenix.PubSub.local_broadcast(:diff_pubsub, "room:3", {:local, 1})
    IO.puts("pubsub.local => " <> inspect(drain.()))
  else
    IO.puts("pubsub => SKIP (Phoenix.PubSub not loaded)")
  end
end

emit_tokens = fn path ->
  pc_signed = Plug.Crypto.sign(secret, sign_salt, %{role: :admin, id: 99})
  pc_enc = Plug.Crypto.encrypt(secret, enc_salt, {:payload, [4, 5, 6]})
  mvkey = Plug.Crypto.KeyGenerator.generate(secret, sign_salt, length: 32)
  mv = Plug.Crypto.MessageVerifier.sign("cross-vm-mv", mvkey, :sha256)
  ekey = Plug.Crypto.KeyGenerator.generate(secret, enc_salt, length: 32)
  me = Plug.Crypto.MessageEncryptor.encrypt("cross-vm-me", ekey, mvkey)
  ptok = if Code.ensure_loaded?(Phoenix.Token), do: Phoenix.Token.sign(secret, "user salt", %{u: 1}), else: "none"
  data = %{pc_signed: pc_signed, pc_enc: pc_enc, mv: mv, me: me, ptok: ptok}
  File.write!(path, :erlang.term_to_binary(data))
  IO.puts("emitted => ok")
end

verify_tokens = fn path ->
  data = File.read!(path) |> :erlang.binary_to_term()
  IO.puts("x.pc_sign => " <> inspect(Plug.Crypto.verify(secret, sign_salt, data.pc_signed, max_age: 1000)))
  IO.puts("x.pc_enc => " <> inspect(Plug.Crypto.decrypt(secret, enc_salt, data.pc_enc, max_age: 1000)))
  mvkey = Plug.Crypto.KeyGenerator.generate(secret, sign_salt, length: 32)
  IO.puts("x.mv => " <> inspect(Plug.Crypto.MessageVerifier.verify(data.mv, mvkey)))
  ekey = Plug.Crypto.KeyGenerator.generate(secret, enc_salt, length: 32)
  IO.puts("x.me => " <> inspect(Plug.Crypto.MessageEncryptor.decrypt(data.me, ekey, mvkey)))
  if Code.ensure_loaded?(Phoenix.Token) and data.ptok != "none" do
    IO.puts("x.ptok => " <> inspect(Phoenix.Token.verify(secret, "user salt", data.ptok, max_age: 1000)))
  else
    IO.puts("x.ptok => SKIP")
  end
end

case System.argv() do
  ["selfcheck"] -> selfcheck.()
  ["sign", path] -> emit_tokens.(path)
  ["verify", path] -> verify_tokens.(path)
  other -> IO.puts("usage; got " <> inspect(other))
end
"#;

fn write_oracle() -> TempFile {
    tempfile("plug-crypto-oracle", ".exs", ORACLE)
}

/// Skip-guard: returns the resolved toolchain + ebins, or `None` when a
/// prerequisite is unavailable.
fn fixtures() -> Option<(PathBuf, PathBuf, Vec<PathBuf>)> {
    let otp = otp_root()?;
    let elixir = elixir_root()?;
    let Some(ebins) = crypto_ebins() else {
        eprintln!(
            "skip: plug_crypto/phoenix/phoenix_pubsub ebins not built. \
             Run `just acceptance-fixtures` first."
        );
        return None;
    };
    Some((otp, elixir, ebins))
}

/// The in-process battery: byte-exact derivations, error shapes, and the
/// single-node PubSub delivery flow must print byte-identical on both VMs.
#[test]
fn plug_crypto_pubsub_battery_matches_otp() {
    let Some((otp, elixir, ebins)) = fixtures() else {
        return;
    };
    let ebins_str = ebins_env(&ebins);
    let script = write_oracle();

    let reference = run_otp(&script, &["selfcheck"], &otp, &elixir, &ebins_str);
    assert!(!reference.timed_out, "OTP oracle timed out");
    assert_eq!(
        reference.code, 0,
        "OTP oracle stderr:\n{}",
        reference.stderr
    );

    let actual = run_dream(&script, &["selfcheck"], &otp, &elixir, &ebins_str);

    assert!(
        !actual.timed_out,
        "DREAM oracle timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "DREAM oracle stderr:\n{}", actual.stderr);

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM crypto-web battery diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}

/// The security-critical interop contract: a token one VM signs/encrypts must
/// verify on the OTHER, for the SAME secret. Run BOTH directions so neither a
/// DREAM-signs/OTP-verifies nor an OTP-signs/DREAM-verifies divergence hides.
#[test]
fn plug_crypto_cross_vm_token_interop() {
    let Some((otp, elixir, ebins)) = fixtures() else {
        return;
    };
    let ebins_str = ebins_env(&ebins);
    let script = write_oracle();

    // The expected verify output is the same regardless of who signed -- every
    // round-trip recovers the original term. Pin it once.
    const EXPECTED: &str = "x.pc_sign => {:ok, %{id: 99, role: :admin}}\n\
         x.pc_enc => {:ok, {:payload, [4, 5, 6]}}\n\
         x.mv => {:ok, \"cross-vm-mv\"}\n\
         x.me => {:ok, \"cross-vm-me\"}\n\
         x.ptok => {:ok, %{u: 1}}\n";

    // `File.write!/2` replaces an existing file, so closed RAII-owned files
    // preserve the producer contract while cleaning up on every assertion path.
    let dream_tok = tempfile("xvm-dream-token", ".bin", b"");
    let otp_tok = tempfile("xvm-otp-token", ".bin", b"");

    // Direction 1: DREAM signs -> OTP verifies.
    let d_sign = run_dream(
        &script,
        &["sign", dream_tok.to_str().unwrap()],
        &otp,
        &elixir,
        &ebins_str,
    );
    assert!(!d_sign.timed_out, "DREAM sign timed out");
    assert_eq!(d_sign.code, 0, "DREAM sign stderr:\n{}", d_sign.stderr);
    let o_verify = run_otp(
        &script,
        &["verify", dream_tok.to_str().unwrap()],
        &otp,
        &elixir,
        &ebins_str,
    );
    assert!(!o_verify.timed_out, "OTP verify timed out");
    assert_eq!(o_verify.code, 0, "OTP verify stderr:\n{}", o_verify.stderr);
    assert_eq!(
        o_verify.stdout, EXPECTED,
        "OTP failed to verify DREAM-signed tokens (security-critical interop break):\n{}",
        o_verify.stdout
    );

    // Direction 2: OTP signs -> DREAM verifies.
    let o_sign = run_otp(
        &script,
        &["sign", otp_tok.to_str().unwrap()],
        &otp,
        &elixir,
        &ebins_str,
    );
    assert!(!o_sign.timed_out, "OTP sign timed out");
    assert_eq!(o_sign.code, 0, "OTP sign stderr:\n{}", o_sign.stderr);
    let d_verify = run_dream(
        &script,
        &["verify", otp_tok.to_str().unwrap()],
        &otp,
        &elixir,
        &ebins_str,
    );

    assert!(!d_verify.timed_out, "DREAM verify timed out");
    assert_eq!(
        d_verify.code, 0,
        "DREAM verify stderr:\n{}",
        d_verify.stderr
    );
    assert_eq!(
        d_verify.stdout, EXPECTED,
        "DREAM failed to verify OTP-signed tokens (security-critical interop break):\n{}",
        d_verify.stdout
    );
}

/// An `on_load` hook may query the code path while its own load is in flight.
///
/// `crypto:on_load/0` (OTP `crypto.erl`) opens with `application:load(crypto)`,
/// which reaches `application_controller` and then `code:where_is_file/1`. Both
/// the load and that query travel through DREAM's code-operation lane, and the
/// lane used to serialize every operation behind the active one: the load could
/// not finish until its hook returned, and the hook could not return until the
/// query was answered. Every scheduler parked and the VM wedged at zero CPU
/// with no output and no timeout.
///
/// This is the smallest end-to-end statement of that invariant. It uses the
/// Erlang runner rather than Elixir because the wedge was never Elixir-specific
/// -- both runners hung, and only the arm that reaches this hook differed. Left
/// unguarded, any regression re-appears as a hang rather than a failure, which
/// is exactly what let the two differentials above look green while silently
/// skipped.
#[test]
fn on_load_hook_may_query_the_code_path_while_loading() {
    let Some(otp) = otp_root() else {
        return;
    };
    let mut cmd = Command::new(dream_bin());
    cmd.arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg("{module,crypto} = code:ensure_loaded(crypto), erlang:halt(43).")
        .env("DREAM_OTP_ROOT", &otp)
        .env("RUST_LOG", "off");
    let run = run_bounded(cmd, Duration::from_secs(60));
    assert!(
        !run.timed_out,
        "code:ensure_loaded(crypto) wedged: the on_load hook's code-path query \
         was starved behind its own load.\nstderr:\n{}",
        run.stderr
    );
    assert_eq!(
        run.code, 43,
        "code:ensure_loaded(crypto) did not return {{module, crypto}}.\n\
         stdout:\n{}\nstderr:\n{}",
        run.stdout, run.stderr
    );
}
