//! Two-node differential: `erlang:set_cookie/{1,2}` on a live distributed node,
//! both as a value surface and on the wire, against the pinned OTP.
//!
//! # What it proves
//!
//! OTP resolves the authentication cookie *per handshake*: `net_kernel` asks
//! `auth:get_cookie(Node)` right before dialling, and `auth`'s gen_server
//! answers from a mutable store that `erlang:set_cookie/{1,2}` writes
//! (`lib/kernel/src/auth.erl`). Two clauses of that module carry most of the
//! observable behaviour:
//!
//! * `set_cookie(Node, Cookie) when Node =:= node() -> set_cookie(Cookie)` --
//!   naming the *local* node sets the VM-wide default, not a per-node override.
//!   This is the form `auth:cookie/1` uses and the form every harness that
//!   configures a cookie programmatically (rather than via `-setcookie`) writes.
//! * `get_cookie(Node) when Node =:= node() -> get_cookie()` -- asking for the
//!   local node's cookie is asking for the default, never for an override.
//!
//! DREAM diverged on both halves. `erlang:set_cookie(node(), C)` returned `true`
//! and filed `C` as a per-node override, so `erlang:get_cookie()` still reported
//! the old cookie; and the dialer authenticated with the cookie captured when
//! distribution started, so no programmatic change could ever reach a handshake.
//! A node that set its own cookie kept presenting the old one and the peer
//! logged `bad cookie` at `challenge_reply`.
//!
//! # Topology
//!
//! One OTP peer node `P` (`erl -sname`, private epmd) started with a private
//! `-setcookie` is the constant target in every run. The node UNDER TEST -- OTP
//! `erl` for the reference, `dreamvm erl` for DREAM -- launches with a
//! *deliberately wrong* cookie, brings distribution up with
//! `net_kernel:start/1`, and then either reads the cookie surface back or
//! reconfigures its cookie and dials `P`.
//!
//! The value-surface and wire tests run three probes, each a fresh node so no established connection can mask the
//! result:
//!
//! * `table` -- the value surface: what `get_cookie/0,1` report after
//!   `set_cookie/1`, `set_cookie(node(), _)`, and `set_cookie(Remote, _)`. No
//!   peer contact, so it isolates the BIF semantics from the transport.
//! * `default` -- the wire, via the default cookie: ping `P` (must be `pang`),
//!   `set_cookie(node(), PeerCookie)`, ping again (must be `pong`).
//! * `pernode` -- the wire, via a per-node override: same shape but
//!   `set_cookie(P, PeerCookie)`, leaving the default wrong. This separates the
//!   two lookup arms; a fix that only refreshed the default would fail here.
//!
//! Separate tests cover the cookie at startup (`-setcookie ""` inline, from an
//! arguments file, and beside an empty `DREAMVM_COOKIE` / `ERL_COOKIE`, the
//! home cookie file, and a cookie that looks like a flag, each with the node
//! started named or left dormant and started later, and the initial liveness
//! reported with every verdict), which peers an empty cookie authenticates,
//! inbound handshakes after runtime cookie changes, and a distribution dial
//! that is queued behind a suspended `auth` server.
//!
//! Only booleans, `pong`/`pang`, and the fixed atoms the probe itself chose are
//! printed -- never a cookie value, a pid, or a port.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd / peer cannot start.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

const EMPTY_COOKIE_VALUE_EVAL: &str = concat!(
    "Me=self(), Ref=make_ref(), put(empty_cookie_owner,Me), self()!{unread,Ref}, ",
    "Initial=is_alive(), Before=case Initial of ",
    "false -> erlang:get_cookie()=:=nocookie; ",
    "true -> erlang:get_cookie()=:='' end, ",
    "case is_alive() of false -> {ok,_}=net_kernel:start([empty_cookie_probe,shortnames]); ",
    "true -> ok end, ",
    "Launch=erlang:get_cookie()=:='', ",
    "true=erlang:set_cookie(cookie_before_empty), true=erlang:set_cookie(''), ",
    "Default=erlang:get_cookie()=:='', Local=erlang:get_cookie(node())=:='', ",
    "true=erlang:set_cookie('other@nowhere',''), ",
    "Peer=erlang:get_cookie('other@nowhere')=:='', ",
    "Owner=(Me=:=self() andalso Me=:=get(empty_cookie_owner)), ",
    "receive {unread,Ref} -> ok end, ",
    "io:format(\"CK=~p~n\",[{Initial,Before,Launch,Default,Local,Peer,Owner}]), halt()."
);

#[test]
fn explicit_empty_cookie_survives_inline_and_file_startup() {
    let otp_root = support::otp_root().expect("pinned OTP empty-cookie oracle");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("private cookie EPMD");
    for (engine, (binary, prefix)) in [
        (otp_root.join("bin/erl"), &[][..]),
        (support::dream_bin(), &["erl"][..]),
    ]
    .into_iter()
    .enumerate()
    {
        for named in [false, true] {
            for file in [false, true] {
                let directory = support::tempdir("empty-cookie-values");
                let name = format!(
                    "empty_cookie_{}_{}_{}_{}",
                    std::process::id(),
                    engine,
                    u8::from(named),
                    u8::from(file)
                );
                let expression = EMPTY_COOKIE_VALUE_EVAL.replace("empty_cookie_probe", &name);
                let mut command = Command::new(&binary);
                command.args(prefix).args(["+S", "2:2", "-noshell"]);
                if named {
                    command.args(["-sname", &name]);
                }
                if file {
                    let path = directory.join("vm.args");
                    std::fs::write(&path, "-setcookie \"\"\n")
                        .expect("write original empty argument");
                    command.arg("-args_file").arg(path);
                } else {
                    command.args(["-setcookie", ""]);
                }
                let output = support::output_bounded(
                    command
                        .args(["-eval", &expression])
                        .env("ERL_EPMD_PORT", epmd_port.to_string())
                        .env("DREAMVM_OTP_ROOT", &otp_root)
                        .env("DREAMVM_LOG", "off")
                        .env("RUST_LOG", "off")
                        .env_remove("ERL_FLAGS")
                        .env_remove("ERL_AFLAGS")
                        .env_remove("ERL_ZFLAGS")
                        .current_dir(&directory),
                    Duration::from_secs(15),
                );
                assert!(
                    output.status.success(),
                    "{} named={named} file={file}: {:?}\nstdout={}\nstderr={}",
                    binary.display(),
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(
                    ck_lines(&String::from_utf8_lossy(&output.stdout)),
                    [format!("{{{named},true,true,true,true,true,true}}")],
                    "{} named={named} file={file}",
                    binary.display()
                );
            }
        }
    }
}

#[test]
fn explicit_empty_cookie_authenticates_only_matching_peers() {
    let otp_root = support::otp_root().expect("pinned OTP empty-cookie wire oracle");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("private wire EPMD");
    let empty_short = format!("empty_peer_{}", std::process::id());
    let other_short = format!("other_peer_{}", std::process::id());
    let _empty =
        PeerGuard::start(&otp_root, epmd_port, &empty_short, "").expect("start empty-cookie peer");
    let _other = PeerGuard::start(&otp_root, epmd_port, &other_short, "other_peer_cookie")
        .expect("start mismatched peer");
    let host_probe = support::output_bounded(
        Command::new(otp_root.join("bin/erl")).args([
            "+S",
            "2:2",
            "-noshell",
            "-eval",
            "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]), halt().",
        ]),
        Duration::from_secs(15),
    );
    assert!(host_probe.status.success(), "OTP hostname probe failed");
    let host_output = String::from_utf8_lossy(&host_probe.stdout);
    let host = host_output
        .lines()
        .find_map(|line| line.strip_prefix("HOST="))
        .expect("OTP short hostname");
    let empty_node = format!("{empty_short}@{host}");
    let other_node = format!("{other_short}@{host}");
    for (engine, (binary, prefix)) in [
        (otp_root.join("bin/erl"), &[][..]),
        (support::dream_bin(), &["erl"][..]),
    ]
    .into_iter()
    .enumerate()
    {
        for arm in ["named", "on_demand", "default", "per_node"] {
            let directory = support::tempdir("empty-cookie-wire");
            let name = format!("empty_wire_{}_{}_{}", std::process::id(), engine, arm);
            let mutation = match arm {
                "default" => {
                    format!("pang=net_adm:ping('{empty_node}'), true=erlang:set_cookie(''),")
                }
                "per_node" => format!(
                    "pang=net_adm:ping('{empty_node}'), true=erlang:set_cookie('{empty_node}',''),"
                ),
                _ => String::new(),
            };
            let expression = format!(
                "Me=self(), put(cookie_owner,Me), Ref=make_ref(), self()!{{unread,Ref}}, \
                 Initial=is_alive(), \
                 case Initial of false -> {{ok,_}}=net_kernel:start([{name},shortnames]); true -> ok end, \
                 {mutation} pong=net_adm:ping('{empty_node}'), pang=net_adm:ping('{other_node}'), \
                 Default=(erlang:get_cookie() =:= {}), Peer=(erlang:get_cookie('{empty_node}') =:= ''), \
                 Connected=(lists:member('{empty_node}',nodes()) andalso not lists:member('{other_node}',nodes())), \
                 Owner=(self()=:=Me andalso get(cookie_owner)=:=Me), receive {{unread,Ref}} -> ok end, \
                 io:format(\"CK=~p~n\",[{{Initial,Default,Peer,Connected,Owner}}]), halt().",
                if arm == "per_node" {
                    "wrong_launch_cookie"
                } else {
                    "''"
                },
            );
            let mut command = Command::new(&binary);
            command.args(prefix).args([
                "+S",
                "2:2",
                "-noshell",
                "-setcookie",
                if matches!(arm, "default" | "per_node") {
                    "wrong_launch_cookie"
                } else {
                    ""
                },
            ]);
            if arm == "named" {
                command.args(["-sname", &name]);
            }
            let output = support::output_bounded(
                command
                    .args(["-eval", &expression])
                    .env("ERL_EPMD_PORT", epmd_port.to_string())
                    .env("DREAMVM_OTP_ROOT", &otp_root)
                    .env("DREAMVM_LOG", "off")
                    .env("RUST_LOG", "off")
                    .env_remove("ERL_FLAGS")
                    .env_remove("ERL_AFLAGS")
                    .env_remove("ERL_ZFLAGS")
                    .env_remove("DREAMVM_COOKIE")
                    .env_remove("ERL_COOKIE")
                    .current_dir(&directory),
                Duration::from_secs(15),
            );
            assert!(
                output.status.success(),
                "{} {arm}: {:?}\nstdout={}\nstderr={}",
                binary.display(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                ck_lines(&String::from_utf8_lossy(&output.stdout)),
                [format!("{{{},true,true,true,true}}", arm == "named")],
                "{} {arm}",
                binary.display()
            );
        }
    }
}

/// Writes `home/.erlang.cookie` with the permissions `auth` requires.
fn write_home_cookie(home: &Path, cookie: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let file = home.join(".erlang.cookie");
    std::fs::write(&file, cookie).expect("write home cookie");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
        .expect("restrict home cookie");
}

/// Boots `dreamvm erl` with `flags` and `environment`, named or left dormant and
/// started later, and checks that `auth` holds `cookie` and, given a `peer` that
/// uses it, that the handshake with the peer succeeds.
fn assert_startup_cookie(
    otp_root: &Path,
    epmd_port: u16,
    flags: &[&std::ffi::OsStr],
    environment: (&str, &str),
    cookie: &str,
    peer: Option<&str>,
) {
    for named in [false, true] {
        let directory = support::tempdir("startup-cookie");
        let name = format!("startup_cookie_{}_{}", std::process::id(), epmd_port);
        let ping = peer.map_or("pong".to_owned(), |peer| {
            format!("net_adm:ping(list_to_atom(\"{peer}@\" ++ Host))")
        });
        let expression = format!(
            "Initial=is_alive(), \
             case Initial of false -> {{ok,_}}=net_kernel:start([{name},shortnames]); true -> ok end, \
             [_,Host]=string:split(atom_to_list(node()),\"@\"), \
             io:format(\"CK=~p~n\",[{{Initial,erlang:get_cookie()=:='{cookie}',{ping}}}]), halt()."
        );
        let mut command = Command::new(support::dream_bin());
        command.args(["erl", "+S", "2:2", "-noshell"]).args(flags);
        if named {
            command.args(["-sname", &name]);
        }
        let output = support::output_bounded(
            command
                .args(["-eval", &expression])
                .env_remove("DREAMVM_COOKIE")
                .env_remove("ERL_COOKIE")
                .env_remove("RELEASE_COOKIE")
                .env(environment.0, environment.1)
                .env("ERL_EPMD_PORT", epmd_port.to_string())
                .env("DREAMVM_OTP_ROOT", otp_root)
                .env("DREAMVM_LOG", "off")
                .env("RUST_LOG", "off")
                .env_remove("ERL_OTP29_FLAGS")
                .env_remove("ERL_FLAGS")
                .env_remove("ERL_AFLAGS")
                .env_remove("ERL_ZFLAGS")
                .current_dir(&directory),
            Duration::from_secs(15),
        );
        assert_eq!(
            ck_lines(&String::from_utf8_lossy(&output.stdout)),
            [format!("{{{named},true,pong}}")],
            "{} named={named}: {:?}\nstdout={}\nstderr={}",
            environment.0,
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// `DREAMVM_COOKIE=""` disables the cookie as `-nocookie` does. `ERL_COOKIE=""`
/// counts as unset, so the home cookie file applies.
#[test]
fn explicit_empty_environment_cookie_survives_launcher_startup() {
    let otp_root = support::otp_root().expect("pinned OTP distribution support");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("private environment EPMD");
    let home = support::tempdir("empty-environment-home");
    write_home_cookie(&home, "home_file_cookie");
    for (variable, cookie) in [
        ("DREAMVM_COOKIE", "nocookie"),
        ("ERL_COOKIE", "home_file_cookie"),
    ] {
        let flags = ["-home".as_ref(), home.as_os_str()];
        assert_startup_cookie(&otp_root, epmd_port, &flags, (variable, ""), cookie, None);
    }
    // An explicit `-setcookie ""` still is the empty cookie, whatever the variable says.
    let flags = ["-setcookie".as_ref(), "".as_ref()];
    for variable in ["DREAMVM_COOKIE", "ERL_COOKIE"] {
        assert_startup_cookie(&otp_root, epmd_port, &flags, (variable, ""), "", None);
    }
}

/// The guest's `auth` and the native handshake use one cookie, even one that
/// looks like a flag and one read from the `-home` directory.
#[test]
fn flag_shaped_and_home_cookies_agree_between_auth_and_the_wire() {
    let otp_root = support::otp_root().expect("pinned OTP distribution support");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("private agreement EPMD");
    for (label, cookie) in [("flag", "-sentinel"), ("home", "home_wire_cookie")] {
        let home = support::tempdir("cookie-agreement-home");
        write_home_cookie(&home, cookie);
        let peer = format!("cookie_{label}_peer_{}", std::process::id());
        // OTP would read `-setcookie -sentinel` as two flags, so its peer
        // takes the cookie from a file.
        let _peer = PeerGuard::start_with(&otp_root, epmd_port, &peer, |command| {
            command.env("HOME", home.as_os_str());
        })
        .expect("start peer");
        if label == "flag" {
            let environment = ("DREAMVM_COOKIE", cookie);
            assert_startup_cookie(&otp_root, epmd_port, &[], environment, cookie, Some(&peer));
        } else {
            let flags = ["-home".as_ref(), home.as_os_str()];
            let environment = ("ERL_COOKIE", "");
            assert_startup_cookie(
                &otp_root,
                epmd_port,
                &flags,
                environment,
                cookie,
                Some(&peer),
            );
        }
    }
}

/// `auth` and the wire hold one cookie after the cookie file changes and `auth`
/// restarts. A private file is read again, as in OTP. `auth` refuses a file that
/// other users can read, so it keeps the value the host accepted with a warning.
#[test]
fn a_changed_cookie_file_never_splits_auth_from_the_wire() {
    use std::os::unix::fs::PermissionsExt as _;

    let otp_root = support::otp_root().expect("pinned OTP distribution support");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("private changed-file EPMD");
    let cookie = "peer_cookie";
    let peer = format!("changed_cookie_peer_{}", std::process::id());
    let _peer = PeerGuard::start(&otp_root, epmd_port, &peer, cookie).expect("start peer");
    for (file_mode, cookie_mode, at_boot, replacement) in [
        (0o600, "auto-mint", "other", cookie),
        (0o644, "auto-mint", cookie, "other"),
        (0o644, "warn-if-missing", cookie, "other"),
    ] {
        let home = support::tempdir("changed-cookie-home");
        write_home_cookie(&home, at_boot);
        let file = home.join(".erlang.cookie");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(file_mode))
            .expect("set cookie file mode");
        let expression = format!(
            "Boot=erlang:get_cookie(), ok=file:write_file(\"{}\", \"{replacement}\"), \
             ok=supervisor:terminate_child(net_sup,auth), \
             {{ok,_}}=supervisor:restart_child(net_sup,auth), \
             [_,Host]=string:split(atom_to_list(node()),\"@\"), \
             io:format(\"CK=~p~n\",[{{Boot,erlang:get_cookie(), \
                                      net_adm:ping(list_to_atom(\"{peer}@\" ++ Host))}}]), halt().",
            file.display()
        );
        let mut command = Command::new(support::dream_bin());
        for variable in [
            "DREAMVM_COOKIE",
            "ERL_COOKIE",
            "RELEASE_COOKIE",
            "ERL_OTP29_FLAGS",
            "ERL_FLAGS",
            "ERL_AFLAGS",
            "ERL_ZFLAGS",
        ] {
            command.env_remove(variable);
        }
        let name = format!("changed_cookie_{}", std::process::id());
        let output = support::output_bounded(
            command
                .args(["erl", "+S", "2:2", "-noshell", "-sname", &name, "-home"])
                .arg(home.as_os_str())
                .args(["-eval", &expression])
                .env("DREAMVM_COOKIE_MODE", cookie_mode)
                .env("ERL_EPMD_PORT", epmd_port.to_string())
                .env("DREAMVM_OTP_ROOT", &otp_root)
                .current_dir(&home),
            Duration::from_secs(15),
        );
        assert_eq!(
            ck_lines(&String::from_utf8_lossy(&output.stdout)),
            [format!("{{{at_boot},{cookie},pong}}")],
            "{file_mode:o} {cookie_mode}: {:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// The constant OTP peer: an idle `erl -sname` node holding the private cookie
/// the nodes under test have to reach by reconfiguring themselves.
struct PeerGuard {
    _peer: support::OwnedChild,
}

impl PeerGuard {
    /// Starts the peer and returns once it is registered with the private EPMD,
    /// which is when it can answer a handshake.
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        Self::start_with(otp_root, epmd_port, node, |command| {
            command.args(["-setcookie", cookie]);
        })
    }

    /// As [`Self::start`], with the cookie set up by `configure`.
    fn start_with(
        otp_root: &Path,
        epmd_port: u16,
        node: &str,
        configure: impl FnOnce(&mut Command),
    ) -> std::io::Result<Self> {
        let mut command = Command::new(otp_root.join("bin/erl"));
        command
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-sname", node])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure(&mut command);
        let mut peer = support::OwnedChild::try_spawn(
            command.args(["-eval", "receive after infinity -> ok end."]),
        )?;
        let registered = format!("name {node} at port ");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if peer.try_wait()?.is_some() {
                return Err(std::io::Error::other("peer node exited before registering"));
            }
            let names = support::output_bounded(
                Command::new(otp_root.join("bin/epmd")).args([
                    "-port",
                    &epmd_port.to_string(),
                    "-names",
                ]),
                Duration::from_secs(10),
            );
            if String::from_utf8_lossy(&names.stdout).contains(&registered) {
                return Ok(Self { _peer: peer });
            }
            if std::time::Instant::now() >= deadline {
                return Err(std::io::Error::other("peer node never registered"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Runs `cmd` to completion within a bound and returns its stdout, requiring a
/// clean exit so a printed result row cannot outlive a failed run.
fn stdout_of(cmd: &mut Command) -> String {
    let out = support::output_bounded(cmd, Duration::from_secs(20));
    assert!(
        out.status.success(),
        "{cmd:?} failed ({:?})\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Every `CK=` line, in order: the comparable shape both engines must agree on.
fn ck_lines(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.trim().strip_prefix("CK="))
        .map(str::to_owned)
        .collect()
}

/// The value surface: what `get_cookie/0,1` report as `set_cookie/{1,2}` moves
/// the default and the per-node overrides around.
///
/// Every line is a boolean derived from an atom the probe itself chose, so no
/// cookie ever reaches the output. `set2_changed_default` is the row the
/// original report turned on: after `set_cookie(node(), _)` the default must
/// differ from what it was, which is OTP's `Node =:= node()` clause.
fn table_eval_src(uname: &str) -> String {
    format!(
        "Pr=fun(K,V) -> io:format(\"CK=~s|~p~n\",[K,V]) end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         Before=erlang:get_cookie(), \
         Pr(\"alive\", is_alive()), \
         Pr(\"set2_ret\", erlang:set_cookie(node(), ck_two)), \
         Pr(\"set2_changed_default\", erlang:get_cookie() =/= Before), \
         Pr(\"set2_default_is_new\", erlang:get_cookie() =:= ck_two), \
         Pr(\"set2_get1_self\", erlang:get_cookie(node()) =:= ck_two), \
         Pr(\"set1_ret\", erlang:set_cookie(ck_one)), \
         Pr(\"set1_default_is_new\", erlang:get_cookie() =:= ck_one), \
         Pr(\"set1_get1_self\", erlang:get_cookie(node()) =:= ck_one), \
         Pr(\"set2_remote_ret\", erlang:set_cookie('other@nowhere', ck_remote)), \
         Pr(\"get1_remote\", erlang:get_cookie('other@nowhere') =:= ck_remote), \
         Pr(\"get1_unknown_is_default\", erlang:get_cookie('unknown@nowhere') =:= ck_one), \
         Pr(\"default_survives_remote\", erlang:get_cookie() =:= ck_one), \
         halt(0)."
    )
}

/// The wire: dial the peer before and after reconfiguring the cookie.
///
/// `arm` selects which `set_cookie` form is used -- `default` writes the
/// VM-wide default via `set_cookie(node(), _)`, `pernode` writes only the
/// peer's override and leaves the default wrong. Both must turn the `pang` into
/// a `pong`, which is only possible if the handshake reads the cookie store at
/// dial time.
fn wire_eval_src(
    uname: &str,
    peer_node: &str,
    launch_cookie: &str,
    peer_cookie: &str,
    arm: WireArm,
) -> String {
    let (set_expr, default_after) = match arm {
        WireArm::Default => (
            format!("erlang:set_cookie(node(), {peer_cookie})"),
            peer_cookie,
        ),
        // The override names the peer only; the default keeps its launch value.
        WireArm::PerNode => (
            format!("erlang:set_cookie('{peer_node}', {peer_cookie})"),
            launch_cookie,
        ),
    };
    format!(
        "Pr=fun(K,V) -> io:format(\"CK=~s|~p~n\",[K,V]) end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         Pr(\"ping_wrong_cookie\", net_adm:ping('{peer_node}')), \
         Pr(\"set_ret\", {set_expr}), \
         Pr(\"default_after_set\", erlang:get_cookie() =:= {default_after}), \
         Pr(\"ping_right_cookie\", net_adm:ping('{peer_node}')), \
         Pr(\"peer_connected\", lists:member('{peer_node}', nodes())), \
         halt(0)."
    )
}

#[derive(Clone, Copy)]
enum WireArm {
    Default,
    PerNode,
}

/// The distribution setup budget the recovery test selects, in seconds. A dial that has queued
/// its cookie query must fail no sooner than this, less slack for clock granularity; only the
/// deadline firing explains a `pang` that late.
const SETUP_SECONDS: &str = "3";
const SETUP_FLOOR_MS: u32 = 2500;

/// A queued cookie query remains subject to the original distribution setup
/// deadline. Dropping its handshake waiter does not cancel the auth request.
#[test]
fn suspended_auth_dial_times_out_then_recovers() {
    let otp = support::otp_root().expect("pinned OTP auth setup deadline oracle");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp, epmd_port).expect("private auth setup EPMD");
    let peer_name = format!("auth_setup_peer_{}", std::process::id());
    let _peer = PeerGuard::start(&otp, epmd_port, &peer_name, "auth_setup_cookie")
        .expect("original OTP auth setup peer");
    let host = support::output_bounded(
        Command::new(otp.join("bin/erl")).args([
            "+S",
            "1",
            "-noshell",
            "-eval",
            "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]),halt().",
        ]),
        Duration::from_secs(10),
    );
    assert!(host.status.success(), "host query: {host:?}");
    let host = String::from_utf8(host.stdout).unwrap();
    let host = host
        .lines()
        .find_map(|line| line.strip_prefix("HOST="))
        .unwrap();
    let peer = format!("{peer_name}@{host}");
    for dream in [false, true] {
        let node = format!("auth_setup_{}_{}", std::process::id(), u8::from(dream));
        let expression = format!(
            "{{ok,_}}=net_kernel:start([{node},shortnames]),P=whereis(auth),ok=sys:suspend(P),\
             Parent=self(),spawn(fun()->T0=erlang:monotonic_time(millisecond),R=net_adm:ping('{peer}'),Parent!{{dial_result,R,erlang:monotonic_time(millisecond)-T0}} end),\
             Queued=fun()->{{messages,Ms}}=process_info(P,messages),\
             lists:any(fun({{'$gen_call',_,{{get_cookie,'{peer}'}}}})->true;(_)->false end,Ms) end,\
             Wait=fun F(0)->erlang:error(missing_cookie_request);F(N)->\
             case Queued() of \
             true->ok;false->receive {{dial_result,Early,_}}->erlang:error({{early_dial,Early}}) \
             after 1->F(N-1) end end end,ok=Wait(5000),\
             receive {{dial_result,pang,Elapsed}}->true=(Elapsed>={SETUP_FLOOR_MS}) after 15000->erlang:error(dial_not_bounded) end,\
             true=Queued(),\
             true=(P=:=whereis(auth)),ok=sys:resume(P),hello=gen_server:call(P,echo),\
             pong=net_adm:ping('{peer}'),\
             erlang:display({{auth_setup_recovered,P=:=whereis(auth)}}),halt()."
        );
        let mut command = if dream {
            let mut command = Command::new(support::dream_bin());
            command.arg("erl");
            command
        } else {
            Command::new(otp.join("bin/erl"))
        };
        command
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp)
            .args([
                "+S",
                "1",
                "-noshell",
                "-kernel",
                "net_setuptime",
                SETUP_SECONDS,
                "-setcookie",
                "auth_setup_cookie",
                "-eval",
                &expression,
            ]);
        let output = support::output_bounded(&mut command, Duration::from_secs(30));
        assert!(output.status.success(), "dream={dream}: {output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            "{auth_setup_recovered,true}",
            "dream={dream}"
        );
    }
}

#[test]
fn runtime_default_cookie_changes_authenticate_inbound_peers() {
    inbound_cookie_changes_match_otp(InboundCookieChange::Write(WireArm::Default));
}

#[test]
fn runtime_peer_cookie_changes_authenticate_inbound_peers() {
    inbound_cookie_changes_match_otp(InboundCookieChange::Write(WireArm::PerNode));
}

#[test]
fn retired_auth_cookie_controls_inbound_handshakes() {
    inbound_cookie_changes_match_otp(InboundCookieChange::RetireAuth);
}

#[test]
fn raw_nonatom_cookie_rejects_inbound_construction_fallback() {
    inbound_cookie_changes_match_otp(InboundCookieChange::RawInvalid);
}

#[derive(Clone, Copy)]
enum InboundCookieChange {
    Write(WireArm),
    RetireAuth,
    RawInvalid,
}

fn inbound_cookie_changes_match_otp(arm: InboundCookieChange) {
    let otp_root = support::otp_root().expect("pinned OTP inbound-cookie oracle");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("private inbound EPMD");
    let host = support::output_bounded(
        Command::new(otp_root.join("bin/erl")).args([
            "+S",
            "2:2",
            "-noshell",
            "-eval",
            "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]), halt().",
        ]),
        Duration::from_secs(15),
    );
    assert!(host.status.success(), "pinned hostname probe failed");
    let host = String::from_utf8(host.stdout).expect("hostname text");
    let host = host
        .lines()
        .find_map(|line| line.strip_prefix("HOST="))
        .expect("pinned short hostname");
    let arm_name = match arm {
        InboundCookieChange::Write(WireArm::Default) => "default",
        InboundCookieChange::Write(WireArm::PerNode) => "peer",
        InboundCookieChange::RetireAuth => "retired",
        InboundCookieChange::RawInvalid => "raw_invalid",
    };
    let (cookies, wrong_cookie): (&[&str], &str) = match arm {
        InboundCookieChange::Write(_) => (&["inbound_changed_cookie", ""], "inbound_wrong_cookie"),
        // The construction cookie must also be rejected after auth retires.
        InboundCookieChange::RetireAuth => (&["nocookie"], "inbound_boot_cookie"),
        InboundCookieChange::RawInvalid => (&["nocookie"], "inbound_boot_cookie"),
    };
    let mut transcripts = Vec::new();
    for (engine, (binary, prefix)) in [
        (otp_root.join("bin/erl"), &[][..]),
        (support::dream_bin(), &["erl"][..]),
    ]
    .into_iter()
    .enumerate()
    {
        let mut transcript = Vec::new();
        for (case, cookie) in cookies.iter().enumerate() {
            let directory = support::tempdir("inbound-cookie");
            let target_short = format!(
                "inbound_target_{}_{arm_name}_{engine}_{case}",
                std::process::id()
            );
            let peer_short = format!(
                "inbound_peer_{}_{arm_name}_{engine}_{case}",
                std::process::id()
            );
            let target_node = format!("{target_short}@{host}");
            let peer_node = format!("{peer_short}@{host}");
            let set = match arm {
                InboundCookieChange::Write(WireArm::Default) => {
                    format!("erlang:set_cookie('{cookie}')")
                }
                InboundCookieChange::Write(WireArm::PerNode) => {
                    format!("erlang:set_cookie('{peer_node}','{cookie}')")
                }
                InboundCookieChange::RetireAuth => {
                    "begin ok=supervisor:terminate_child(net_sup,auth), true end".to_owned()
                }
                InboundCookieChange::RawInvalid => {
                    "gen_server:call(auth,{set_our_cookie,{raw_cookie,[]}})".to_owned()
                }
            };
            let expected_cookie = if matches!(arm, InboundCookieChange::RawInvalid) {
                "{raw_cookie,[]}".to_owned()
            } else {
                format!("'{cookie}'")
            };
            let expression = format!(
                "true={set}, io:format(\"READY=~p~n\",[erlang:get_cookie('{peer_node}')=:={expected_cookie}]), \
                 receive stop -> halt() end."
            );
            let stderr_path = directory.join("receiver.stderr");
            let mut receiver = support::OwnedChild::spawn(
                Command::new(&binary)
                    .args(prefix)
                    .args([
                        "+S",
                        "2:2",
                        "-noshell",
                        "-sname",
                        &target_short,
                        "-setcookie",
                        "inbound_boot_cookie",
                        "-eval",
                        &expression,
                    ])
                    .env("ERL_EPMD_PORT", epmd_port.to_string())
                    .env("DREAMVM_OTP_ROOT", &otp_root)
                    .env("DREAMVM_LOG", "off")
                    .env("RUST_LOG", "off")
                    .env_remove("ERL_FLAGS")
                    .env_remove("ERL_AFLAGS")
                    .current_dir(&*directory)
                    .stdout(Stdio::piped())
                    .stderr(std::fs::File::create(&stderr_path).expect("receiver diagnostic")),
            );
            let stdout = receiver.take_stdout();
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let reader = std::thread::spawn(move || {
                let ready = BufReader::new(stdout).lines().find_map(|line| match line {
                    Ok(line) if line.starts_with("READY=") => Some(line),
                    Ok(_) => None,
                    Err(error) => Some(format!("read failed: {error}")),
                });
                let _ = ready_tx.send(ready);
            });
            let ready = ready_rx
                .recv_timeout(Duration::from_secs(15))
                .unwrap_or_else(|error| {
                    panic!(
                        "receiver readiness: {error}; stderr={}",
                        std::fs::read_to_string(&stderr_path).unwrap_or_default()
                    )
                });
            reader.join().expect("receiver readiness reader");
            assert_eq!(
                ready.as_deref(),
                Some("READY=true"),
                "receiver stderr={}",
                std::fs::read_to_string(&stderr_path).unwrap_or_default()
            );

            // A failed handshake cannot be hidden by an established connection.
            // The same fresh peer then changes only its outgoing cookie.
            let expression = format!(
                "Wrong=net_adm:ping('{target_node}'), \
                 true=erlang:set_cookie('{target_node}','{cookie}'), \
                 Right=net_adm:ping('{target_node}'), \
                 io:format(\"CK=~p~n\",[{{Wrong,Right,lists:member('{target_node}',nodes())}}]), halt()."
            );
            let client = support::output_bounded(
                Command::new(otp_root.join("bin/erl"))
                    .args([
                        "+S",
                        "2:2",
                        "-noshell",
                        "-sname",
                        &peer_short,
                        "-setcookie",
                        wrong_cookie,
                        "-eval",
                        &expression,
                    ])
                    .env("ERL_EPMD_PORT", epmd_port.to_string())
                    .env_remove("ERL_FLAGS")
                    .env_remove("ERL_AFLAGS"),
                Duration::from_secs(15),
            );
            assert!(
                client.status.success(),
                "inbound initiator failed: {:?}; stdout={}; stderr={}",
                client.status,
                String::from_utf8_lossy(&client.stdout),
                String::from_utf8_lossy(&client.stderr)
            );
            transcript.extend(ck_lines(&String::from_utf8_lossy(&client.stdout)));
            drop(receiver);
        }
        transcripts.push(transcript);
    }
    assert_eq!(
        transcripts[0],
        vec![
            if matches!(arm, InboundCookieChange::RawInvalid) {
                "{pang,pang,false}"
            } else {
                "{pang,pong,true}"
            };
            cookies.len()
        ],
        "pinned inbound cookie control"
    );
    assert_eq!(
        transcripts[1], transcripts[0],
        "inbound runtime-cookie authentication differs"
    );
}

/// Run one probe under OTP `erl` and under `dreamvm erl` and return both
/// `CK=` transcripts.
fn both_engines(
    otp_root: &Path,
    epmd_port: u16,
    launch_cookie: &str,
    eval: &Eval,
) -> (Vec<String>, Vec<String>) {
    let otp = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-setcookie", launch_cookie, "-eval", &eval.otp]),
    );
    let dream = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "-setcookie",
                launch_cookie,
                "-eval",
                &eval.dream,
            ]),
    );
    (ck_lines(&otp), ck_lines(&dream))
}

/// The two engine-specific sources for one probe. They differ only in the short
/// node name, so the two runs never collide on the shared private epmd.
struct Eval {
    otp: String,
    dream: String,
}

#[test]
fn set_cookie_on_a_distributed_node_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("SKIP: could not start a private epmd ({e})");
            return;
        }
    };

    // The peer's cookie is private to this test and never printed; the nodes
    // under test launch with `wrongck` so their first dial must fail.
    let peer_cookie = "setck_peer_cookie";
    let launch_cookie = "setck_wrong_cookie";
    let peer_short = "setckpeer";
    let _peer = match PeerGuard::start(&otp_root, epmd_port, peer_short, peer_cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("SKIP: could not start the OTP peer node ({e})");
            return;
        }
    };

    let host_probe = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]), halt().",
            ]),
    );
    let Some(host) = host_probe
        .lines()
        .find_map(|l| l.trim().strip_prefix("HOST="))
        .map(str::to_owned)
    else {
        eprintln!("SKIP: could not resolve the short hostname; got {host_probe:?}");
        return;
    };
    let peer_node = format!("{peer_short}@{host}");

    // --- Probe 1: the value surface. ---
    let (otp_table, dream_table) = both_engines(
        &otp_root,
        epmd_port,
        launch_cookie,
        &Eval {
            otp: table_eval_src("setckt_otp"),
            dream: table_eval_src("setckt_drm"),
        },
    );
    assert_eq!(
        otp_table.len(),
        12,
        "OTP sanity: the cookie table probe must produce all 12 rows; got \
         {otp_table:#?}"
    );
    assert!(
        otp_table.contains(&"set2_changed_default|true".to_owned()),
        "OTP sanity: `set_cookie(node(), C)` must move the default cookie \
         (`auth:set_cookie/2`'s `Node =:= node()` clause); got {otp_table:#?}"
    );
    assert!(
        otp_table.contains(&"set1_get1_self|true".to_owned()),
        "OTP sanity: `get_cookie(node())` must report the default, not an \
         override (`auth:get_cookie/1`'s `Node =:= node()` clause); got \
         {otp_table:#?}"
    );
    assert_eq!(
        dream_table, otp_table,
        "DREAM's cookie surface diverged from OTP-29 on a distributed node.\n\
         --- DREAM ---\n{dream_table:#?}\n--- OTP ---\n{otp_table:#?}"
    );

    // --- Probe 2: the wire, reached through the default cookie. ---
    let (otp_default, dream_default) = both_engines(
        &otp_root,
        epmd_port,
        launch_cookie,
        &Eval {
            otp: wire_eval_src(
                "setckd_otp",
                &peer_node,
                launch_cookie,
                peer_cookie,
                WireArm::Default,
            ),
            dream: wire_eval_src(
                "setckd_drm",
                &peer_node,
                launch_cookie,
                peer_cookie,
                WireArm::Default,
            ),
        },
    );
    assert_eq!(
        otp_default,
        vec![
            "ping_wrong_cookie|pang".to_owned(),
            "set_ret|true".to_owned(),
            "default_after_set|true".to_owned(),
            "ping_right_cookie|pong".to_owned(),
            "peer_connected|true".to_owned(),
        ],
        "OTP sanity: a wrong-cookie dial must fail, and the very next dial after \
         `set_cookie(node(), PeerCookie)` must succeed; got {otp_default:#?}"
    );
    assert_eq!(
        dream_default, otp_default,
        "DREAM did not authenticate with the cookie set after distribution \
         started (default-cookie arm).\n--- DREAM ---\n{dream_default:#?}\n\
         --- OTP ---\n{otp_default:#?}"
    );

    // --- Probe 3: the wire, reached through a per-node override. ---
    let (otp_pernode, dream_pernode) = both_engines(
        &otp_root,
        epmd_port,
        launch_cookie,
        &Eval {
            otp: wire_eval_src(
                "setckp_otp",
                &peer_node,
                launch_cookie,
                peer_cookie,
                WireArm::PerNode,
            ),
            dream: wire_eval_src(
                "setckp_drm",
                &peer_node,
                launch_cookie,
                peer_cookie,
                WireArm::PerNode,
            ),
        },
    );
    assert_eq!(
        otp_pernode,
        vec![
            "ping_wrong_cookie|pang".to_owned(),
            "set_ret|true".to_owned(),
            "default_after_set|true".to_owned(),
            "ping_right_cookie|pong".to_owned(),
            "peer_connected|true".to_owned(),
        ],
        "OTP sanity: a per-node cookie override must reach the handshake while \
         the default stays wrong; got {otp_pernode:#?}"
    );
    assert_eq!(
        dream_pernode, otp_pernode,
        "DREAM did not authenticate with the per-node cookie override.\n\
         --- DREAM ---\n{dream_pernode:#?}\n--- OTP ---\n{otp_pernode:#?}"
    );
}
