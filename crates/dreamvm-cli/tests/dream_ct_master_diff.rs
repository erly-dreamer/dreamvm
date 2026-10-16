//! Differential: `ct_master:run/1` drives a remote test node to completion,
//! against the pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! `ct_master` is Common Test's own multi-node runner: it reads a test spec,
//! resolves node aliases, `spawn_link`s a node controller on each test node,
//! and collects each node's tally back over distribution. Everything
//! `ct_master` owns already worked on DREAM -- spec parsing, aliases, the
//! remote spawn, the remote run, both log trees -- but the master recorded
//! `nodedown` where OTP recorded the node's `{Ok, Failed, {UserSkipped,
//! AutoSkipped}}` tally, and the test node printed `Connection to master node
//! ... is lost. Can't report result!`.
//!
//! It was the same defect as the `?CT_PEER()` row: `ct_master` watches each
//! test node with `erlang:monitor_node(Node, true)`, and DREAM answered that
//! call with an immediate, fabricated `{nodedown, Node}` on a perfectly live
//! connection. The master therefore gave up before the node reported. The
//! mechanism is pinned by `dream_monitor_node_dist_diff`; this test pins the
//! Common Test convention that sits on top of it.
//!
//! # Topology
//!
//! The test node is started out of band as a plain `erl -sname` / `dreamvm erl
//! -sname` node of the engine under test, because `peer` cannot be the starter
//! here (`ct_master` needs the node to outlive the spec). Both engines run the
//! identical spec against the identical suite on a private epmd, each in its
//! own directory so the two log trees never collide.
//!
//! # What is compared
//!
//! * `run_result` -- the shape of `ct_master:run/1`'s return, normalised to
//!   `{spec_count, Result}` so the absolute spec path (a temp directory) does
//!   not enter the comparison.
//! * `tally` -- the node's `{Ok, Failed, {UserSkipped, AutoSkipped}}`, scraped
//!   from the master's own log. This is the row that read `nodedown` before.
//! * `master_runs` / `master_index` / `node_index` -- whether each side's log
//!   tree is complete: the master's `master_runs.html`, the per-run
//!   `ct_master_run.*/index.html`, and the node log tree's own `index.html`.
//!   The master's view was incomplete when it returned early.
//! * `probe_ran` -- a file the suite writes from the test node, proving the
//!   remote cases actually executed rather than the tally being reported by
//!   something local.
//!
//! Skips (never fails the gate) when the pinned OTP is absent, or the private
//! epmd / test node cannot start.

#![cfg(unix)]

use dreamvm_test_toolchain::free_port;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Two passing cases and one failure, so the tally has a non-trivial shape that
/// a partial or fabricated result cannot accidentally match. `tc_ok1` writes a
/// probe file naming its own node, which is the proof that the cases ran on the
/// test node rather than anywhere else; the path arrives in `CTM_PROBE`, an env
/// var set only on that node.
const SUITE_ERL: &str = r#"-module(ctm_SUITE).
-export([all/0, suite/0]).
-export([tc_ok1/1, tc_ok2/1, tc_bad/1]).
suite() -> [{timetrap, {seconds, 60}}].
all() -> [tc_ok1, tc_ok2, tc_bad].
tc_ok1(_Config) ->
    ok = file:write_file(os:getenv("CTM_PROBE"), atom_to_list(node())),
    ok.
tc_ok2(_) -> ok.
tc_bad(_) -> ct:fail(deliberate).
"#;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.join("bin/erl").exists().then_some(root)
}

fn dream_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
}

/// A scratch directory under the worktree's on-disk target, retained on failure.
///
/// Not `/tmp`: the development host mounts it as tmpfs, and a Common Test run
/// writes a whole log tree.
struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> std::io::Result<Self> {
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!("{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "CTmaster diagnostic files retained at {}",
                self.path.display()
            );
        } else {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

struct ChildGuard {
    child: Child,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let group = rustix::process::Pid::from_raw(self.child.id() as i32)
            .expect("spawned child has a positive pid");
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_epmd(otp_root: &Path, port: u16) -> std::io::Result<ChildGuard> {
    let child = Command::new(otp_root.join("bin/epmd"))
        .env("ERL_EPMD_PORT", port.to_string())
        .args(["-port", &port.to_string()])
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::sleep(Duration::from_millis(300));
    Ok(ChildGuard { child })
}

/// The engine under test, which decides both which binary runs the master and
/// which binary hosts the test node.
#[derive(Clone, Copy)]
enum Engine {
    Otp,
    Dream,
}

fn engine_command(engine: Engine, otp_root: &Path) -> Command {
    match engine {
        Engine::Otp => Command::new(otp_root.join("bin/erl")),
        Engine::Dream => {
            let mut cmd = Command::new(dream_bin());
            cmd.env("DREAM_OTP_ROOT", otp_root).env("RUST_LOG", "off");
            cmd.arg("erl");
            cmd
        }
    }
}

/// The master escript body, as a single `-eval` sequence.
///
/// `spec_count` collapses `ct_master:run/1`'s `[{SpecFiles, Result}]` to the
/// number of specs plus the result atom, so the temp path in `SpecFiles` never
/// reaches the comparison. `tally` is scraped from the master's own log tree:
/// `ct_master_logs` writes one `TEST RESULTS` block naming the node and its
/// `{Ok,Failed,{US,AS}}`, and `nodedown` is what appeared there before.
fn master_eval_src(uname: &str, test_node: &str, cookie: &str, dir: &Path) -> String {
    let dir = dir.display();
    format!(
        "Pr=fun(K,V) -> io:format(\"CTM=~s|~p~n\",[K,V]) end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         true=erlang:set_cookie(node(), {cookie}), \
         TN='{test_node}', \
         pong=net_adm:ping(TN), \
         Spec=\"{dir}/ctm.spec\", \
         ok=file:write_file(Spec, \
             io_lib:format(\"{{node, n1, '~s'}}.~n\
                            {{logdir, [n1], \\\"{dir}/nodelogs\\\"}}.~n\
                            {{logdir, master, \\\"{dir}/masterlogs\\\"}}.~n\
                            {{suites, [n1], \\\"{dir}\\\", [ctm_SUITE]}}.~n\", [TN])), \
         Res=ct_master:run(Spec), \
         Pr(\"run_result\", [{{length(S), R}} || {{S,R}} <- Res]), \
         Pr(\"tally\", ctm_scrape:tally(\"{dir}/masterlogs\", atom_to_list(TN))), \
         Pr(\"master_runs\", filelib:is_regular(\"{dir}/masterlogs/master_runs.html\")), \
         Pr(\"master_index\", \
            filelib:wildcard(\"{dir}/masterlogs/ct_master_run.*/index.html\") =/= []), \
         Pr(\"node_index\", filelib:is_regular(\"{dir}/nodelogs/index.html\")), \
         Pr(\"probe_ran\", case file:read_file(\"{dir}/probe.txt\") of \
                              {{ok,P}} -> binary_to_list(P) =:= atom_to_list(TN); \
                              _ -> false end), \
         halt(0)."
    )
}

/// A tiny helper module compiled beside the suite: find the master log's
/// `TEST RESULTS` entry for `Node` and return the tally text.
///
/// `ct_master_logs` writes the master HTML log with one line per node in the
/// form `<node>______{Ok,Failed,{US,AS}}` (or `nodedown`). Scraping that line
/// is how this test observes what the master concluded, which is the exact
/// value that regressed.
const SCRAPE_ERL: &str = r#"-module(ctm_scrape).
-export([tally/2]).

tally(LogDir, Node) ->
    case filelib:wildcard(filename:join([LogDir, "*", "*.html"]))
         ++ filelib:wildcard(filename:join(LogDir, "*.html")) of
        [] -> no_log;
        Files -> scan(Files, Node, no_entry)
    end.

scan([], _Node, Acc) -> Acc;
scan([File | Rest], Node, Acc) ->
    case file:read_file(File) of
        {ok, Bin} ->
            case entry(binary_to_list(Bin), Node) of
                no_entry -> scan(Rest, Node, Acc);
                Found -> Found
            end;
        _ ->
            scan(Rest, Node, Acc)
    end.

%% The master log line is `<node>` followed by underscore padding and then the
%% verdict, which is either a `{_,_,{_,_}}` tally or the atom `nodedown`.
entry(Text, Node) ->
    case string:find(Text, Node ++ "_") of
        nomatch -> no_entry;
        Tail ->
            Rest = string:trim(lists:nthtail(length(Node), Tail), leading, "_"),
            [Line | _] = string:lexemes(Rest, "\n<"),
            string:trim(Line)
    end.
"#;

fn stdout_of(cmd: &mut Command, deadline: Instant) -> String {
    use std::io::Read;

    assert!(
        Instant::now() < deadline,
        "CTmaster transaction deadline elapsed before {cmd:?}"
    );
    let program = format!("{cmd:?}");
    let child = cmd
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn failed");
    let mut guard = ChildGuard { child };
    let mut stdout = guard.child.stdout.take().expect("piped stdout");
    let mut stderr = guard.child.stderr.take().expect("piped stderr");
    let stdout = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let status = loop {
        match guard.child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => break Err("shared transaction deadline elapsed".to_owned()),
            Err(error) => break Err(format!("wait failed: {error}")),
        }
    };
    // Reap and close descendants' inherited pipes before joining readers.
    drop(guard);
    let stdout = stdout.join().expect("stdout reader").expect("read stdout");
    let stderr = stderr.join().expect("stderr reader").expect("read stderr");
    assert!(
        status.as_ref().is_ok_and(std::process::ExitStatus::success),
        "CTmaster program {program} failed: {status:?}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    String::from_utf8_lossy(&stdout).into_owned()
}

fn ctm_lines(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.trim().strip_prefix("CTM="))
        .map(str::to_owned)
        .collect()
}

/// Run the whole scenario for one engine and return its `CTM=` transcript.
fn run_engine(
    engine: Engine,
    otp_root: &Path,
    epmd_port: u16,
    cookie: &str,
    names: (&str, &str),
    dir: &Path,
    deadline: Instant,
) -> Option<Vec<String>> {
    let (node_short, master_short) = names;
    std::fs::write(dir.join("ctm_SUITE.erl"), SUITE_ERL).expect("write suite");
    std::fs::write(dir.join("ctm_scrape.erl"), SCRAPE_ERL).expect("write scraper");
    std::fs::create_dir_all(dir.join("nodelogs")).expect("nodelogs");
    std::fs::create_dir_all(dir.join("masterlogs")).expect("masterlogs");
    for src in ["ctm_SUITE.erl", "ctm_scrape.erl"] {
        stdout_of(
            Command::new(otp_root.join("bin/erlc"))
                .current_dir(dir)
                .arg(src),
            deadline,
        );
    }

    // The test node: a plain node of the engine under test, alive for the whole
    // run. `ct_master` spawns its controller onto this node.
    let mut node_cmd = engine_command(engine, otp_root);
    assert!(
        Instant::now() < deadline,
        "CTmaster transaction deadline before node start"
    );
    let node = node_cmd
        .process_group(0)
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        // Only the test node knows where the probe goes, so a probe file can
        // only have been written by a case that really ran there.
        .env("CTM_PROBE", dir.join("probe.txt"))
        .current_dir(dir)
        .args([
            "-noshell",
            "-sname",
            node_short,
            "-setcookie",
            cookie,
            "-pa",
            ".",
            "-eval",
            "receive after infinity -> ok end.",
        ])
        // The remote controller reports its progress here. File-backed output
        // cannot block a live peer on an undrained pipe during a stalled run.
        .stdout(std::fs::File::create(dir.join("node.stdout")).expect("create node stdout"))
        .stderr(std::fs::File::create(dir.join("node.stderr")).expect("create node stderr"))
        .spawn()
        .ok()?;
    let _node = ChildGuard { child: node };
    std::thread::sleep(
        Duration::from_millis(2500).min(deadline.saturating_duration_since(Instant::now())),
    );

    let host = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]), halt().",
            ]),
        deadline,
    );
    let host = host
        .lines()
        .find_map(|l| l.trim().strip_prefix("HOST="))
        .map(str::to_owned)?;
    let test_node = format!("{node_short}@{host}");

    let mut master_cmd = engine_command(engine, otp_root);
    let out = stdout_of(
        master_cmd
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .current_dir(dir)
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-pa",
                ".",
                "-eval",
                &master_eval_src(master_short, &test_node, cookie, dir),
            ]),
        deadline,
    );
    Some(ctm_lines(&out))
}

#[test]
fn ct_master_run_reaches_the_node_tally_like_otp() {
    // One budget covers both engines and cleanup before nextest's 180s cap.
    let deadline = Instant::now() + Duration::from_secs(170);
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match start_epmd(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("SKIP: could not start a private epmd ({e})");
            return;
        }
    };

    let cookie = "ctmaster_diff_cookie";

    let otp_dir = match ScratchDir::new("ctmaster-otp") {
        Ok(d) => d,
        Err(e) => {
            eprintln!("SKIP: could not create a scratch directory ({e})");
            return;
        }
    };
    let Some(otp) = run_engine(
        Engine::Otp,
        &otp_root,
        epmd_port,
        cookie,
        ("ctmnode_otp", "ctmmaster_otp"),
        &otp_dir.path,
        deadline,
    ) else {
        eprintln!("SKIP: could not start the OTP test node");
        return;
    };

    assert_eq!(
        otp,
        vec![
            "run_result|[{1,ok}]".to_owned(),
            "tally|\"{2,1,{0,0}}\"".to_owned(),
            "master_runs|true".to_owned(),
            "master_index|true".to_owned(),
            "node_index|true".to_owned(),
            "probe_ran|true".to_owned(),
        ],
        "OTP sanity: `ct_master:run/1` must collect the node's {{2,1,{{0,0}}}} \
         tally, write both index pages, and leave the suite's probe file behind; \
         got {otp:#?}"
    );

    let dream_dir = match ScratchDir::new("ctmaster-dream") {
        Ok(d) => d,
        Err(e) => {
            eprintln!("SKIP: could not create a scratch directory ({e})");
            return;
        }
    };
    let Some(dream) = run_engine(
        Engine::Dream,
        &otp_root,
        epmd_port,
        cookie,
        ("ctmnode_drm", "ctmmaster_drm"),
        &dream_dir.path,
        deadline,
    ) else {
        eprintln!("SKIP: could not start the DREAM test node");
        return;
    };

    assert_eq!(
        dream, otp,
        "DREAM's `ct_master:run/1` diverged from OTP-29 (a `tally|\"nodedown\"` \
         here is the master losing the connection to a live test node).\n\
         --- DREAM ---\n{dream:#?}\n--- OTP ---\n{otp:#?}"
    );
}
