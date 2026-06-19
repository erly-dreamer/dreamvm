//! `dream escript` SFTP end-to-end differential: DREAM vs C BEAM (OTP 29.0.1).
//!
//! This is the standing gate for the SSH *channel* + the SFTP *protocol*
//! (`ssh_xfer`'s `SSH_FXP_*` messages) + the `file` ops underneath, all working
//! together. It runs an in-process `ssh:daemon` carrying an
//! `ssh_sftpd:subsystem_spec` (the SFTP server) and an `ssh_sftp:start_channel`
//! client (the SFTP client) over loopback, exercises the full file surface, and
//! diffs the normalized result lines against the SAME probe run under OTP's own
//! `escript`. A pure-Erlang OTP-stdlib path (DREAM loads `ssh_sftp.beam` /
//! `ssh_sftpd.beam` / `ssh_xfer.beam` from the install tree, ADR 0012), so the
//! diff is a true behavioural differential: the SFTP packet encode/decode, the
//! handle-based file ops, the directory listing (`SSH_FXP_NAME`), and the attrs
//! (`#file_info{}` over SFTP) all have to match C BEAM byte-for-byte.
//!
//! ## Why DREAM<->DREAM (both ends on DREAM), not DREAM<->OTP
//!
//! The DREAM ssh *client* <-> OTP ssh *daemon* handshake has a documented
//! residual: gen_tcp reader-task starvation under CPU contention times out
//! `ssh:connect` (the single-scheduler I/O / dispatch-cliff class, see
//! `docs/crates/dreamvm-sched.md` Gate-2 + the R6 socket-resource-migration
//! plan, and the `#[ignore]` on `dream_ssh_client_otp_daemon.rs`). Running BOTH
//! ends in one DREAM VM over loopback is the clean, deterministic path: it
//! isolates the SFTP protocol + channel + file layers from the cross-VM reader
//! residual, and it is exactly what this test wants to gate. The OTP run is the
//! oracle for *what the bytes must be*, not a live peer.
//!
//! ## Hermetic + deterministic
//!
//! - Each VM generates its own RSA host key in-process
//!   (`public_key:generate_key/1` -- works on DREAM via the native
//!   `crypto:bytes_to_integer/1` BIF), binds the daemon on an ephemeral port
//!   (`ssh:daemon(0, ...)`), and reads the bound port back via
//!   `ssh:daemon_info/1`. No fixed ports, no port files, no timing sleeps.
//! - `inet_db:set_lookup([file])` up front. DREAM does not ship the
//!   `inet_gethost_native` external resolver port, so the default
//!   `lookup=[native]` path crashes `inet_gethost_native_sup` on `ssh:connect`.
//!   Forcing the `file` resolver keeps the probe hermetic (no DNS) on BOTH VMs
//!   and is honoured identically by OTP, so the differential stays valid. (The
//!   missing native resolver port is a separate `dreamvm-port` gap, noted in the
//!   probe lane; it is orthogonal to SFTP.)
//! - The probe masks the volatile `#file_info{}` fields (times, inode, uid/gid,
//!   link count, device) and keeps the portable, protocol-meaningful ones
//!   (size, type, access, mode), so the differential is deterministic across
//!   runs and machines.
//!
//! OTP source authority (OTP 29.0.1 / ssh-6.0):
//! `lib/ssh/src/ssh_sftp.erl` (`start_channel/1,2`, `write_file/3`,
//! `read_file/2`, `open/3`, `read/3`, `write/3`, `position/3`, `close/2`,
//! `list_dir/2`, `make_dir/2`, `del_dir/2`, `rename/3`, `delete/2`,
//! `read_file_info/2`), `lib/ssh/src/ssh_sftpd.erl` (`subsystem_spec/1`, the
//! server request handlers), `lib/ssh/src/ssh_xfer.erl` (the `SSH_FXP_*` packet
//! encode/decode).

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

/// The DREAM binary under test, invoked as the `escript` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

fn tempdir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let p = std::env::temp_dir().join(format!("dream-sftp-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// The SFTP probe escript -- the SAME module on both VMs. Starts an in-process
/// `ssh:daemon` carrying an `ssh_sftpd` subsystem rooted at a hermetic tempdir,
/// connects an `ssh_sftp` client, and walks the file surface: `write_file` /
/// `read_file`, `read_file_info` (the `#file_info{}` over SFTP, volatile fields
/// masked), `make_dir` / `list_dir`, handle-based `open` / `write` / `read` /
/// `position` / `close`, `rename`, `delete`, and the error cases (missing file,
/// missing dir, non-empty dir removal). Every line is a normalized
/// `tag=Result`, so the output is deterministic and identical regardless of
/// which VM ran it.
const SFTP_PROBE: &str = r##"#!/usr/bin/env escript
%%!
main([WorkDir]) ->
    SysDir = filename:join(WorkDir, "sys"),
    UserDir = filename:join(WorkDir, "user"),
    Root = filename:join(WorkDir, "root"),
    [ok = filelib:ensure_dir(filename:join(D, "x")) || D <- [SysDir, UserDir, Root]],
    %% Each VM generates its own host key in-process.
    Key = public_key:generate_key({rsa, 2048, 65537}),
    Pem = public_key:pem_encode([public_key:pem_entry_encode('RSAPrivateKey', Key)]),
    ok = file:write_file(filename:join(SysDir, "ssh_host_rsa_key"), Pem),
    %% Force the file resolver (DREAM has no inet_gethost_native port); OTP
    %% honours this identically, keeping the probe hermetic on both VMs.
    inet_db:set_lookup([file]),
    ok = ssh:start(),
    {ok, Daemon} = ssh:daemon(0, [
        {system_dir, SysDir},
        {user_dir, UserDir},
        {auth_methods, "password"},
        {user_passwords, [{"bob", "secret"}]},
        {subsystems, [ssh_sftpd:subsystem_spec([{root, Root}, {cwd, Root}])]}
    ]),
    {ok, DInfo} = ssh:daemon_info(Daemon),
    Port = proplists:get_value(port, DInfo),
    {ok, Conn} = ssh:connect("127.0.0.1", Port, [
        {user, "bob"},
        {password, "secret"},
        {user_dir, UserDir},
        {silently_accept_hosts, true},
        {user_interaction, false}
    ], 15000),
    {ok, Ch} = ssh_sftp:start_channel(Conn),

    %% write_file / read_file
    P = <<"The quick brown fox.\n">>,
    pr("write_file", ssh_sftp:write_file(Ch, "a.txt", P)),
    pr("read_file", ssh_sftp:read_file(Ch, "a.txt")),

    %% read_file_info -- #file_info{} over SFTP (volatile fields masked)
    case ssh_sftp:read_file_info(Ch, "a.txt") of
        {ok, FI} -> pr("file_info", mask_fi(FI));
        E2 -> pr("file_info", E2)
    end,

    %% make_dir + list_dir
    pr("make_dir", ssh_sftp:make_dir(Ch, "sub")),
    pr("write_in_sub", ssh_sftp:write_file(Ch, "sub/b.txt", <<"nested">>)),
    pr("list_root", srt(ssh_sftp:list_dir(Ch, "."))),
    pr("list_sub", srt(ssh_sftp:list_dir(Ch, "sub"))),

    %% handle-based open / write / read / position / close
    {ok, H} = ssh_sftp:open(Ch, "h.txt", [write]),
    pr("h_write", ssh_sftp:write(Ch, H, <<"0123456789">>)),
    pr("h_close_w", ssh_sftp:close(Ch, H)),
    {ok, H2} = ssh_sftp:open(Ch, "h.txt", [read]),
    pr("h_read5", ssh_sftp:read(Ch, H2, 5)),
    pr("h_position", ssh_sftp:position(Ch, H2, {bof, 7})),
    pr("h_read_rest", ssh_sftp:read(Ch, H2, 100)),
    pr("h_read_eof", ssh_sftp:read(Ch, H2, 100)),
    pr("h_close_r", ssh_sftp:close(Ch, H2)),

    %% rename + delete
    pr("rename", ssh_sftp:rename(Ch, "a.txt", "a2.txt")),
    pr("read_renamed", ssh_sftp:read_file(Ch, "a2.txt")),
    pr("delete", ssh_sftp:delete(Ch, "a2.txt")),
    pr("read_deleted", ssh_sftp:read_file(Ch, "a2.txt")),

    %% error cases
    pr("read_missing", ssh_sftp:read_file(Ch, "nope.txt")),
    pr("list_missing", ssh_sftp:list_dir(Ch, "nodir")),
    pr("del_dir_nonempty", ssh_sftp:del_dir(Ch, "sub")),
    pr("delete_in_sub", ssh_sftp:delete(Ch, "sub/b.txt")),
    pr("del_dir_empty", ssh_sftp:del_dir(Ch, "sub")),

    %% large multi-packet transfer integrity (spans many SSH_FXP_DATA packets);
    %% report only the size + a content hash so the line stays deterministic.
    Big = list_to_binary([<<(I rem 256)>> || I <- lists:seq(1, 262144)]),
    ok = ssh_sftp:write_file(Ch, "big.bin", Big),
    {ok, BigBack} = ssh_sftp:read_file(Ch, "big.bin"),
    pr("big", {byte_size(BigBack), BigBack =:= Big, crypto:hash(md5, BigBack)}),

    ssh_sftp:stop_channel(Ch),
    ssh:close(Conn),
    halt(0).

pr(Tag, Val) -> io:format("~s=~p~n", [Tag, Val]).
srt({ok, L}) -> {ok, lists:sort(L)};
srt(X) -> X.

%% Mask volatile/host-specific #file_info fields (times, inode, uid/gid, links,
%% device) keeping the portable, protocol-meaningful ones: size, type, access,
%% mode.
mask_fi(FI) ->
    {file_info, Size, Type, Access, _Atime, _Mtime, _Ctime, Mode,
     _Links, _MajD, _MinD, _Inode, _Uid, _Gid} = FI,
    {file_info, Size, Type, Access, Mode}.
"##;

/// Write the shared SFTP probe into a tempdir and return its path.
fn write_probe() -> PathBuf {
    let dir = tempdir("probe");
    let script = dir.join("sftp_probe.escript");
    std::fs::write(&script, SFTP_PROBE).expect("write sftp probe escript");
    script
}

/// Run the probe and return its normalized, sorted result lines (the `tag=...`
/// lines only -- ssh/crypto report noise on stderr is dropped). A fresh work
/// dir per run keeps the runs independent.
fn run_probe(mut cmd: Command, script: &Path, tag: &str) -> Vec<String> {
    let work = tempdir(tag);
    let out = cmd
        .arg(script)
        .arg(&work)
        .output()
        .unwrap_or_else(|e| panic!("spawn {tag} sftp probe: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines: Vec<String> = stdout
        .lines()
        .filter(|l| {
            l.split_once('=').is_some_and(|(k, _)| {
                !k.is_empty() && k.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
            })
        })
        .map(str::to_owned)
        .collect();
    lines.sort();
    assert!(
        !lines.is_empty(),
        "{tag} sftp probe produced no result lines (exit={:?})\nstdout:\n{stdout}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr),
    );
    lines
}

/// The differential gate: the full SFTP surface (channel + protocol + file)
/// must produce identical results under DREAM and under C BEAM.
///
/// Self-skips cleanly (no failure) when the `mise`-pinned OTP 29.0.1 is not
/// installed, so a box without `mise install` does not red the suite.
#[test]
fn dream_sftp_matches_otp_end_to_end() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_sftp_matches_otp_end_to_end requires mise OTP 29.0.1 (run `mise install`)"
        );
        return;
    };

    let probe = write_probe();

    // OTP oracle: the exact result lines DREAM must reproduce.
    let otp_lines = run_probe(Command::new(otp_bin(&otp_root, "escript")), &probe, "otp");

    // DREAM: both the SFTP server and client in one DREAM VM over loopback,
    // consuming OTP's own ssh `.beam` from the install tree.
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("escript")
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream_lines = run_probe(dream_cmd, &probe, "dream");

    assert_eq!(
        dream_lines,
        otp_lines,
        "DREAM SFTP surface diverged from C BEAM.\nDREAM:\n{}\nOTP:\n{}",
        dream_lines.join("\n"),
        otp_lines.join("\n"),
    );
}
