//! Differential + regression test for the `net_adm:names/0` resolver-port gap.
//!
//! ## The bug this guards (traced 2026-06-20)
//!
//! `net_adm:names/0` resolves the local host and queries `epmd` for the Erlang
//! nodes registered there:
//!
//! ```text
//! net_adm:names()            (net_adm.erl:133)
//!   -> net_adm:localhost()   -> inet:gethostname()        [DREAM-intercepted]
//!   -> erl_epmd:names(Host)  (net_adm.erl:160)
//!        -> getepmdbyname(Host, infinity)                 (erl_epmd.erl:206)
//!             -> inet:gethostbyname(Host, Family, Timeout) (erl_epmd.erl:152)
//! ```
//!
//! The last hop is the *exported arity-3* `inet:gethostbyname/3`. OTP's default
//! resolver `lookup` is `[native]`, which routes that through the
//! `inet_gethost_native` external port program. DREAM ships no such port.
//!
//! DREAM already intercepted `gethostbyname/1,2` and the internal
//! `gethostbyname_tm/3`, but NOT the public `gethostbyname/3`. The catch: the
//! BIF dispatch only fires on a cross-module `call_ext`. `gethostbyname/3`'s
//! body makes a *local* call to `gethostbyname_tm/3` (`inet.erl:2583`), which
//! does NOT hit the intercept -- so the local call ran the real bytecode and
//! crashed `{could_not_start_server,inet_gethost_native}`. `erl_epmd`/`net_adm`
//! call `gethostbyname/3` as a `call_ext`, so intercepting the public arity-3
//! BIF directly closes the crash. See `crates/dreamvm-bif-inet/src/udp.rs`.
//!
//! ## What is asserted (and why the negative for `names/0`)
//!
//! - `inet:gethostbyname("127.0.0.1", inet, infinity)` and the bad-family
//!   `{error,einval}` are deterministic on any box -- byte-compared against OTP.
//! - `net_adm:names/0` resolution and the downstream `epmd` query depend on the
//!   host's resolver domain config and whether `epmd` is running with nodes
//!   registered, so its exact value is NOT host-stable. The *filed symptom* was
//!   a crash, so this test asserts the precise negative: `names/0` must NOT
//!   crash with `{could_not_start_server, inet_gethost_native}`. (The residual
//!   boot-config domain default and the `epmd` TCP round-trip are documented in
//!   the backlog; see the `net_adm:names` entry.)
//!
//! Skips when the mise-pinned OTP is not installed (CI without `mise install`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// The probe script. The `gethostbyname/3` lines are deterministic and
/// byte-compared; the `names/0` line is regression-checked for the absence of
/// the `inet_gethost_native` crash. Each call is wrapped in `try`/`catch` so a
/// crash surfaces as a printed `{caught,...}` line rather than a non-zero exit.
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("ghbn3_litip", fun() -> inet:gethostbyname("127.0.0.1", inet, infinity) end),
    p("ghbn3_badfam", fun() -> inet:gethostbyname("127.0.0.1", any, infinity) end),
    p("names0", fun() -> net_adm:names() end),
    halt(0).
p(Label, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s=~p~n", [Label, R]).
"#;

fn write_probe() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-net-adm-names-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, PROBE).expect("write probe escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat probe").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod probe");
    }
    p
}

/// Extract the `Label=Result` line for `label`, or `None` if absent.
fn result_line<'a>(stdout: &'a str, label: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(&format!("{label}=")))
}

/// The exported `inet:gethostbyname/3` must resolve a literal IP (and reject a
/// bad family with `{error,einval}`) byte-identically to OTP 29.0.1, and
/// `net_adm:names/0` must NOT crash `{could_not_start_server,inet_gethost_native}`.
/// Before the `gethostbyname/3` intercept landed, both `gethostbyname/3` and
/// `names/0` crashed with that error under the default `[native]` lookup.
#[test]
fn dream_net_adm_names_does_not_crash_inet_gethost_native() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_net_adm_names_* requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe();

    let otp_out = Command::new(otp_bin(&otp_root, "escript"))
        .arg(&script)
        .output()
        .expect("spawn OTP escript");
    let otp_stdout = String::from_utf8_lossy(&otp_out.stdout);

    let dream_out = Command::new(dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    let dream_stdout = String::from_utf8_lossy(&dream_out.stdout);

    let _ = std::fs::remove_file(&script);

    // --- gethostbyname/3: deterministic, byte-compared against OTP ---
    for label in ["ghbn3_litip", "ghbn3_badfam"] {
        let otp_line = result_line(&otp_stdout, label)
            .unwrap_or_else(|| panic!("OTP did not emit {label}:\n{otp_stdout}"));
        let dream_line = result_line(&dream_stdout, label)
            .unwrap_or_else(|| panic!("DREAM did not emit {label}:\n{dream_stdout}"));
        assert_eq!(
            dream_line, otp_line,
            "inet:gethostbyname/3 diverged from OTP 29.0.1 for {label}:\n  \
             dream={dream_line}\n  otp={otp_line}"
        );
    }

    // Sanity: OTP resolves the literal IP to the canonical hostent.
    assert_eq!(
        result_line(&otp_stdout, "ghbn3_litip"),
        Some("ghbn3_litip={ok,{hostent,\"127.0.0.1\",[],inet,4,[{127,0,0,1}]}}"),
        "sanity: OTP 29.0.1 gethostbyname/3 baseline changed"
    );

    // --- names/0: the filed symptom is a crash; assert the precise negative ---
    let names_line = result_line(&dream_stdout, "names0")
        .unwrap_or_else(|| panic!("DREAM did not emit names0:\n{dream_stdout}"));
    assert!(
        !names_line.contains("inet_gethost_native"),
        "net_adm:names/0 still crashes the inet_gethost_native resolver port:\n  {names_line}\n\
         (the exported inet:gethostbyname/3 BIF must intercept it under [native] lookup)"
    );
    assert!(
        !names_line.contains("could_not_start_server"),
        "net_adm:names/0 still crashes could_not_start_server:\n  {names_line}"
    );
}
