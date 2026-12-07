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
    mix_project(&tmp, "app", "deps: [{:codec, path: \"deps/codec\"}]");
    mix_project(&tmp.join("deps/codec"), "codec", "deps: []");
    rustler_crate(&tmp.join("deps/codec/native/codec_nif"), "codec_nif");
    let output = run(&mut dreamvm(&tmp, &["mix", "help"]));
    assert_runs(&output);
    assert!(
        stderr(&output).contains("not loading dependency crate `codec_nif`"),
        "{}",
        stderr(&output)
    );

    rustler_crate(&tmp.join("native/app_nif"), "app_nif");
    let output = run(&mut dreamvm(&tmp, &["mix", "help"]));
    assert!(
        !output.status.success() && stderr(&output).contains("crate-type = [\"cdylib\", \"rlib\"]"),
        "{}",
        stderr(&output)
    );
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

    // An Elixir module of the same name is never hidden silently.
    write(
        &shop.join("lib/shop_native.ex"),
        "defmodule :shop_native do\n  def total_cents(_, _), do: :elixir\nend\n",
    );
    write(
        &shop.join("dreamvm.toml"),
        "[project]\nname = \"shop\"\nruntime = \"elixir\"\nbeam = { kind = \"mix\" }\n\n\
         [rust]\ncompanion_modules = []\n",
    );
    let (compiled, text) = mix(&shop, &["compile"]);
    assert!(compiled, "{text}");
    assert!(!shop.join(".dreamvm/companions/ebin").exists());
    std::fs::remove_file(shop.join("dreamvm.toml")).expect("remove dreamvm.toml");
    let (compiled, text) = mix(&shop, &["compile"]);
    assert!(
        !compiled
            && text.contains("Rust crate `fast-price` defines the BEAM module `shop_native`")
            && text.contains("shop_native.beam"),
        "{text}"
    );
}
