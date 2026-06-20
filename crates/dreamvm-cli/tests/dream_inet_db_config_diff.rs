//! Differential sweep of the `inet_db` config / resolver cache vs OTP 29.0.1.
//!
//! `inet_db` is the kernel resolver-configuration server: it owns the resolver
//! options (`lookup`, `domain`, `search`, `nameservers`, `timeout`, `retry`,
//! `inet6`, `usevc`, `edns`, `recurse`, ...), the hosts-file cache, and the
//! `inet:get_rc/0` view. It runs as real kernel bytecode (`inet_db.erl`) over
//! DREAM's ETS registry; a divergence routes into the DREAM BIF / ETS / boot
//! layer, never `inet_db.beam`. This test drives the surface through
//! `dream escript` and asserts byte-identity with OTP 29.0.1 on the same driver.
//!
//! A prior lane fixed the `inet_udp:open` boot probe and the dotless-host domain
//! default; this sweep is the regression lock confirming the resolver-config
//! surface (defaults, setters, `set_lookup`, `add_host`/`del_host`,
//! `inet:get_rc/0`) is OTP-correct -- notably that `domain` and `search` default
//! to `[]` (not the historical `"nodomain"`) on a dotless hostname.
//!
//! ## Note on the driver
//!
//! Mutating `res_option/2` / `set_lookup/1` / `add_host/2` changes the live
//! resolver state, so the probe order matters and each setter is followed by its
//! getter. `inet_db:gethostbyname/1` and `inet_db:get_lookup/0` are deliberately
//! probed even though they are not exported in OTP 29 (both yield `undef`): the
//! point is that DREAM agrees on the *absence* too, rather than silently
//! exporting an extra function.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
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

/// The inet_db config driver. Each probe prints one `<tag>|<term>` line via
/// `p/2`; `get_rc/0` is sorted so its key order is deterministic, and every call
/// is wrapped so an `undef` (for a non-exported probe) surfaces as a portable
/// `{caught,error,undef}` rather than crashing the run.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% ----- defaults (pre-mutation) -----
    p("def_lookup", fun() -> inet_db:res_option(lookup) end),
    p("def_domain", fun() -> inet_db:res_option(domain) end),
    p("def_search", fun() -> inet_db:res_option(search) end),
    p("def_timeout", fun() -> inet_db:res_option(timeout) end),
    p("def_retry", fun() -> inet_db:res_option(retry) end),
    p("def_nameservers", fun() -> inet_db:res_option(nameservers) end),
    p("def_inet6", fun() -> inet_db:res_option(inet6) end),
    p("def_usevc", fun() -> inet_db:res_option(usevc) end),
    p("def_edns", fun() -> inet_db:res_option(edns) end),
    p("def_recurse", fun() -> inet_db:res_option(recurse) end),
    p("get_rc", fun() -> lists:sort(inet:get_rc()) end),
    %% ----- non-exported probes (must agree on undef) -----
    p("gethostbyname_undef", fun() -> inet_db:gethostbyname("localhost") end),
    p("get_lookup_undef", fun() -> inet_db:get_lookup() end),
    %% ----- setters + getters -----
    p("set_domain", fun() -> inet_db:res_option(domain, "example.com") end),
    p("get_domain", fun() -> inet_db:res_option(domain) end),
    p("set_search", fun() -> inet_db:res_option(search, ["a.com", "b.com"]) end),
    p("get_search", fun() -> inet_db:res_option(search) end),
    p("set_ns", fun() -> inet_db:res_option(nameservers, [{{8, 8, 8, 8}, 53}]) end),
    p("get_ns", fun() -> inet_db:res_option(nameservers) end),
    p("set_timeout", fun() -> inet_db:res_option(timeout, 5000) end),
    p("get_timeout", fun() -> inet_db:res_option(timeout) end),
    p("set_retry", fun() -> inet_db:res_option(retry, 5) end),
    p("get_retry", fun() -> inet_db:res_option(retry) end),
    %% ----- lookup method -----
    p("set_lookup_file", fun() -> inet_db:set_lookup([file]) end),
    p("lookup_after_set", fun() -> inet_db:res_option(lookup) end),
    p("set_lookup_filedns", fun() -> inet_db:set_lookup([file, dns]) end),
    p("lookup_after_set2", fun() -> inet_db:res_option(lookup) end),
    %% ----- hosts cache -----
    p("add_host", fun() -> inet_db:add_host({1, 2, 3, 4}, ["myhost"]) end),
    p("hosts_tab_is_list", fun() -> is_list(ets:tab2list(inet_hosts_byname)) end),
    p("del_host", fun() -> inet_db:del_host({1, 2, 3, 4}) end),
    halt(0).

p(Tag, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-inet-db-cfg-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, DRIVER).expect("write driver escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat driver").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod driver");
    }
    p
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn inet_db config driver");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect()
}

/// The whole `inet_db` resolver-config surface produces byte-identical results
/// on DREAM (`dream escript` -- real `inet_db.beam` over DREAM's ETS) and OTP
/// 29.0.1 (`escript`). OTP runs live as a sanity gate so a baseline drift fails
/// loudly. This locks the dotless-host `domain`/`search` `[]` default and the
/// `res_option` / `set_lookup` / `add_host` / `del_host` shapes.
#[test]
fn dream_inet_db_config_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_inet_db_config_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 25,
        "sanity: OTP 29.0.1 inet_db driver emitted too few lines ({}); the driver \
         likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inet_db config result diverged from OTP 29.0.1 \
         (a divergence routes into the DREAM BIF / ETS / boot layer, never inet_db.beam)"
    );
}
