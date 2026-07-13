//! End-to-end: real, widely-used hex packages built from source and driven
//! through their PUBLIC APIs under DREAM, differential against the same driver
//! under system Elixir (which runs the packages' real C NIFs).
//!
//! This is the "does the actual package RUN on DREAM" proof the v0.7 NO-SURPRISES
//! bar demands -- not a re-implementation of the packages' crypto, but the
//! shipped `.beam` (and, on the oracle side, the shipped C NIF) executing:
//!
//! - `:bcrypt_elixir` 3.3.2 -- `Bcrypt.hash_pwd_salt` / `Bcrypt.verify_pass`.
//!   DREAM shadows `Elixir.Bcrypt.Base`'s `bcrypt_nif` with its native kernel.
//! - `:argon2_elixir` 4.1.3 -- `Argon2.hash_pwd_salt` / `Argon2.verify_pass`.
//!   DREAM shadows `Elixir.Argon2.Base`'s `argon2_nif`.
//! - `:pbkdf2_elixir` 2.3.1 -- pure Elixir over `:crypto` (no NIF).
//! - `:jose` -- JWT (HS256 / RS256 / ES256) over `:crypto` / `:public_key`.
//!
//! ## Why this caught a real bug
//!
//! Before the `try_intercept_password_nif` fall-through fix, this driver
//! FAILED on DREAM: `Bcrypt.hash_pwd_salt` calls `Bcrypt.Base.gen_salt/2` (an
//! ordinary Elixir helper in the same module as the NIF stubs) by an external
//! `call_ext`; the intercept's "recognised module, unrecognised function"
//! branch raised `{password_nif_not_loaded, {Bcrypt.Base, gen_salt, 2}, ...}`
//! before any NIF stub was reached. The same premature intercept broke
//! `:argon2_elixir` and the entirely-pure-Elixir `:pbkdf2_elixir`. The existing
//! `dreamvm-bif-password` unit test drove `BifTable::dispatch` directly and so
//! never exercised the interp intercept -- exactly the layer this e2e covers.
//! The fix makes the intercept fall through for non-registered MFAs; the
//! wrapper's LOCAL call into the real NIF stub is served natively by the IR
//! lower pass (`nif_start` -> `NifStartBifIntercept`).
//!
//! ## Why `#[ignore]`
//!
//! It shells out to `mix deps.get` (network -> hex.pm) + `mix deps.compile`
//! (a C toolchain builds `bcrypt_nif.so` / `argon2_nif.so`) then runs the
//! driver under two VMs -- tens of seconds and network-dependent, which flakes
//! under parallel build load. It is the regression lock for the intercept fix;
//! run it explicitly on a quiet host:
//!
//! ```text
//! cargo test -p dreamvm-cli --test dream_hex_nif_packages_e2e -- --ignored --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

mod support;
use support::{dream_bin, mise_elixir_root, mise_otp_root, result_lines};

/// The mix project source: a `mix.exs` pinning the four packages plus the
/// `drive.exs` that exercises their public APIs and emits `tag|value` lines.
const MIX_EXS: &str = r#"defmodule NifPkg.MixProject do
  use Mix.Project
  def project, do: [app: :nifpkg, version: "0.1.0", elixir: "~> 1.16", deps: deps()]
  def application, do: [extra_applications: [:crypto, :public_key]]
  defp deps, do: [
    {:bcrypt_elixir, "~> 3.0"},
    {:argon2_elixir, "~> 4.0"},
    {:pbkdf2_elixir, "~> 2.0"},
    {:jose, "~> 1.11"}
  ]
end
"#;

const DRIVE_EXS: &str = r##"emit = fn tag, val -> IO.puts("#{tag}|#{val}") end

# bcrypt_elixir: Elixir.Bcrypt.Base NIF -> DREAM native kernel.
h = Bcrypt.hash_pwd_salt("correct horse battery staple")
emit.("bcrypt_prefix", String.slice(h, 0, 4))
emit.("bcrypt_verify_ok", Bcrypt.verify_pass("correct horse battery staple", h))
emit.("bcrypt_verify_bad", Bcrypt.verify_pass("wrong", h))
# KAT: a reference $2b$ hash (password "correctbatteryhorsestapler") that must
# verify under both the real NIF and DREAM's native kernel.
emit.("bcrypt_kat", Bcrypt.verify_pass("correctbatteryhorsestapler",
  "$2b$04$EGdrhbKUv8Oc9vGiXX0HQOxSg445d458Muh7DAHskb6QbtCvdxcie"))

# argon2_elixir: Elixir.Argon2.Base NIF -> DREAM native kernel.
a = Argon2.hash_pwd_salt("correct horse battery staple")
emit.("argon2_prefix", String.slice(a, 0, 9))
emit.("argon2_verify_ok", Argon2.verify_pass("correct horse battery staple", a))
emit.("argon2_verify_bad", Argon2.verify_pass("wrong", a))
emit.("argon2_kat", Argon2.verify_pass("password",
  "$argon2id$v=19$m=32,t=3,p=4$c29tZXNhbHQ$uwzICj5nEUlSaRVBjG7v52G7GdXS1WegF3A+DOpqsFw"))

# pbkdf2_elixir: pure Elixir over :crypto.
p = Pbkdf2.hash_pwd_salt("correct horse battery staple")
emit.("pbkdf2_prefix", String.slice(p, 0, 8))
emit.("pbkdf2_verify_ok", Pbkdf2.verify_pass("correct horse battery staple", p))
emit.("pbkdf2_verify_bad", Pbkdf2.verify_pass("wrong", p))

# jose: JWT over :crypto / :public_key. HS256 with a fixed key is deterministic.
jwk = JOSE.JWK.from_oct("my-256-bit-secret-key-for-hs256!")
{_, tok} = JOSE.JWS.sign(jwk, "the-payload", %{"alg" => "HS256"}) |> JOSE.JWS.compact()
emit.("jose_hs256_token", tok)
{ok, _, _} = JOSE.JWS.verify(jwk, tok)
emit.("jose_hs256_verify", ok)
rsk = JOSE.JWK.generate_key({:rsa, 2048})
{_, rtok} = JOSE.JWS.sign(rsk, "rsa-payload", %{"alg" => "RS256"}) |> JOSE.JWS.compact()
{rok, _, _} = JOSE.JWS.verify(rsk, rtok)
emit.("jose_rs256_verify", rok)
esk = JOSE.JWK.generate_key({:ec, "P-256"})
{_, etok} = JOSE.JWS.sign(esk, "ec-payload", %{"alg" => "ES256"}) |> JOSE.JWS.compact()
{eok, _, _} = JOSE.JWS.verify(esk, etok)
emit.("jose_es256_verify", eok)
"##;

fn tempdir(label: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-{label}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Run a command with the mise OTP + Elixir toolchain on PATH, in `cwd`, with a
/// generous timeout. Returns combined stdout+stderr.
fn run(cmd: &mut Command, cwd: &Path, otp: &Path, elixir: &Path) -> (bool, String) {
    let path = format!(
        "{}/bin:{}/bin:{}",
        otp.display(),
        elixir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = cmd
        .current_dir(cwd)
        .env("PATH", path)
        .env("MIX_ENV", "prod")
        .env("HEX_HTTP_TIMEOUT", "120")
        .output()
        .expect("spawn mix/vm command");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), combined)
}

/// The `-pa deps` args for every built dep ebin under `_build/prod/lib/*/ebin`.
fn code_path_args(proj: &Path) -> Vec<String> {
    let mut args = Vec::new();
    let lib = proj.join("_build/prod/lib");
    if let Ok(entries) = std::fs::read_dir(&lib) {
        for e in entries.flatten() {
            let ebin = e.path().join("ebin");
            if ebin.is_dir() {
                args.push("-pa".to_string());
                args.push(ebin.display().to_string());
            }
        }
    }
    args
}

/// The real `:bcrypt_elixir` / `:argon2_elixir` / `:pbkdf2_elixir` / `:jose`
/// packages, built from source, run on DREAM and produce output byte-identical
/// to system Elixir running the packages' real C NIFs. Regression lock for the
/// `try_intercept_password_nif` fall-through fix.
#[test]
#[ignore = "builds hex packages from source (network + C toolchain); run on a quiet host with --ignored"]
fn dream_runs_real_hex_nif_packages() {
    let (Some(otp), Some(elixir)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!("skip: requires mise OTP 29.0.1 + Elixir");
        return;
    };
    let proj = tempdir("nifpkg-e2e");
    std::fs::write(proj.join("mix.exs"), MIX_EXS).expect("write mix.exs");
    std::fs::write(proj.join("drive.exs"), DRIVE_EXS).expect("write drive.exs");

    // Build: local.hex / local.rebar (idempotent), deps.get, deps.compile.
    for args in [
        vec!["local.hex", "--force"],
        vec!["local.rebar", "--force"],
        vec!["deps.get"],
        vec!["deps.compile"],
    ] {
        let (ok, out) = run(Command::new("mix").args(&args), &proj, &otp, &elixir);
        assert!(ok, "mix {args:?} failed:\n{out}");
    }

    let pa = code_path_args(&proj);

    // Oracle: system Elixir with the real compiled NIFs.
    let (ok_sys, sys_out) = run(
        Command::new("elixir").args(&pa).arg("drive.exs"),
        &proj,
        &otp,
        &elixir,
    );
    assert!(ok_sys, "system elixir driver failed:\n{sys_out}");
    let sys = result_lines(&sys_out);

    // DREAM: native NIF shadow for bcrypt/argon2; native crypto for pbkdf2/jose.
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd.arg("elixir").args(&pa).arg("drive.exs");
    dream_cmd.env("DREAM_OTP_ROOT", &otp);
    dream_cmd.env("DREAM_ELIXIR_ROOT", &elixir);
    dream_cmd.env("RUST_LOG", "off");
    let (ok_dream, dream_out) = run(&mut dream_cmd, &proj, &otp, &elixir);
    let _ = std::fs::remove_dir_all(&proj);
    assert!(ok_dream, "dreamvm elixir driver failed:\n{dream_out}");
    let dream = result_lines(&dream_out);

    // Sanity: the oracle actually ran the packages (hashes produced + verified).
    assert!(
        sys.iter().any(|l| l == "bcrypt_prefix|$2b$")
            && sys.iter().any(|l| l == "bcrypt_verify_ok|true")
            && sys.iter().any(|l| l == "argon2_prefix|$argon2id")
            && sys.iter().any(|l| l == "pbkdf2_verify_ok|true")
            && sys.iter().any(|l| l == "jose_hs256_verify|true"),
        "system Elixir oracle did not run the packages as expected:\n{sys_out}"
    );

    assert_eq!(
        dream, sys,
        "DREAM diverged from system Elixir on the real hex packages -- a package \
         that does not run (or a hash/verify that disagrees) is a v0.7 \
         NO-SURPRISES violation"
    );
}
