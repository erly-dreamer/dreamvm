//! Boot a real Elixir `mix release` (mode `:embedded`, the release default)
//! end-to-end on DREAM.
//!
//! ## What this lane pins
//!
//! `dreamvm daemon --release-root <rel>` must drive an embedded Elixir
//! release's generated boot script to a live node and confirm:
//!   (a) the release's `Application.start` runs (the app + its deps reach
//!       `started`),
//!   (b) `Config.Provider` runtime config from `config/runtime.exs` is applied
//!       and readable via `Application.get_env` (the probe observes the RUNTIME
//!       value `:runtime_hello`, NOT the compile-time `:compile_time_default`),
//!   (c) a released module function is callable (`Relprobe.ping/0`),
//!   (d) the node stays up then shuts down cleanly (`init:stop/0`, exit 0).
//!
//! The fixture app (`tests/fixtures/release_probe`) emits each observation as a
//! `RELBOOT:key=term` line from `Relprobe.Application.start/2`. The SAME release
//! is booted on the selected reference `erl` and on DREAM; the lines must
//! match -- OTP is the oracle (ADR 0008).
//!
//! ## The gap this lane closed
//!
//! After KA-5 landed the `{path,Dirs}` `$ROOT` expansion, an embedded Elixir
//! release still failed to boot: its `start.script` carries `{path,Dirs}`
//! directives whose entries reference `$RELEASE_LIB` (the `-boot_var RELEASE_LIB`
//! the release wrapper passes), placing the `elixir`, `Config.Provider`,
//! `logger`, and per-app ebins. DREAM's `BootExecutor` only expanded `$ROOT`, so
//! every `$RELEASE_LIB/...` entry was SKIPPED -> `Elixir.Access` (and then
//! `Elixir.Config.Provider`) were not on the code path -> `primLoad` failed
//! `nofile`. This lane adds `-boot_var`/`--boot-var` support: the daemon captures
//! `--boot-var VAR VALUE` pairs and threads them into the `BootExecutor`, whose
//! `{path,Dirs}` expansion now resolves `$RELEASE_LIB` (and any other
//! boot-var) in addition to `$ROOT`.
//!
//! The test builds a real release and spawns both runtimes. It skips cleanly
//! when the reference OTP or Elixir installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{elixir_root, otp_root};

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The committed fixture mix project.
fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("release_probe")
}

/// The active release version dir under `<rel>/releases/<vsn>`.
struct Release {
    /// `<rel>` root (contains `bin/`, `lib/`, `releases/`).
    root: PathBuf,
    /// `<rel>/releases/<vsn>`.
    vsn_dir: PathBuf,
    /// The ERTS version the release was assembled for, from `start_erl.data`.
    erts_vsn: String,
}

impl Release {
    /// `<rel>/erts-<erts_vsn>`, where a release that bundles ERTS keeps it.
    fn bundled_erts(&self) -> PathBuf {
        self.root.join(format!("erts-{}", self.erts_vsn))
    }
}

/// `PATH` led by `dir`, followed by the entries of `rest`.
fn path_led_by(dir: &Path, rest: &str) -> std::ffi::OsString {
    std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(rest)))
        .expect("join PATH entries")
}

/// Build the fixture into a `mix release` (embedded mode) in `work`.
/// Returns the assembled release layout. Panics on a build failure (a build
/// break is a real failure, not a skip).
fn build_release(work: &Path, otp_root: &Path, elixir_root: &Path) -> Release {
    build_release_with_erts(work, otp_root, elixir_root, true)
}

/// Build the fixture with either Mix's default bundled ERTS or the documented
/// target-PATH mode. The latter is the release shape whose generated
/// `bin/<app>` script can select DREAM's `erl` compatibility entry directly.
fn build_release_with_erts(
    work: &Path,
    otp_root: &Path,
    elixir_root: &Path,
    include_erts: bool,
) -> Release {
    let proj = work.join("relprobe");
    support::copy_tree(&fixture_root(), &proj, &["_build", "deps"]);
    if !include_erts {
        let manifest = proj.join("mix.exs");
        let original = std::fs::read_to_string(&manifest).expect("read release fixture manifest");
        let edited = original.replace(
            "relprobe: [\n          include_executables_for:",
            "relprobe: [\n          include_erts: false,\n          include_executables_for:",
        );
        assert_ne!(
            edited, original,
            "release fixture manifest insertion point drifted: the release block was not edited"
        );
        std::fs::write(&manifest, edited).expect("select target-PATH ERTS mode");
    }

    let mut command = Command::new(elixir_root.join("bin").join("mix"));
    command
        .arg("release")
        .arg("--overwrite")
        .current_dir(&proj)
        .env("PATH", support::toolchains_path(&[otp_root, elixir_root]))
        .env("MIX_ENV", "prod")
        // The fixture is pure UTF-8 ASCII; silence the latin1 locale warning so
        // it never pollutes the build's stderr diagnostics.
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let out = support::run_bounded(command, Duration::from_secs(60));
    assert!(
        !out.timed_out && out.status.success(),
        "mix release failed (timed out: {}):\nstdout:\n{}\nstderr:\n{}",
        out.timed_out,
        out.stdout,
        out.stderr,
    );

    let root = proj.join("_build/prod/rel/relprobe");
    let releases = root.join("releases");
    // start_erl.data is exactly "<erts-vsn> <rel-vsn>"; the rel-vsn names the
    // active dir.
    let start_erl =
        std::fs::read_to_string(releases.join("start_erl.data")).expect("read start_erl.data");
    let fields: Vec<&str> = start_erl.split_whitespace().collect();
    let [erts_vsn, vsn] = fields[..] else {
        panic!("start_erl.data must hold `<erts-vsn> <rel-vsn>`, got {start_erl:?}");
    };
    let vsn_dir = releases.join(vsn);
    assert!(
        vsn_dir.join("start.boot").is_file(),
        "release missing start.boot at {vsn_dir:?}"
    );
    Release {
        root,
        vsn_dir,
        erts_vsn: erts_vsn.to_owned(),
    }
}

/// A generated Mix launcher with `include_erts: false` resolves `erl` from the
/// target PATH. Run that unmodified `bin/<app>` script once with pinned OTP and
/// once with DREAM's basename entry. This covers the release wrapper's real
/// `--boot-var RELEASE_LIB ...` translation instead of reconstructing its
/// environment and boot flags in the test.
#[cfg(unix)]
#[test]
fn mix_release_bin_script_runs_on_dream_from_target_path() {
    use std::os::unix::fs::symlink;

    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let work = support::tempdir("mix-release-bin-script");
    let rel = build_release_with_erts(&work, &otp_root, &elixir_root, false);
    let bundled: Vec<_> = std::fs::read_dir(&rel.root)
        .expect("list the release root")
        .map(|entry| entry.expect("read a release root entry").file_name())
        .filter(|name| name.to_string_lossy().starts_with("erts-"))
        .collect();
    assert!(
        bundled.is_empty(),
        "include_erts:false must leave runtime selection to the target PATH, found {bundled:?}"
    );

    let dream_path = work.join("dream-path");
    std::fs::create_dir(&dream_path).expect("create DREAM compatibility PATH");
    symlink(support::dream_bin(), dream_path.join("erl")).expect("create DREAM erl entry");
    symlink(support::dream_bin(), dream_path.join("run_erl")).expect("create DREAM run_erl entry");

    let wrapper = rel.root.join("bin/relprobe");
    let system_path = "/usr/bin:/bin";

    let mut otp = Command::new(&wrapper);
    otp.arg("start")
        .env("PATH", path_led_by(&otp_root.join("bin"), system_path))
        .env("RELEASE_DISTRIBUTION", "none")
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let otp_output = run_bounded(otp, "OTP release wrapper");

    let mut dream = Command::new(&wrapper);
    dream
        .arg("start")
        .env("PATH", path_led_by(&dream_path, system_path))
        .env("RELEASE_DISTRIBUTION", "none")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let dream_output = run_bounded(dream, "DREAM release wrapper");

    let otp = relboot_lines(&otp_output);
    let dream = relboot_lines(&dream_output);
    assert!(
        !otp.is_empty(),
        "OTP wrapper produced no observations:\n{otp_output}"
    );
    assert_eq!(
        dream, otp,
        "the unmodified target-PATH release wrapper must select DREAM and preserve OTP behavior\n\
         DREAM:\n{dream_output}\nOTP:\n{otp_output}"
    );

    // The generated `daemon` command selects the standalone `run_erl`
    // basename from the same target PATH. The fixture halts itself after boot;
    // its observations must reach run_erl's first rotating log before the FIFO
    // pair is cleaned up.
    let mut daemon = Command::new(&wrapper);
    daemon
        .arg("daemon")
        .env("PATH", path_led_by(&dream_path, system_path))
        .env("RELEASE_DISTRIBUTION", "none")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let launch = daemon.output().expect("launch generated release daemon");
    assert!(
        launch.status.success(),
        "generated release daemon failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&launch.stdout),
        String::from_utf8_lossy(&launch.stderr)
    );
    let log = rel.root.join("tmp/log/erlang.log.1");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let contents = std::fs::read_to_string(&log).unwrap_or_default();
        if contents.contains("RELBOOT:shutdown=clean") {
            assert!(contents.contains("RELBOOT:greeting=runtime_hello"));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "generated release daemon did not complete through run_erl:\n{contents}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A release that bundles C ERTS bakes an absolute
/// `ERTS_BIN="$SCRIPT_PATH"/../../erts-<vsn>/bin/` into every generated
/// script, so leading `PATH` with DREAM never reaches it. `dreamvm link
/// --release-root` overlays that one directory instead of rewriting the
/// scripts, which the release tool would regenerate on the next build.
///
/// The same unmodified `bin/<app>` script is run three times on the SAME
/// release: on its bundled C ERTS (the oracle), after the overlay (DREAM), and
/// after `--revert` (C ERTS again). All three must agree, and the reverted
/// tree must be byte-identical to the one that was assembled.
#[cfg(unix)]
#[test]
fn bundled_erts_release_runs_on_dream_through_the_link_overlay() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let work = support::tempdir("mix-release-erts-overlay");
    let rel = build_release(&work, &otp_root, &elixir_root);
    let erts_bin = rel.bundled_erts().join("bin");
    assert!(
        erts_bin.join("erl").is_file(),
        "the default release shape must bundle ERTS at {}",
        erts_bin.display()
    );

    // The generated script must select the bundled runtime even with nothing
    // but the system PATH; that is exactly why the overlay exists.
    let system_path = "/usr/bin:/bin";
    let bundled_before = erts_bin_digest(&erts_bin);
    let oracle = relboot_lines(&run_release(&rel, "start", system_path));
    assert!(
        !oracle.is_empty(),
        "the bundled-ERTS release did not boot on its own C ERTS"
    );

    let overlay = Command::new(support::dream_bin())
        .arg("link")
        .arg("--release-root")
        .arg(&rel.root)
        .output()
        .expect("run dreamvm link --release-root");
    assert!(
        overlay.status.success(),
        "dreamvm link --release-root failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&overlay.stdout),
        String::from_utf8_lossy(&overlay.stderr)
    );
    assert!(
        erts_bin.join("erl").is_symlink(),
        "the overlay must take over the bundled erl entry"
    );
    assert!(
        erts_bin.join("erl.erts-displaced").is_file(),
        "the displaced ERTS program must be kept beside its replacement"
    );

    let overlaid = relboot_lines(&run_release(&rel, "start", system_path));
    assert_eq!(
        overlaid, oracle,
        "the unmodified generated script must produce the same observations on \
         DREAM as on the bundled C ERTS"
    );

    // The detached route goes through the overlaid `run_erl` in the same
    // directory. The fixture halts itself, so its observations reach the
    // rotating log before the FIFO pair is removed.
    let launch = Command::new(rel.root.join("bin/relprobe"))
        .arg("daemon")
        .env("PATH", system_path)
        .env("RELEASE_DISTRIBUTION", "none")
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off")
        .output()
        .expect("launch the overlaid release daemon");
    assert!(
        launch.status.success(),
        "overlaid release daemon failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&launch.stdout),
        String::from_utf8_lossy(&launch.stderr)
    );
    let log = rel.root.join("tmp/log/erlang.log.1");
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let contents = std::fs::read_to_string(&log).unwrap_or_default();
        if contents.contains("RELBOOT:shutdown=clean") {
            assert!(contents.contains("RELBOOT:greeting=runtime_hello"));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the overlaid release daemon did not complete through run_erl:\n{contents}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let revert = Command::new(support::dream_bin())
        .arg("link")
        .arg("--release-root")
        .arg(&rel.root)
        .arg("--revert")
        .output()
        .expect("run dreamvm link --revert");
    assert!(
        revert.status.success(),
        "dreamvm link --revert failed:\nstderr:\n{}",
        String::from_utf8_lossy(&revert.stderr)
    );
    assert_eq!(
        erts_bin_digest(&erts_bin),
        bundled_before,
        "--revert must restore the bundled ERTS directory exactly"
    );
    assert_eq!(
        relboot_lines(&run_release(&rel, "start", system_path)),
        oracle,
        "the reverted release must boot on its bundled C ERTS again"
    );
}

/// Run a generated release command with only the system `PATH`, so nothing but
/// the release's own `ERTS_BIN` can select a runtime.
#[cfg(unix)]
fn run_release(rel: &Release, command: &str, path: &str) -> String {
    let mut cmd = Command::new(rel.root.join("bin/relprobe"));
    cmd.arg(command)
        .env("PATH", path)
        .env("RELEASE_DISTRIBUTION", "none")
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    run_bounded(cmd, "generated release command")
}

/// A name-and-kind census of the bundled ERTS directory, enough to prove
/// `--revert` restored it: every entry name, whether it is a symlink, and the
/// size of each regular file.
#[cfg(unix)]
fn erts_bin_digest(erts_bin: &Path) -> Vec<String> {
    let mut rows: Vec<String> = std::fs::read_dir(erts_bin)
        .expect("read the bundled ERTS bin")
        .map(|entry| {
            let entry = entry.expect("bundled ERTS entry");
            let metadata = entry.metadata().expect("bundled ERTS entry metadata");
            let kind = if entry
                .file_type()
                .expect("bundled ERTS entry type")
                .is_symlink()
            {
                "symlink".to_owned()
            } else {
                format!("file:{}", metadata.len())
            };
            format!("{} {kind}", entry.file_name().to_string_lossy())
        })
        .collect();
    rows.sort();
    rows
}

/// The release-wrapper environment the `bin/<app> start` script exports before
/// invoking the BEAM. `Config.Provider`'s `sys.config` init references
/// `{system,<<"RELEASE_ROOT">>,...}` and `{system,<<"RELEASE_SYS_CONFIG">>,...}`,
/// so both VMs need these set or `Config.Provider:boot/0` crashes resolving the
/// runtime config path -- this is release-wrapper parity, not a DREAM gap.
fn release_env(rel: &Release) -> Vec<(OsString, OsString)> {
    let tmp = rel.root.join("tmp");
    std::fs::create_dir_all(&tmp).expect("create RELEASE_TMP");
    vec![
        ("RELEASE_ROOT".into(), rel.root.clone().into_os_string()),
        (
            "RELEASE_SYS_CONFIG".into(),
            rel.vsn_dir.join("sys").into_os_string(),
        ),
        ("RELEASE_NODE".into(), "relprobe".into()),
        ("RELEASE_TMP".into(), tmp.into_os_string()),
        ("ELIXIR_ERL_OPTIONS".into(), "+fnu".into()),
    ]
}

/// Parse `RELBOOT:key=value` lines into an ordered map (order-independent
/// diff). Keys and values are kept exactly as printed; a row without `=` or a
/// repeated key is a broken probe and fails the test.
fn relboot_lines(stdout: &str) -> BTreeMap<String, String> {
    let mut rows = BTreeMap::new();
    for line in stdout.lines().filter_map(|l| l.strip_prefix("RELBOOT:")) {
        let (key, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("malformed RELBOOT row {line:?} in:\n{stdout}"));
        let previous = rows.insert(key.to_string(), value.to_string());
        assert!(
            previous.is_none(),
            "RELBOOT key {key:?} reported twice in:\n{stdout}"
        );
    }
    rows
}

/// The single `RELCONFIG:path=` record, exactly as printed.
fn release_config_path(stdout: &str) -> Option<PathBuf> {
    let mut paths = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("RELCONFIG:path="));
    let first = paths.next()?;
    assert!(
        paths.next().is_none(),
        "RELCONFIG:path reported more than once in:\n{stdout}"
    );
    Some(PathBuf::from(first))
}

/// Boot the release on OTP-29 `erl` directly (the oracle).
fn boot_on_otp(rel: &Release, otp_root: &Path, lib: &Path) -> String {
    let mut cmd = Command::new(otp_root.join("bin").join("erl"));
    cmd.arg("-mode")
        .arg("embedded")
        .arg("-noshell")
        .arg("-boot")
        .arg(rel.vsn_dir.join("start"))
        .arg("-boot_var")
        .arg("RELEASE_LIB")
        .arg(lib)
        .arg("-config")
        .arg(rel.vsn_dir.join("sys"));
    for (k, v) in release_env(rel) {
        cmd.env(k, v);
    }
    run_bounded(cmd, "otp erl")
}

/// Boot the release on DREAM from its release root.
///
/// The test supplies only the registrar address, EPMD mode and `-mode
/// embedded`. This deliberately does not reproduce Mix's generated launcher arguments or
/// environment. Release discovery owns the standard `start.boot`,
/// `RELEASE_LIB`, `sys.config`, `vm.args`, and Config.Provider environment
/// defaults. If this test has to spell any of those out, the release-root
/// interface has regressed into a directory locator rather than a launcher.
fn boot_on_dream(rel: &Release, otp_root: &Path) -> String {
    boot_on_dream_with_env(rel, otp_root, std::iter::empty::<(&str, &Path)>())
}

fn boot_on_dream_with_env<'a>(
    rel: &Release,
    otp_root: &Path,
    environment: impl IntoIterator<Item = (&'a str, &'a Path)>,
) -> String {
    let mut cmd = Command::new(support::dream_bin());
    cmd.arg("daemon")
        .arg("--release-root")
        .arg(&rel.root)
        .arg("--epmd-address")
        .arg("127.0.0.1:0")
        .arg("--epmd-mode")
        .arg("embedded")
        .arg("--")
        .arg("-mode")
        .arg("embedded")
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    for (name, value) in environment {
        cmd.env(name, value);
    }
    run_bounded(cmd, "dreamvm daemon")
}

/// Run `cmd` to completion under a wall-clock bound and return its stdout.
/// The child runs in its own process group with both pipes drained as it runs.
/// The fixture shuts itself down via `init:stop/0`, so a healthy boot exits
/// with status 0 well within the bound; a timeout or any other terminal status
/// fails the test with both streams.
fn run_bounded(mut cmd: Command, label: &str) -> String {
    let run = dreamvm_test::toolchain::spawn_bounded(&mut cmd).wait(Duration::from_secs(40));
    assert!(
        !run.timed_out && run.status.success(),
        "{label} did not exit cleanly (timed_out={}, status={:?}):\nstdout:\n{}\nstderr:\n{}",
        run.timed_out,
        run.status,
        run.stdout,
        run.stderr
    );
    run.stdout
}

/// Boot a real embedded Elixir `mix release` on DREAM and confirm it matches an
/// OTP-29 boot of the same release on every `RELBOOT:` observation: app +
/// dependency apps `started`, `Config.Provider` runtime config applied
/// (`greeting=runtime_hello`), a released module function callable, and a clean
/// `init:stop/0` shutdown.
#[test]
fn mix_release_embedded_boots_on_dream() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let work = support::tempdir("mix-release-embedded-boot");
    let rel = build_release(&work, &otp_root, &elixir_root);
    let lib = rel.root.join("lib");

    let otp_output = boot_on_otp(&rel, &otp_root, &lib);
    let dream_output = boot_on_dream(&rel, &otp_root);
    let otp = relboot_lines(&otp_output);
    let dream = relboot_lines(&dream_output);

    // A no-output OTP run means the oracle itself is broken (env/build wrong).
    assert!(
        !otp.is_empty(),
        "OTP oracle produced no RELBOOT: lines -- the probe/build is broken:\n{otp_output}"
    );
    // A no-output DREAM run means the release did not boot far enough to run the
    // app's start/2 -- the RED state before the `$RELEASE_LIB` boot-var fix
    // (primLoad of Elixir.Access / Config.Provider fails `nofile`).
    assert!(
        !dream.is_empty(),
        "dreamvm daemon --release-root produced NO RELBOOT: lines -- the embedded release \
         did not boot (the {{path,Dirs}} $RELEASE_LIB code path was not applied, \
         so the Elixir/Config.Provider ebins never reached the code path):\n{dream_output}"
    );

    assert_eq!(
        dream.get("deps_started").map(String::as_str),
        Some("true"),
        "the release boot must start kernel, stdlib, elixir and logger before \
         the app's start/2; got {dream:?}"
    );
    // Headline pins: the runtime config applied, and the module call worked.
    assert_eq!(
        dream.get("greeting").map(String::as_str),
        Some("runtime_hello"),
        "Config.Provider must apply config/runtime.exs (greeting=runtime_hello, \
         not the compile-time default); got {dream:?}"
    );
    assert_eq!(
        dream.get("server_greeting").map(String::as_str),
        Some("runtime_hello"),
        "the released server process must read the runtime config; got {dream:?}"
    );
    assert_eq!(
        dream.get("module_call").map(String::as_str),
        Some("pong"),
        "a released module function (Relprobe.ping/0) must be callable; got {dream:?}"
    );
    assert_eq!(
        dream.get("shutdown").map(String::as_str),
        Some("clean"),
        "the node must shut down cleanly via init:stop/0; got {dream:?}:\n{dream_output}"
    );
    // `run_bounded` has already required exit status 0 after `init:stop/0`; the
    // marker alone is printed before the stop begins.

    // Full differential: every observation matches the OTP-29 boot of the SAME
    // release byte-for-byte.
    assert_eq!(
        dream, otp,
        "DREAM boot of the embedded mix release must match OTP-29.\n\
         DREAM: {dream:#?}\nOTP:   {otp:#?}"
    );
}

/// A `-config` in the release's `vm.args` overrides single keys of its
/// `sys.config`, and `runtime.exs` still applies. Mix's config provider then
/// puts the release's own application values back, so the override shows in
/// what `kernel` applied at start. The generated launcher passes both files
/// itself, on OTP and on DREAM; `--release-root` finds them.
#[cfg(unix)]
#[test]
fn vm_args_config_overrides_single_keys_of_the_release() {
    let (Some(otp_root), Some(elixir_root)) = (otp_root(), elixir_root()) else {
        return;
    };
    let work = support::tempdir("mix-release-vm-args-config");
    let rel = build_release_with_erts(&work, &otp_root, &elixir_root, false);
    let extra = work.join("extra");
    std::fs::write(
        extra.with_extension("config"),
        "[{relprobe, [{overridden, vm_args}]},
          {kernel, [{logger_metadata, #{source => vm_args}}]}].",
    )
    .expect("write extra.config");
    let vm_args = rel.vsn_dir.join("vm.args");
    let mut flags = std::fs::read_to_string(&vm_args).expect("read vm.args");
    flags.push_str(&format!("\n-config {}\n", extra.display()));
    std::fs::write(&vm_args, flags).expect("extend vm.args");

    let dream_path = work.join("dream-path");
    std::fs::create_dir(&dream_path).expect("create DREAM compatibility PATH");
    std::os::unix::fs::symlink(support::dream_bin(), dream_path.join("erl"))
        .expect("create DREAM erl entry");
    let launcher = |bin: &Path| {
        let mut command = Command::new(rel.root.join("bin/relprobe"));
        command
            .arg("start")
            .env("PATH", path_led_by(bin, "/usr/bin:/bin"))
            .env("RELEASE_DISTRIBUTION", "none")
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("DREAMVM_RELEASE_ROOT", &rel.root)
            .env("ELIXIR_ERL_OPTIONS", "+fnu")
            .env("RUST_LOG", "off");
        relboot_lines(&run_bounded(command, "release launcher"))
    };
    let otp = launcher(&otp_root.join("bin"));
    for (key, value) in [
        ("greeting", "runtime_hello"),
        ("release_only", "release"),
        ("kernel_source", "vm_args"),
        ("overridden", "release"),
        ("config_files", "2"),
    ] {
        assert_eq!(otp.get(key).map(String::as_str), Some(value), "{otp:?}");
    }
    assert_eq!(launcher(&dream_path), otp, "generated launcher on DREAM");
    let native = relboot_lines(&boot_on_dream(&rel, &otp_root));
    assert_eq!(native, otp, "dreamvm daemon --release-root");
}

#[cfg(unix)]
#[test]
fn mix_release_runtime_config_uses_a_writable_copy() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let work = support::tempdir("mix-release-config-provider-path");
    let rel = build_release(&work, &otp_root, &elixir_root);
    let source = rel.vsn_dir.join("sys.config");
    // Mix's launcher makes its copy decision from this generated header. A
    // true value normally accompanies `reboot_system_after_config`, whose
    // in-process init restart is a separate VM concern. Flip only the launcher
    // marker here so this test isolates copy, immutability, and cleanup while
    // retaining the fixture's already-covered one-pass Config.Provider boot.
    let generated = std::fs::read_to_string(&source).expect("read release sys.config");
    let generated = generated.replace("RUNTIME_CONFIG=false", "RUNTIME_CONFIG=true");
    std::fs::write(&source, generated).expect("enable Mix launcher runtime-copy marker");
    let source_before = std::fs::read(&source).expect("read marked release sys.config");
    assert!(
        source_before
            .windows(b"RUNTIME_CONFIG=true".len())
            .any(|window| window == b"RUNTIME_CONFIG=true"),
        "the real Mix release must declare runtime configuration:\n{}",
        String::from_utf8_lossy(&source_before)
    );

    let runtime_tmp = work.join("runtime-tmp");
    std::fs::create_dir(&runtime_tmp).expect("create writable RELEASE_TMP");
    let _read_only = ReadOnlyTree::new(rel.root.clone());

    let output = boot_on_dream_with_env(&rel, &otp_root, [("RELEASE_TMP", runtime_tmp.as_path())]);
    let observed = relboot_lines(&output);
    assert_eq!(
        observed.get("greeting").map(String::as_str),
        Some("runtime_hello"),
        "the release must boot and apply config/runtime.exs:\n{output}"
    );

    let runtime_config = release_config_path(&output)
        .unwrap_or_else(|| panic!("release did not report RELEASE_SYS_CONFIG:\n{output}"));
    assert!(
        runtime_config.starts_with(&runtime_tmp),
        "RELEASE_SYS_CONFIG must point at the writable runtime copy, got {}",
        runtime_config.display()
    );
    assert_eq!(
        std::fs::read(&source).expect("re-read release sys.config"),
        source_before,
        "runtime configuration must not modify the release tree"
    );
    assert_eq!(
        std::fs::read_dir(&runtime_tmp)
            .expect("read RELEASE_TMP")
            .count(),
        0,
        "DREAM must remove its runtime sys.config copy after shutdown"
    );
}

#[cfg(unix)]
struct ReadOnlyTree(PathBuf);

#[cfg(unix)]
impl ReadOnlyTree {
    fn new(root: PathBuf) -> Self {
        set_tree_read_only(&root, true);
        Self(root)
    }
}

#[cfg(unix)]
impl Drop for ReadOnlyTree {
    fn drop(&mut self) {
        set_tree_read_only(&self.0, false);
    }
}

#[cfg(unix)]
fn set_tree_read_only(path: &Path, read_only: bool) {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::symlink_metadata(path).expect("release tree metadata");
    if metadata.file_type().is_symlink() {
        return;
    }

    if metadata.is_dir() && !read_only {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("make release directory writable");
    }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path).expect("walk release tree") {
            set_tree_read_only(&entry.expect("release tree entry").path(), read_only);
        }
    }
    let mode = match (metadata.is_dir(), read_only) {
        (true, true) => 0o555,
        (true, false) => 0o755,
        (false, true) => 0o444,
        (false, false) => 0o644,
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .expect("change release tree permissions");
}
