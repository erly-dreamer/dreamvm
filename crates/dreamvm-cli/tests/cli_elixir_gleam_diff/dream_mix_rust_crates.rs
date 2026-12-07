//! `dreamvm mix` and the linked `mix` command prepare the Rust crates of the
//! packages Mix actually uses.
//!
//! The default tests stop before any crate compiles: a crate that takes the
//! SDK from a foreign Git repository is refused by name, which shows whether
//! it was discovered. The ignored test builds real crates.

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use crate::support;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
    std::fs::write(path, text).expect("write file");
}

/// A Mix project named `app`; `extra` goes into its project keyword list.
fn mix_project(dir: &Path, app: &str, extra: &str) {
    let module: String = app.split('_').map(capitalize).collect();
    write(
        &dir.join("mix.exs"),
        &format!(
            "defmodule {module}.MixProject do\n  use Mix.Project\n\n  \
             def project, do: [app: :{app}, version: \"0.1.0\", {extra}]\n\n  \
             def application, do: []\nend\n"
        ),
    );
}

fn capitalize(word: &str) -> String {
    let (first, rest) = word.split_at(1);
    first.to_uppercase() + rest
}

/// A crate that is refused, by name, as soon as it is prepared.
fn refused_crate(dir: &Path, name: &str) {
    write(
        &dir.join("Cargo.toml"),
        &format!(
            "[workspace]\n\n[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\ndreamvm = {{ git = \"https://example.invalid/fork\" }}\n"
        ),
    );
    write(&dir.join("src/lib.rs"), "");
}

fn dreamvm(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .args(args)
        .current_dir(dir)
        .env_remove("DREAMVM_CONFIG")
        .env_remove("MIX_ENV");
    command
}

// Measured at about 1 s in a debug build.
fn run(command: &mut Command) -> Output {
    support::output_bounded(command, Duration::from_secs(40))
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[track_caller]
fn assert_prepares(output: &Output, package: &str) {
    let stderr = stderr(output);
    assert!(
        !output.status.success()
            && stderr.contains(&format!("building Rust crate `{package}`"))
            && stderr.contains("example.invalid/fork"),
        "`{package}` was not found and refused:\n{stderr}"
    );
}

#[track_caller]
fn assert_runs(output: &Output) {
    let stderr = stderr(output);
    assert!(
        output.status.success() && !stderr.contains("building Rust crate"),
        "Mix should have run without preparing a crate:\n{stderr}"
    );
}

#[test]
fn mix_prepares_crates_of_umbrella_apps_and_path_dependencies_outside_the_project() {
    let tmp = support::tempdir("mix-graph-own");
    let umbrella = tmp.join("umbrella");
    mix_project(&umbrella, "shop_umbrella", "apps_path: \"apps\"");
    mix_project(&umbrella.join("apps/cart"), "cart", "deps: []");
    refused_crate(
        &umbrella.join("apps/cart/native/cart-native"),
        "cart-native",
    );
    assert_prepares(
        &run(&mut dreamvm(&umbrella, &["mix", "help"])),
        "cart-native",
    );

    let app = tmp.join("app");
    mix_project(&app, "app", "deps: [{:tax, path: \"../shared/tax\"}]");
    mix_project(&tmp.join("shared/tax"), "tax", "deps: []");
    refused_crate(&tmp.join("shared/tax/native/tax_native"), "tax_native");
    // The linked `mix` command takes the same path.
    let mut linked = dreamvm(&app, &["help"]);
    std::os::unix::process::CommandExt::arg0(&mut linked, "mix");
    assert_prepares(&run(&mut linked), "tax_native");
}

#[test]
fn mix_ignores_crates_outside_the_active_dependencies() {
    let tmp = support::tempdir("mix-graph-inactive");
    mix_project(
        &tmp,
        "app",
        "deps: [{:release_only, path: \"release_only\", only: :prod}]",
    );
    mix_project(&tmp.join("release_only"), "release_only", "deps: []");
    refused_crate(&tmp.join("release_only/native/release"), "release");
    // A folder left in `deps/` that `mix.exs` no longer names.
    refused_crate(&tmp.join("deps/removed/native/removed"), "removed");
    // A symlink is not a package.
    refused_crate(&tmp.join("elsewhere/linked"), "linked");
    std::fs::create_dir(tmp.join("native")).expect("create native");
    std::os::unix::fs::symlink(tmp.join("elsewhere/linked"), tmp.join("native/linked"))
        .expect("symlink a crate");

    assert_runs(&run(&mut dreamvm(&tmp, &["mix", "help"])));
    let mut prod = dreamvm(&tmp, &["mix", "help"]);
    prod.env("MIX_ENV", "prod");
    assert_prepares(&run(&mut prod), "release");
}

#[test]
fn mix_shortcuts_do_not_look_at_rust_crates() {
    let tmp = support::tempdir("mix-shortcuts");
    mix_project(&tmp, "app", "deps: []");
    refused_crate(&tmp.join("native/app_native"), "app_native");
    for shortcut in ["--version", "--help"] {
        assert_runs(&run(&mut dreamvm(&tmp, &["mix", shortcut])));
    }
}

#[test]
fn mix_never_loads_crates_prepared_for_another_project() {
    let tmp = support::tempdir("mix-foreign-crates");
    mix_project(&tmp, "app", "deps: []");
    let mut nested = dreamvm(&tmp, &["mix", "run", "--no-start", "-e"]);
    nested
        .arg("IO.inspect(System.get_env(\"DREAMVM_PRELOAD_CDYLIBS\"), label: \"preload\")")
        .env("DREAMVM_PRELOAD_CDYLIBS", "/outer/libouter.so")
        .env("DREAMVM_MIX_PREP_RECEIPT", "not this project's");
    let output = run(&mut nested);
    assert_runs(&output);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("preload: nil"),
        "{output:?}"
    );
}

#[test]
fn a_c_only_rustler_crate_is_explained_and_only_optional_for_fetched_packages() {
    let tmp = support::tempdir("mix-cdylib-only");
    let rustler_crate = |dir: &Path, name: &str| {
        write(
            &dir.join("Cargo.toml"),
            &format!(
                "[workspace]\n\n[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\
                 edition = \"2024\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n\n\
                 [dependencies]\nrustler = \"0.37\"\n"
            ),
        );
        write(&dir.join("src/lib.rs"), "");
    };
    // Already fetched, as far as `mix help` cares.
    mix_project(
        &tmp,
        "app",
        "deps: [{:codec, git: \"https://example.invalid/codec\"}]",
    );
    mix_project(&tmp.join("deps/codec"), "codec", "deps: []");
    write(&tmp.join("deps/codec/.git/HEAD"), "ref: refs/heads/main\n");
    rustler_crate(&tmp.join("deps/codec/native/codec_nif"), "codec_nif");
    let output = run(&mut dreamvm(&tmp, &["mix", "help"]));
    assert_runs(&output);
    assert!(
        stderr(&output).contains("not loading dependency crate `codec_nif`"),
        "{}",
        stderr(&output)
    );

    let assert_refused = |krate: &str| {
        let output = run(&mut dreamvm(&tmp, &["mix", "help"]));
        let stderr = stderr(&output);
        assert!(
            !output.status.success()
                && stderr.contains(&format!("Rust crate `{krate}` failed to build"))
                && stderr.contains("crate-type = [\"cdylib\", \"rlib\"]"),
            "{stderr}"
        );
    };
    // A `path:` dependency is the user's own source wherever it lives.
    mix_project(&tmp, "app", "deps: [{:codec, path: \"deps/codec\"}]");
    assert_refused("codec_nif");
    mix_project(&tmp, "app", "deps: []");
    rustler_crate(&tmp.join("native/app_nif"), "app_nif");
    assert_refused("app_nif");
}

#[test]
fn mix_exs_sees_the_tasks_own_arguments() {
    let tmp = support::tempdir("mix-graph-argv");
    mix_project(
        &tmp,
        "app",
        "deps: (if System.argv() == [\"help\", \"run\"], do: [{:extra, path: \"extra\"}], else: [])",
    );
    mix_project(&tmp.join("extra"), "extra", "deps: []");
    refused_crate(&tmp.join("extra/native/extra_native"), "extra_native");
    assert_runs(&run(&mut dreamvm(&tmp, &["mix", "help"])));
    assert_prepares(
        &run(&mut dreamvm(&tmp, &["mix", "help", "run"])),
        "extra_native",
    );
}

#[test]
fn mix_does_not_run_when_its_rust_crates_are_unknown() {
    let tmp = support::tempdir("mix-probe-failure");
    mix_project(&tmp, "app", "deps: []");
    let assert_fails = |command: &mut Command, reason: &str| {
        let output = run(command);
        let stderr = stderr(&output);
        assert!(
            output.status.code() == Some(1)
                && output.stdout.is_empty()
                && stderr.contains("cannot prepare Rust crates; Mix cannot read")
                && stderr.contains(reason),
            "{output:?}"
        );
    };
    let mut no_scratch = dreamvm(&tmp, &["mix", "help", "run"]);
    no_scratch.env("TMPDIR", tmp.join("missing"));
    assert_fails(&mut no_scratch, "cannot create a temporary directory");
    write(&tmp.join("mix.exs"), "raise \"broken project\"\n");
    assert_fails(&mut dreamvm(&tmp, &["mix", "help"]), "broken project");
}

#[test]
fn mix_runs_before_hex_and_dependencies_are_installed() {
    let tmp = support::tempdir("mix-without-hex");
    mix_project(
        &tmp,
        "app",
        "deps: [{:plug, \"~> 1.0\"}, {:codec, git: \"https://example.invalid/codec\"}]",
    );
    // Like `mix local.hex`, this loads no dependencies, and it needs no network.
    let local = || {
        let mut local = dreamvm(&tmp, &["mix", "local"]);
        local
            .env("MIX_HOME", tmp.join("home"))
            .env("MIX_ARCHIVES", tmp.join("home/archives"))
            .env("MIX_OFFLINE", "1");
        run(&mut local)
    };
    assert_runs(&local());

    // A missing Hex does not excuse a project Mix could never load.
    mix_project(&tmp, "app", "deps: [:malformed]");
    let output = local();
    assert!(
        !output.status.success()
            && stderr(&output).contains("Dependency specified in the wrong format"),
        "{output:?}"
    );
}

/// The compile step and the task itself are different Mix invocations, and
/// `mix.exs` can tell them apart.
#[test]
fn test_and_run_prepare_the_crates_of_their_own_mix_task() {
    let tmp = support::tempdir("mix-child-argv");
    write(
        &tmp.join("dreamvm.toml"),
        "[project]\nname = \"app\"\nruntime = \"elixir\"\nbeam = { kind = \"mix\" }\n",
    );
    write(&tmp.join("test/test_helper.exs"), "ExUnit.start()\n");
    mix_project(&tmp.join("extra"), "extra", "deps: []");
    refused_crate(&tmp.join("extra/native/extra_native"), "extra_native");
    let only_for = |argv: &str| {
        let deps = format!(
            "deps: (if System.argv() == {argv}, do: [{{:extra, path: \"extra\"}}], else: [])"
        );
        mix_project(&tmp, "app", &deps);
    };
    let test = ["test", "--beam", "test/a_test.exs", "--", "--trace"];
    for (argv, command) in [
        ("[\"test\", \"test/a_test.exs\", \"--trace\"]", &test[..]),
        ("[\"run\", \"--\", \"one\"]", &["run", "--", "one"]),
        // The receipt for the final task does not cover this one.
        ("[\"compile\"]", &["run"]),
    ] {
        only_for(argv);
        assert_prepares(&run(&mut dreamvm(&tmp, command)), "extra_native");
    }
    only_for("[\"test\"]");
    assert_runs(&run(&mut dreamvm(&tmp, &["run"])));
}

/// `dreamvm build` started by a task of another project, whose companion
/// modules are in `ERL_AFLAGS`.
#[test]
fn a_build_does_not_pass_on_the_companions_of_an_enclosing_mix() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = support::tempdir("mix-build-aflags");
    mix_project(&tmp, "app", "deps: []");
    write(
        &tmp.join("dreamvm.toml"),
        "[project]\nname = \"app\"\nruntime = \"elixir\"\n\
         beam = { kind = \"mix\", tool = \"./fake-mix\" }\n",
    );
    let tool = tmp.join("fake-mix");
    write(
        &tool,
        "#!/bin/sh\necho \"aflags=[$ERL_AFLAGS]\" >&2\nexit 3\n",
    );
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let receipt = "{\"key\":{\"project_root\":\"/outer\",\"mix_exs\":\"/outer/mix.exs\",\
                   \"mix_env\":\"dev\"},\"issued\":\"WithoutCrates\",\"config\":\"\",\
                   \"graph\":null,\"abi\":[],\"files\":{\"cdylibs\":[],\"ebin\":null,\
                   \"beams\":[]},\"aflags\":\"-pa /outer/ebin\"}";
    for (inherited, passed_on) in [
        ("-pa /outer/ebin +S 1", "aflags=[+S 1]"),
        ("-pa /outer/ebin", "aflags=[]"),
    ] {
        let mut build = dreamvm(&tmp, &["build"]);
        build
            .env("ERL_AFLAGS", inherited)
            .env("DREAMVM_MIX_PREP_RECEIPT", receipt);
        let output = run(&mut build);
        assert!(stderr(&output).contains(passed_on), "{output:?}");
    }
}

/// A listed companion module is read from the Rust sources when no crate uses
/// the SDK, so this compiles neither language.
#[test]
fn a_companion_never_hides_a_module_that_is_not_compiled_yet() {
    let tmp = support::tempdir("mix-clean-collision");
    mix_project(&tmp, "shop", "deps: [{:tax, path: \"tax\"}]");
    mix_project(&tmp.join("tax"), "tax", "deps: []");
    write(
        &tmp.join("dreamvm.toml"),
        "[project]\nname = \"shop\"\nruntime = \"elixir\"\nbeam = { kind = \"mix\" }\n\n\
         [rust]\nmanifest = \"rust/Cargo.toml\"\n\
         companion_modules = [\"shop_native\", \"Elixir.Shop.Native\"]\n",
    );
    write(
        &tmp.join("rust/Cargo.toml"),
        "[workspace]\n[package]\nname = \"rust\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(
        &tmp.join("rust/src/lib.rs"),
        "#[bif(module = \"shop_native\", typed)]\nfn a() -> i64 { 1 }\n\
         #[bif(module = \"Elixir.Shop.Native\", typed)]\nfn b() -> i64 { 1 }\n",
    );
    // A declaration in a documentation example or a comment is none.
    write(
        &tmp.join("lib/shop.ex"),
        "defmodule Shop do\n  @moduledoc \"\"\"\n      defmodule Shop.Native do\n      end\n  \
         \"\"\"\n  # defmodule :shop_native do\n  def total, do: Shop.Native.b()\nend\n",
    );
    let help = || run(&mut dreamvm(&tmp, &["mix", "help"]));
    assert_runs(&help());

    for (file, source, module) in [
        (
            "lib/nested.ex",
            "defmodule Shop.Outer do\n  defmodule Elixir.Shop.Native do\n  end\nend\n",
            "Elixir.Shop.Native",
        ),
        (
            "lib/nested.ex",
            "defmodule Shop do\n  defmodule(Native, do: nil)\nend\n",
            "Elixir.Shop.Native",
        ),
        (
            "lib/multiline.ex",
            "defmodule(\n  Shop.Native,\n  do: nil\n)\n",
            "Elixir.Shop.Native",
        ),
        (
            "tax/lib/tax.ex",
            "defmodule :shop_native do\nend\n",
            "shop_native",
        ),
        (
            "src/shop_native.erl",
            "-module(shop_native).\n",
            "shop_native",
        ),
    ] {
        write(&tmp.join(file), source);
        let output = help();
        let stderr = stderr(&output);
        assert!(
            !output.status.success()
                && stderr.contains(&format!("defines the BEAM module `{module}`, and so does"))
                && stderr.contains(file),
            "{file}:\n{stderr}"
        );
        std::fs::remove_file(tmp.join(file)).expect("remove source");
    }
    assert_runs(&help());
    assert!(!tmp.join("_build").exists(), "nothing was compiled");
}

/// The crate added by the running task is only noticed by a nested Mix that
/// does not trust the receipt it inherits.
#[test]
fn a_nested_mix_reuses_crates_only_while_dependencies_and_configuration_hold() {
    let tmp = support::tempdir("mix-nested-receipt");
    mix_project(&tmp, "app", "deps: []");
    refused_crate(&tmp.join("later/late"), "late");
    write(
        &tmp.join("nested.exs"),
        &format!(
            "nested = fn label ->\n  \
               code = \"IO.inspect(System.get_env(\\\"DREAMVM_PRELOAD_CDYLIBS\\\"), label: \\\"preload\\\")\"\n  \
               {{out, status}} = System.cmd({dreamvm:?}, [\"mix\", \"run\", \"--no-start\", \"-e\", code],\n    \
                 env: [{{\"DREAMVM_PRELOAD_CDYLIBS\", \"/stale/libstale.so\"}}], stderr_to_stdout: true)\n  \
               IO.puts(\"#{{label}}: #{{status}} #{{out =~ \"preload: nil\"}} #{{out =~ \"building Rust crate `late`\"}}\")\n\
             end\n\
             File.rename!(\"later\", \"native\")\n\
             nested.(\"unchanged\")\n\
             File.write!(\"dreamvm.toml\", \"[project]\\nname = \\\"app\\\"\\n[rust]\\ncompanion_modules = []\\n\")\n\
             nested.(\"configuration\")\n\
             File.rm!(\"dreamvm.toml\")\n\
             nested.(\"restored\")\n\
             mix_exs = File.read!(\"mix.exs\")\n\
             File.mkdir_p!(\"extra\")\n\
             File.write!(\"extra/mix.exs\", mix_exs |> String.replace(\"App.\", \"Extra.\") |> String.replace(\":app\", \":extra\"))\n\
             File.write!(\"mix.exs\", String.replace(mix_exs, \"deps: []\", \"deps: [{{:extra, path: ~s(extra)}}]\"))\n\
             nested.(\"dependencies\")\n",
            dreamvm = support::dream_bin(),
        ),
    );
    let mut outer = dreamvm(&tmp, &["mix", "run", "--no-start", "nested.exs"]);
    // Something to replace, so that the project gets a receipt without crates.
    outer.env("DREAMVM_MIX_PREP_RECEIPT", "not this project's");
    let output = run(&mut outer);
    let stdout = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "unchanged: 0 true false",
        "configuration: 1 false true",
        "restored: 0 true false",
        "dependencies: 1 false true",
    ] {
        assert!(stdout.contains(expected), "{expected}\n{output:?}");
    }
}

const PRICE_RS: &str = "use dreamvm::bif::bif;\n\n\
#[bif(module = \"shop_native\", typed)]\n\
fn total_cents(price: i64, quantity: i64) -> i64 {\n    price * quantity\n}\n\n\
#[cfg(feature = \"rebates\")]\n\
#[bif(module = \"shop_native\", typed)]\n\
fn rebate(price: i64) -> i64 {\n    price\n}\n";

fn sdk_crate(dir: &Path, name: &str, lib: &str) {
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm")
        .canonicalize()
        .expect("SDK crate");
    write(
        &dir.join("Cargo.toml"),
        &format!(
            "[workspace]\n\n[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [features]\nrebates = []\n\n[dependencies]\ndreamvm = {{ path = {sdk:?} }}\n"
        ),
    );
    write(&dir.join("src/lib.rs"), lib);
}

#[test]
#[ignore = "builds leaf crates against the full DREAM SDK"]
fn mix_test_calls_rust_functions_and_a_nested_project_gets_its_own() {
    let tmp = support::tempdir("mix-rust-crates");
    let mix = |dir: &Path, args: &[&str]| {
        let mut command = dreamvm(dir, &["mix"]);
        command.args(args).env(
            "CARGO_TARGET_DIR",
            Path::new(env!("CARGO_TARGET_TMPDIR")).join("leaf-sdk-target"),
        );
        let output = support::output_bounded(&mut command, Duration::from_secs(1800));
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            stderr(&output)
        );
        (output.status.success(), text)
    };

    // The project a test of the first one runs Mix in.
    let tax = tmp.join("tax");
    mix_project(&tax, "tax", "deps: []");
    sdk_crate(
        &tax.join("native/tax-native"),
        "tax-native",
        "#[dreamvm::bif::bif(module = \"tax_native\", typed)]\nfn rate() -> i64 {\n    21\n}\n",
    );

    let shop = tmp.join("shop");
    mix_project(&shop, "shop", "deps: []");
    sdk_crate(&shop.join("native/fast-price"), "fast-price", PRICE_RS);
    write(&shop.join("test/test_helper.exs"), "ExUnit.start()\n");
    write(
        &shop.join("test/shop_test.exs"),
        &format!(
            "defmodule ShopTest do\n  use ExUnit.Case\n  @moduletag timeout: :infinity\n\n  \
             test \"rust\" do\n    \
             assert :shop_native.total_cents(250, 3) == 750\n    \
             refute function_exported?(:shop_native, :rebate, 1)\n    \
             assert to_string(:code.which(:shop_native)) =~ \".dreamvm/companions/gen-\"\n  end\n\n  \
             test \"same project\" do\n    \
             {{out, 0}} = System.cmd({dreamvm:?}, [\"mix\", \"test\", \"--exclude\", \"test\"], \
             stderr_to_stdout: true)\n    \
             refute out =~ \"building Rust crate\"\n  end\n\n  \
             test \"another project\" do\n    \
             code = \"IO.inspect({{:tax_native.rate(), :code.which(:shop_native)}})\"\n    \
             {{out, 0}} = System.cmd({dreamvm:?}, [\"mix\", \"run\", \"-e\", code], \
             cd: {tax:?}, stderr_to_stdout: true)\n    \
             assert out =~ \"{{21, :non_existing}}\"\n  end\nend\n",
            dreamvm = support::dream_bin(),
        ),
    );
    let (passed, text) = mix(&shop, &["test"]);
    assert!(passed && text.contains("3 passed"), "{text}");

    // An Elixir module of the same name is never hidden silently, even before
    // Mix has compiled it.
    let source = shop.join("lib/shop_native.ex");
    write(
        &source,
        "defmodule :shop_native do\n  def total_cents(_, _), do: :elixir\nend\n",
    );
    std::fs::remove_dir_all(shop.join("_build")).expect("remove _build");
    let assert_collides = |with: &str| {
        let (compiled, text) = mix(&shop, &["compile"]);
        assert!(
            !compiled
                && text.contains("Rust crate `fast-price` defines the BEAM module `shop_native`")
                && text.contains(with),
            "{text}"
        );
    };
    assert_collides("lib/shop_native.ex");
    assert!(!shop.join("_build/dev/lib/shop/ebin").exists());

    write(
        &shop.join("dreamvm.toml"),
        "[project]\nname = \"shop\"\nruntime = \"elixir\"\nbeam = { kind = \"mix\" }\n\n\
         [rust]\ncompanion_modules = []\n",
    );
    let (compiled, text) = mix(&shop, &["compile"]);
    assert!(compiled, "{text}");
    assert!(!shop.join(".dreamvm/companions/ebin").exists());

    // Without stubs, two crates still cannot share a module.
    sdk_crate(&shop.join("native/rival"), "rival", PRICE_RS);
    let (compiled, text) = mix(&shop, &["compile"]);
    assert!(
        !compiled && text.contains("both define the BEAM module `shop_native`"),
        "{text}"
    );
    std::fs::remove_dir_all(shop.join("native/rival")).expect("remove the rival");

    std::fs::remove_file(shop.join("dreamvm.toml")).expect("remove dreamvm.toml");
    assert_collides("shop_native.beam");
}
