//! `dreamvm run` in a BEAM-outer project with a `[rust]` leaf crate that
//! selects only `beam-core`: the CLI builds the leaf against the host's own
//! runtime features, every child `dreamvm` loads it, the host's runtime BIFs
//! keep serving kernel boot, the leaf's `register_service!` type starts
//! through `dreamvm_native:spawn_link/3` under an OTP supervisor, and a
//! panicking constructor reports `{error, {rust_panic, Message}}` instead of
//! unwinding into the host. The service traps exits, so the supervisor's
//! shutdown ends it the way it ends a `gen_server`, with reason `shutdown`.
//! A second, default-run check calls the support module that ending uses
//! (`'__dreamvm_host':stop_service/5`) in a `dreamvm erl` VM, so a VM that
//! stops loading it fails without building a leaf crate.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::support;

const LEAF_RS: &str = r#"use dreamvm::prelude::*;

#[derive(Clone, Decode, Encode, Request)]
#[reply(CounterReply)]
enum CounterCall {
    Increment(i64),
}

#[derive(Clone, Decode, Encode)]
enum CounterReply {
    Count(i64),
}

struct Counter(i64);

fn counter(_args: &Vec<OwnedTerm>) -> ServiceSpec {
    ServiceSpec::typed(|| Counter(0))
}

impl TypedGenServer for Counter {
    type Calls = CounterCall;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn trap_exit() -> bool {
        true
    }
}

impl HandleCall<CounterCall> for Counter {
    fn handle_call(
        &mut self,
        request: CounterCall,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CounterReply, Self> {
        let CounterCall::Increment(by) = request;
        self.0 += by;
        TypedCallReply::Reply(CounterReply::Count(self.0))
    }
}

dreamvm::register_service!("leaf_counter", counter);

fn exploding(_args: &Vec<OwnedTerm>) -> ServiceSpec {
    panic!("leaf constructor refused")
}

dreamvm::register_service!("leaf_exploding", exploding);
"#;

const PROBE_ERL: &str = "-module(leaf_probe).\n\
-behaviour(supervisor).\n\
-export([main/0, init/1]).\n\
main() ->\n\
    T = ets:new(probe, [set]),\n\
    true = ets:insert(T, {k, 1}),\n\
    {ok, Sup} = supervisor:start_link(?MODULE, []),\n\
    C = whereis(leaf_counter),\n\
    io:format(\"probe ~p~n\", [gen_server:call(C, {increment, 42})]),\n\
    Ref = monitor(process, C),\n\
    unlink(Sup),\n\
    exit(Sup, shutdown),\n\
    receive {'DOWN', Ref, process, C, Reason} -> io:format(\"stopped ~p~n\", [Reason])\n\
    after 10000 -> io:format(\"stop timed out~n\")\n\
    end,\n\
    {error, {rust_panic, Why}} = dreamvm_native:spawn_link(leaf_exploding, [], leaf_exploding),\n\
    io:format(\"panic ~s~n\", [Why]).\n\
init([]) ->\n\
    Child = #{id => leaf_counter,\n\
              start => {dreamvm_native, spawn_link, [leaf_counter, [], leaf_counter]},\n\
              shutdown => 5000},\n\
    {ok, {#{strategy => one_for_one}, [Child]}}.\n";

/// Ends a process through `'__dreamvm_host':stop_service/5`, as a stopping
/// Rust service does, and prints its exit reason.
const STOP_SERVICE_PROBE: &str = "Pid = spawn(fun() -> receive go -> \
'__dreamvm_host':stop_service(probe, go, state, undefined, shutdown) end end), \
Ref = monitor(process, Pid), Pid ! go, \
receive {'DOWN', Ref, process, Pid, Reason} -> io:format(\"stopped ~p~n\", [Reason]) \
after 10000 -> io:format(\"stop timed out~n\") end, halt().";

#[test]
fn cli_run_vms_load_the_service_stop_support_module() {
    let mut erl = Command::new(support::dream_bin());
    erl.args(["erl", "-noshell", "-eval", STOP_SERVICE_PROBE])
        .env("ERL_CRASH_DUMP_SECONDS", "0")
        .stdin(std::process::Stdio::null());
    let output = support::output_bounded(&mut erl, Duration::from_secs(60));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("stopped shutdown"),
        "'__dreamvm_host':stop_service/5 did not end the process with `shutdown`\n\
         stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
    std::fs::write(path, text).expect("write file");
}

#[test]
#[ignore = "builds a leaf crate against the full DREAM SDK"]
fn run_preloads_a_beam_core_leaf_and_starts_its_services() {
    let otp = support::canonical_otp().expect("pinned OTP is required");
    let project = support::tempdir("run-project-leaf");
    std::fs::create_dir(project.join(".git")).expect("mark repository root");
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm");
    write(
        &project.join("native/service/Cargo.toml"),
        &format!(
            "[workspace]\n\n[package]\nname = \"leaf-service\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\ndreamvm = {{ path = {:?}, default-features = false, features = [\"beam-core\"] }}\n",
            sdk.canonicalize().expect("SDK crate")
        ),
    );
    write(&project.join("native/service/src/lib.rs"), LEAF_RS);
    write(
        &project.join("dreamvm.toml"),
        "[project]\nname = \"leaf_probe\"\nruntime = \"otp\"\ncode_paths = [\"ebin\"]\n\
         entry = \"leaf_probe:main/0\"\n\n[rust]\nmanifest = \"native/service/Cargo.toml\"\n",
    );
    std::fs::create_dir(project.join("ebin")).expect("create ebin");
    support::erlc(
        &otp.executable("erlc").expect("pinned erlc"),
        &project.join("ebin"),
        &[("leaf_probe", PROBE_ERL)],
    );

    let mut run = Command::new(support::dream_bin());
    run.arg("run")
        .current_dir(&*project)
        .env_remove("DREAMVM_CONFIG")
        .env(
            "CARGO_TARGET_DIR",
            Path::new(env!("CARGO_TARGET_TMPDIR")).join("leaf-sdk-target"),
        );
    let output = support::output_bounded(&mut run, Duration::from_secs(1800));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "dreamvm run failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("probe {count,42}"),
        "the preloaded service did not answer\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("stopped shutdown") && !stderr.contains("undef"),
        "the supervisor's shutdown did not end the trap_exit service with `shutdown`\n\
         stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("panic leaf constructor refused"),
        "the constructor panic was not reported\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

const BOUNDARY_RS: &str = r#"use dreamvm::imports::beam_module;
use dreamvm::prelude::*;

#[beam_module("leaf_boundary")]
mod boundary {
    #[import(process)]
    pub fn answer() -> i64;
}

#[derive(Clone, Decode, Encode, Request)]
#[reply(AnswerReply)]
enum AskCall {
    Ask,
}

#[derive(Clone, Decode, Encode)]
enum AnswerReply {
    Answer(i64),
}

struct Asker;

impl TypedGenServer for Asker {
    type Calls = AskCall;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<AskCall> for Asker {
    fn handle_call(
        &mut self,
        _request: AskCall,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<AnswerReply, Self> {
        let prepared = boundary::answer_prepare(context).expect("a process import is available");
        TypedCallReply::import(prepared, |_, result, _| {
            TypedCallReply::Reply(AnswerReply::Answer(result.expect("the BEAM answer")))
        })
    }
}

fn asker(_args: &Vec<OwnedTerm>) -> ServiceSpec {
    ServiceSpec::typed(|| Asker)
}

dreamvm::register_service!("leaf_asker", asker);

#[rustler::nif]
fn refuse() -> i64 {
    panic!("nif refused")
}

rustler::init!("leaf_nif");
"#;

const BOUNDARY_ERL: &[(&str, &str)] = &[
    (
        "leaf_boundary",
        "-module(leaf_boundary).\n\
         -export([main/0, answer/0]).\n\
         answer() -> 42.\n\
         main() ->\n\
             {ok, A} = dreamvm_native:spawn_link(leaf_asker, [], leaf_asker),\n\
             io:format(\"import ~p~n\", [gen_server:call(A, ask)]),\n\
             io:format(\"nif ~w~n\", [element(1, element(2, catch leaf_nif:refuse()))]).\n",
    ),
    (
        "leaf_nif",
        "-module(leaf_nif).\n\
         -export([refuse/0]).\n\
         -on_load(init/0).\n\
         init() -> erlang:load_nif(\"leaf_nif\", 0).\n\
         refuse() -> erlang:nif_error(not_loaded).\n",
    ),
];

#[test]
#[ignore = "builds a leaf crate against the full DREAM SDK"]
fn a_preloaded_leaf_reaches_beam_and_its_nif_panics_raise() {
    let otp = support::canonical_otp().expect("pinned OTP is required");
    let project = support::tempdir("run-project-leaf-boundary");
    std::fs::create_dir(project.join(".git")).expect("mark repository root");
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .expect("workspace crates");
    write(
        &project.join("native/boundary/Cargo.toml"),
        &format!(
            "[workspace]\n\n[package]\nname = \"leaf-boundary\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\ndreamvm = {{ path = {:?} }}\nrustler = {{ path = {:?} }}\n",
            crates.join("dreamvm"),
            crates.join("dreamvm-rustler-shim"),
        ),
    );
    write(&project.join("native/boundary/src/lib.rs"), BOUNDARY_RS);
    write(
        &project.join("dreamvm.toml"),
        "[project]\nname = \"leaf_boundary\"\nruntime = \"otp\"\ncode_paths = [\"ebin\"]\n\
         entry = \"leaf_boundary:main/0\"\n\n[rust]\nmanifest = \"native/boundary/Cargo.toml\"\n",
    );
    std::fs::create_dir(project.join("ebin")).expect("create ebin");
    support::erlc(
        &otp.executable("erlc").expect("pinned erlc"),
        &project.join("ebin"),
        BOUNDARY_ERL,
    );

    let mut run = Command::new(support::dream_bin());
    run.arg("run")
        .current_dir(&*project)
        .env_remove("DREAMVM_CONFIG")
        .env(
            "CARGO_TARGET_DIR",
            Path::new(env!("CARGO_TARGET_TMPDIR")).join("leaf-sdk-target"),
        );
    let output = support::output_bounded(&mut run, Duration::from_secs(1800));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "dreamvm run failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("import {answer,42}"),
        "the leaf's process import did not reach BEAM\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("nif nif_panicked"),
        "the NIF panic did not raise nif_panicked\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
