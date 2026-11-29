//! `dreamvm run` in a BEAM-outer project with a `[rust]` leaf crate that
//! selects only `beam-core`: the CLI builds the leaf against the host's own
//! runtime features, every child `dreamvm` loads it, the host's runtime BIFs
//! keep serving kernel boot, the leaf's `register_service!` type starts
//! through `dreamvm_native:spawn_link/3`, and a panicking constructor reports
//! `{error, {rust_panic, Message}}` instead of unwinding into the host.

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
-export([main/0]).\n\
main() ->\n\
    T = ets:new(probe, [set]),\n\
    true = ets:insert(T, {k, 1}),\n\
    {ok, C} = dreamvm_native:spawn_link(leaf_counter, [], leaf_counter),\n\
    io:format(\"probe ~p~n\", [gen_server:call(C, {increment, 42})]),\n\
    {error, {rust_panic, Why}} = dreamvm_native:spawn_link(leaf_exploding, [], leaf_exploding),\n\
    io:format(\"panic ~s~n\", [Why]).\n";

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
        stdout.contains("panic leaf constructor refused"),
        "the constructor panic was not reported\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
