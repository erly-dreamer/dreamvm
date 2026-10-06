//! Differential sweep of the `filename` module vs OTP 29.0.5.
//!
//! `filename` is pure OTP stdlib bytecode -- DREAM does not intercept it as a
//! BIF. It runs `filename.beam` on DREAM and bottoms out in the lower-level
//! string / binary / unicode / `os:getenv` BIF surface DREAM does own
//! (`dreamvm-bif-erlang`, plus the erly string/unicode tables). This test
//! exercises the whole stack end-to-end through `dreamvm escript` -- the real
//! bytecode path -- and asserts every result matches OTP 29.0.5's `escript` on
//! the same battery.
//!
//! ## Surface covered
//!
//! `join/1,2` (including the load-bearing absolute-component-reset, trailing
//! slashes, empty/`.`/`..` components, mixed list/binary chardata, atom
//! components, Windows volume components), `split/1`, `dirname/1`,
//! `basename/1,2` (suffix stripping, including the whole-name-is-suffix and
//! longer-suffix edges), `rootname/1,2`, `extension/1` (dotfiles, multi-dot,
//! trailing dot, dot-in-directory), `pathtype/1`
//! (absolute|relative|volumerelative), `nativename/1`, `flatten/1`,
//! `absname/2` + `absname_join/2` (rooted so the result is deterministic),
//! `safe_relative_path/1` (REMOVED in OTP 29 -> `undef` at runtime -- DREAM must
//! also lack it, not ship a stale copy), `validate/1` (OTP 27+), and
//! `basedir/2,3` (the XDG dirs -- user_cache/user_config/user_data/user_log and
//! site_config/site_data, the `author`/`version`/`os` option map, and the
//! `os => darwin | windows` path shapes). The string-vs-binary contract
//! (`filename` returns the type it was handed) is asserted by printing each
//! result with `~0p`, which renders `"list"` and `<<"binary">>` distinctly.
//!
//! ## Environment control
//!
//! `basedir/2,3` reads `HOME` and the `XDG_*` env vars. The test pins them to
//! fixed values (so the XDG path construction is deterministic) and feeds the
//! SAME environment to both VMs -- the differential, not the absolute paths, is
//! the contract. Two passes run: one with the `XDG_*` vars empty (default-path
//! construction from `HOME`) and one with them populated (env-override paths,
//! including multi-entry `XDG_*_DIRS` split on `:`).
//!
//! ## Result of the 2026-06-20 sweep
//!
//! Clean: DREAM matches OTP 29.0.5 on every case in the battery. No filename
//! divergence was found; this test locks that parity against regression.

mod support;

use support::{TempFile, executable_tempfile, otp_root};

use std::path::{Path, PathBuf};
use std::process::Command;

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// One differential case: a label and an Erlang expression (spliced into the
/// generated escript verbatim) that evaluates to the value under test.
struct Case {
    label: &'static str,
    expr: &'static str,
}

const fn c(label: &'static str, expr: &'static str) -> Case {
    Case { label, expr }
}

/// Cases cover `filename:*` and its native filename codec. The escript prints
/// each `~0p` rendering so the string-vs-binary result type is observable. A small
/// number of cases probe raise paths (`join([])`, the removed
/// `safe_relative_path/1`); those are wrapped so the result is a comparable
/// term rather than an abort.
#[rustfmt::skip]
const CASES: &[Case] = &[
    // --- join/1,2: the absolute-component-reset is the load-bearing rule ---
    c("join2/a,b", "filename:join(\"a\",\"b\")"),
    c("join2/abs-reset", "filename:join(\"a\",\"/b\")"),
    c("join1/abs-reset", "filename:join([\"a\",\"/b\",\"c\"])"),
    c("join1/trailing", "filename:join([\"a/\",\"b\"])"),
    c("join1/empty-comp", "filename:join([\"a\",\"\",\"b\"])"),
    c("join1/dot", "filename:join([\"a\",\".\",\"b\"])"),
    c("join1/dotdot", "filename:join([\"a\",\"..\",\"b\"])"),
    c("join1/single", "filename:join([\"a\"])"),
    c("join1/single-trailing", "filename:join([\"a/\"])"),
    c("join1/root-only", "filename:join([\"/\"])"),
    c("join1/double-slash-comp", "filename:join([\"//\",\"a\"])"),
    c("join2/trailing-slash-left", "filename:join(\"a/\",\"b\")"),
    c("join2/dot-left", "filename:join(\".\",\"b\")"),
    c("join2/empty-left", "filename:join(\"\",\"b\")"),
    c("join2/empty-right", "filename:join(\"a\",\"\")"),
    c("join2/root-left", "filename:join(\"/\",\"b\")"),
    c("join1/bin", "filename:join([<<\"a\">>,<<\"b\">>])"),
    c("join2/bin", "filename:join(<<\"a\">>,<<\"b\">>)"),
    c("join2/bin-abs-reset", "filename:join(<<\"a\">>,<<\"/b\">>)"),
    c("join1/mixed-bin-list", "filename:join([<<\"a\">>,\"b\"])"),
    c("join1/bin-trailing", "filename:join([<<\"a/\">>,<<\"b\">>])"),
    c("join2/multi-slash-mid", "filename:join(\"a//b\",\"c\")"),
    c("join1/three-dots", "filename:join([\"a\",\"...\",\"b\"])"),
    c("join2/atom-arg", "filename:join(usr,local)"),
    c("join1/atom-list", "filename:join([usr,local,bin])"),
    c("join1/deep-trailing", "filename:join([\"/usr/\",\"/local/\",\"bin\"])"),
    c("join1/win-vol-list", "filename:join([\"C:\",\"windows\"])"),
    c("join2/dotslash", "filename:join(\"./a\",\"b\")"),
    c("join1/empty", "try filename:join([]) catch Cl:Rs -> {Cl,Rs} end"),
    c("join1/abs-mid-bin", "filename:join([<<\"a\">>,<<\"/b\">>,<<\"c\">>])"),
    c("join1/deep-iolist", "filename:join([[\"a\",\"b\"],\"c\"])"),
    // --- split/1 ---
    c("split/abs", "filename:split(\"/usr/local/bin\")"),
    c("split/rel", "filename:split(\"foo/bar\")"),
    c("split/trailing", "filename:split(\"foo/bar/\")"),
    c("split/double-slash", "filename:split(\"/usr//local\")"),
    c("split/root", "filename:split(\"/\")"),
    c("split/empty", "filename:split(\"\")"),
    c("split/dot", "filename:split(\"./foo\")"),
    c("split/leading-double", "filename:split(\"//foo/bar\")"),
    c("split/bin", "filename:split(<<\"/usr/local\">>)"),
    c("split/bin-rel", "filename:split(<<\"foo/bar\">>)"),
    c("split/win-vol", "filename:split(\"a:/msdev/include\")"),
    // --- dirname/1 ---
    c("dirname/abs", "filename:dirname(\"/usr/src/kalle.erl\")"),
    c("dirname/rel", "filename:dirname(\"foo/bar.erl\")"),
    c("dirname/nodir", "filename:dirname(\"kalle.erl\")"),
    c("dirname/trailing", "filename:dirname(\"/usr/src/\")"),
    c("dirname/root", "filename:dirname(\"/\")"),
    c("dirname/empty", "filename:dirname(\"\")"),
    c("dirname/double-slash", "filename:dirname(\"/usr//src\")"),
    c("dirname/dot", "filename:dirname(\".\")"),
    c("dirname/bin", "filename:dirname(<<\"/usr/src/x.erl\">>)"),
    c("dirname/bin-nodir", "filename:dirname(<<\"x.erl\">>)"),
    c("dirname/iolist", "filename:dirname([\"/usr\",\"/src/k.erl\"])"),
    // --- basename/1,2 (suffix stripping is the load-bearing edge) ---
    c("basename1/abs", "filename:basename(\"/usr/src/kalle.erl\")"),
    c("basename1/nodir", "filename:basename(\"kalle.erl\")"),
    c("basename1/trailing", "filename:basename(\"/usr/src/\")"),
    c("basename1/root", "filename:basename(\"/\")"),
    c("basename1/empty", "filename:basename(\"\")"),
    c("basename1/dot", "filename:basename(\".\")"),
    c("basename1/bin", "filename:basename(<<\"/usr/src/k.erl\">>)"),
    c("basename1/iolist", "filename:basename([\"/usr/\",\"src/\",\"k.erl\"])"),
    c("basename2/suffix", "filename:basename(\"/usr/src/kalle.erl\",\".erl\")"),
    c("basename2/suffix-nomatch", "filename:basename(\"/usr/src/kalle.beam\",\".erl\")"),
    c("basename2/suffix-partial", "filename:basename(\"foo.erl.tmp\",\".tmp\")"),
    c("basename2/suffix-eq", "filename:basename(\".erl\",\".erl\")"),
    c("basename2/suffix-whole", "filename:basename(\"/x/.erl\",\".erl\")"),
    c("basename2/no-ext", "filename:basename(\"/usr/src/kalle\",\".erl\")"),
    c("basename2/bin", "filename:basename(<<\"/usr/src/k.erl\">>,<<\".erl\">>)"),
    c("basename2/multi-suffix", "filename:basename(\"a.b.c\",\".c\")"),
    c("basename2/suffix-with-dir", "filename:basename(\"/p/a.b.c\",\".b.c\")"),
    c("basename2/suffix-longer", "filename:basename(\"a.erl\",\".xerl\")"),
    // --- rootname/1,2 ---
    c("rootname1/ext", "filename:rootname(\"/beam.src/kalle.erl\")"),
    c("rootname1/noext", "filename:rootname(\"/beam.src/kalle\")"),
    c("rootname1/multidot", "filename:rootname(\"foo.tar.gz\")"),
    c("rootname1/dotfile", "filename:rootname(\"/x/.bashrc\")"),
    c("rootname1/trailing-dot", "filename:rootname(\"foo.\")"),
    c("rootname1/bin", "filename:rootname(<<\"a.erl\">>)"),
    c("rootname1/trailing-slash", "filename:rootname(\"foo.txt/\")"),
    c("rootname2/match", "filename:rootname(\"/beam.src/foo.erl\",\".erl\")"),
    c("rootname2/nomatch", "filename:rootname(\"/beam.src/foo.beam\",\".erl\")"),
    c("rootname2/bin", "filename:rootname(<<\"a.erl\">>,<<\".erl\">>)"),
    // --- extension/1 (dotfiles + multi-dot are the load-bearing edges) ---
    c("extension/simple", "filename:extension(\"foo.erl\")"),
    c("extension/multidot", "filename:extension(\"foo.tar.gz\")"),
    c("extension/none", "filename:extension(\"foo\")"),
    c("extension/dotfile", "filename:extension(\"/x/.bashrc\")"),
    c("extension/dotfile-bare", "filename:extension(\".bashrc\")"),
    c("extension/trailing-dot", "filename:extension(\"foo.\")"),
    c("extension/dir-dot", "filename:extension(\"/a.b/c\")"),
    c("extension/dir-dot-noext", "filename:extension(\"a.b/c\")"),
    c("extension/empty", "filename:extension(\"\")"),
    c("extension/bin", "filename:extension(<<\"foo.tar.gz\">>)"),
    c("extension/bin-dotfile", "filename:extension(<<\".bashrc\">>)"),
    c("extension/double-dot", "filename:extension(\"foo..erl\")"),
    c("extension/trailing-slash", "filename:extension(\"foo.txt/\")"),
    c("extension/multi-trailing-dot", "filename:extension(\"foo...\")"),
    c("extension/iolist", "filename:extension([\"foo\",\".tar\",\".gz\"])"),
    // --- pathtype/1 ---
    c("pathtype/abs", "filename:pathtype(\"/usr/local\")"),
    c("pathtype/rel", "filename:pathtype(\"foo/bar\")"),
    c("pathtype/dot", "filename:pathtype(\"./foo\")"),
    c("pathtype/empty", "filename:pathtype(\"\")"),
    c("pathtype/bin-abs", "filename:pathtype(<<\"/usr\">>)"),
    c("pathtype/bin-rel", "filename:pathtype(<<\"foo\">>)"),
    c("pathtype/atom", "filename:pathtype(foo)"),
    c("pathtype/double-slash", "filename:pathtype(\"//foo\")"),
    c("pathtype/win-vol", "filename:pathtype(\"a:/foo\")"),
    // --- nativename/1 (unix: a no-op apart from cleanup) ---
    c("nativename/abs", "filename:nativename(\"/usr/local/bin\")"),
    c("nativename/rel", "filename:nativename(\"foo/bar\")"),
    c("nativename/bin", "filename:nativename(<<\"/usr/local\">>)"),
    c("nativename/trailing", "filename:nativename(\"/usr/local/\")"),
    // --- flatten/1 ---
    c("flatten/list", "filename:flatten(\"/usr/local\")"),
    c("flatten/iolist", "filename:flatten([\"/usr\",[\"/local\",\"/bin\"]])"),
    c("flatten/bin", "filename:flatten(<<\"/usr/local\">>)"),
    c("flatten/mixed", "filename:flatten([<<\"/usr\">>,\"/local\"])"),
    c("flatten/atom", "filename:flatten(foo)"),
    // --- absname/2 + absname_join/2 (rooted, so deterministic) ---
    c("absname2/rel", "filename:absname(\"foo/bar\",\"/usr/local\")"),
    c("absname2/abs", "filename:absname(\"/foo/bar\",\"/usr/local\")"),
    c("absname2/dot", "filename:absname(\".\",\"/usr/local\")"),
    c("absname2/dotdot", "filename:absname(\"..\",\"/usr/local\")"),
    c("absname2/bin", "filename:absname(<<\"foo\">>,<<\"/usr\">>)"),
    c("absname2/empty", "filename:absname(\"\",\"/usr/local\")"),
    c("absname_join/rel", "filename:absname_join(\"/usr/local\",\"foo/bar\")"),
    c("absname_join/abs", "filename:absname_join(\"/usr/local\",\"/foo\")"),
    c("absname_join/bin", "filename:absname_join(<<\"/usr\">>,<<\"foo\">>)"),
    // --- safe_relative_path/1: REMOVED in OTP 29 -> undef at runtime ---
    c("srp/simple", "try filename:safe_relative_path(\"foo/bar\") catch Cl:Rs -> {Cl,Rs} end"),
    c("srp/dotdot-escape", "try filename:safe_relative_path(\"foo/../bar\") catch Cl:Rs -> {Cl,Rs} end"),
    c("srp/abs", "try filename:safe_relative_path(\"/foo\") catch Cl:Rs -> {Cl,Rs} end"),
    // --- validate/1 (OTP 27+) ---
    c("validate/ok", "filename:validate(\"foo/bar\")"),
    c("validate/null", "filename:validate(\"foo\\0bar\")"),
    c("validate/bin", "filename:validate(<<\"foo/bar\">>)"),
    // --- basedir/2,3: XDG dirs. Default-path construction from HOME (the
    //     XDG_* vars are emptied by the harness for this group). ---
    c("basedir/user_cache", "filename:basedir(user_cache,\"App\")"),
    c("basedir/user_config", "filename:basedir(user_config,\"App\")"),
    c("basedir/user_data", "filename:basedir(user_data,\"App\")"),
    c("basedir/user_log", "filename:basedir(user_log,\"App\")"),
    c("basedir/site_config", "filename:basedir(site_config,\"App\")"),
    c("basedir/site_data", "filename:basedir(site_data,\"App\")"),
    c("basedir3/author-ver", "filename:basedir(user_config,\"App\",#{author=>\"Me\",version=>\"1.0\"})"),
    c("basedir3/version-only", "filename:basedir(user_data,\"App\",#{version=>\"2.5\"})"),
    c("basedir3/os-linux", "filename:basedir(user_data,\"App\",#{os=>linux})"),
    c("basedir/user_cache-bin", "filename:basedir(user_cache,<<\"App\">>)"),
    // os override: darwin and windows path shapes (env-independent).
    c("basedir3/darwin-cache", "filename:basedir(user_cache,\"App\",#{os=>darwin})"),
    c("basedir3/darwin-config", "filename:basedir(user_config,\"App\",#{os=>darwin})"),
    c("basedir3/darwin-data", "filename:basedir(user_data,\"App\",#{os=>darwin})"),
    c("basedir3/darwin-log", "filename:basedir(user_log,\"App\",#{os=>darwin})"),
    c("basedir3/darwin-sitecfg", "filename:basedir(site_config,\"App\",#{os=>darwin})"),
    c("basedir3/darwin-sitedata", "filename:basedir(site_data,\"App\",#{os=>darwin})"),
    c("basedir3/windows-cache", "filename:basedir(user_cache,\"App\",#{os=>windows})"),
    c("basedir3/windows-config", "filename:basedir(user_config,\"App\",#{os=>windows})"),
    c("basedir3/windows-data", "filename:basedir(user_data,\"App\",#{os=>windows})"),
    c("basedir3/windows-log", "filename:basedir(user_log,\"App\",#{os=>windows})"),
    // Native codec used by prim_file:encode_path before metadata operations.
    // Unix uses a single NUL terminator; Windows has a distinct wide codec.
    #[cfg(unix)]
    c("native-codec/empty-list", "prim_file:internal_name2native([])"),
    #[cfg(unix)]
    c("native-codec/empty-binary", "prim_file:internal_name2native(<<>>)"),
    #[cfg(unix)]
    c("native-codec/raw-binary", "prim_file:internal_name2native(<<255,254,97>>)"),
    #[cfg(unix)]
    c("native-codec/nested-unicode", "prim_file:internal_name2native([97,[16#e9,[],[16#1f642]],98])"),
    #[cfg(unix)]
    c("native-codec/byte-view", "begin <<_:3, View:2/binary, _:5>> = <<0:3,97,98,0:5>>, prim_file:internal_name2native(View) end"),
    #[cfg(unix)]
    c("native-codec/nul", "prim_file:internal_name2native(<<97,0,98>>)"),
    #[cfg(unix)]
    c("native-codec/improper", "prim_file:internal_name2native([97|98])"),
    #[cfg(unix)]
    c("native-codec/nested-binary", "prim_file:internal_name2native([97,<<98>>])"),
    // --- unicode + chardata round-trips ---
    c("uni/join", "filename:join(\"foo\",\"\\x{e9}t\\x{e9}\")"),
    c("uni/basename", "filename:basename(\"/x/caf\\x{e9}.txt\")"),
    c("uni/ext", "filename:extension(\"caf\\x{e9}.txt\")"),
    c("uni/bin-utf8", "filename:basename(<<\"/x/caf\",16#C3,16#A9,\".txt\">>)"),
    c("uni/split", "filename:split(\"/\\x{e9}/\\x{fc}\")"),
    c("uni/rootname", "filename:rootname(\"\\x{e9}.erl\")"),
];

/// `basedir/2,3` cases whose result is env-dependent: re-run them in a second
/// pass with the `XDG_*` vars populated to exercise the env-override paths
/// (and multi-entry `XDG_*_DIRS` split on `:`). Labelled identically; the
/// env-override pass uses the same battery, so the assertion below covers both
/// environments.
#[rustfmt::skip]
const ENV_DEFAULT: &[(&str, &str)] = &[
    ("HOME", "/home/tester"),
    ("XDG_CACHE_HOME", ""),
    ("XDG_CONFIG_HOME", ""),
    ("XDG_DATA_HOME", ""),
    ("XDG_CONFIG_DIRS", ""),
    ("XDG_DATA_DIRS", ""),
];

#[rustfmt::skip]
const ENV_OVERRIDE: &[(&str, &str)] = &[
    ("HOME", "/home/tester"),
    ("XDG_CACHE_HOME", "/c/cache"),
    ("XDG_CONFIG_HOME", "/c/cfg"),
    ("XDG_DATA_HOME", "/c/data"),
    ("XDG_CONFIG_DIRS", "/etc/a:/etc/b"),
    ("XDG_DATA_DIRS", "/d/a:/d/b"),
];

/// Build an escript that prints one `Idx|Body` line per case, where `Body` is
/// the `~0p` rendering of the result (single line, string-vs-binary visible).
fn build_battery_escript() -> String {
    let mut body = String::from("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n");
    for (i, case) in CASES.iter().enumerate() {
        body.push_str(&format!("    run({i}, fun() -> {} end),\n", case.expr));
    }
    body.push_str("    halt(0).\n");
    body.push_str(
        "run(I, F) ->\n\
         \x20   R = try F() catch Cl:Rs -> {'EXIT',{Cl,Rs}} end,\n\
         \x20   io:format(\"~b|~0p~n\", [I, R]).\n",
    );
    body
}

fn write_escript(body: &str) -> TempFile {
    executable_tempfile("filename-sweep", ".escript", body)
}

/// Run `escript script` under the given binary with the given env, returning
/// the `Idx|Body` result lines. `prefix_args` lets the dream binary take the
/// `escript` subcommand.
fn run_battery(
    bin: &Path,
    prefix_args: &[&str],
    script: &Path,
    otp_root: &Path,
    env: &[(&str, &str)],
) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn escript battery");
    // Keep only `<idx>|...` result lines. The OTP `escript` compiler prints
    // `removed`/`deprecated` warnings (`%   NN| ...`) to stdout for the
    // safe_relative_path cases; those start with `%` and a space, never a
    // digit, so a leading-digit check drops them cleanly.
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|')
                .is_some_and(|(idx, _)| !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|l| l.to_string())
        .collect()
}

/// DREAM (`dreamvm escript`, the real `filename.beam` + DREAM string/binary BIF
/// path) reproduces OTP 29.0.5 (`escript`) on the whole `filename` battery,
/// byte-for-byte, under both the default-XDG and override-XDG environments.
/// OTP runs live as a sanity gate so a pinned-OTP baseline shift fails loudly
/// rather than silently re-pinning.
#[test]
fn dream_filename_sweep_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_escript(&build_battery_escript());
    let otp_escript = otp_bin(&otp_root, "escript");

    for env in [ENV_DEFAULT, ENV_OVERRIDE] {
        let otp_lines = run_battery(&otp_escript, &[], &script, &otp_root, env);
        assert_eq!(
            otp_lines.len(),
            CASES.len(),
            "sanity: OTP 29.0.5 did not produce one result line per filename case \
             (env {env:?}); got {} of {}",
            otp_lines.len(),
            CASES.len(),
        );

        let dream_lines = run_battery(&dream_bin(), &["escript"], &script, &otp_root, env);

        // Per-case comparison: report the first divergence by its case label so
        // a failure points straight at the offending `filename:*` call rather
        // than at a line index.
        for (i, (otp, dream)) in otp_lines.iter().zip(dream_lines.iter()).enumerate() {
            assert_eq!(
                dream, otp,
                "DREAM filename diverged from OTP 29.0.5 on case `{}` (env {env:?})",
                CASES[i].label,
            );
        }
        assert_eq!(
            dream_lines.len(),
            otp_lines.len(),
            "DREAM produced a different number of filename result lines than OTP (env {env:?})"
        );
    }
}
