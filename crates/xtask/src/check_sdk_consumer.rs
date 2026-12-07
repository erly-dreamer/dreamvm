//! SDK consumer check: compiles and tests the public Rust facade from external consumer workspaces.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use cargo_metadata::{DependencyKind, MetadataCommand};

use DependencyKind::{Build, Development, Normal};

/// How a standalone consumer selects the `dreamvm` facade.
enum Profile {
    /// `dreamvm` with its default (`full`) features.
    Default,
    /// `dreamvm` with default features off and exactly these features.
    Features(&'static [&'static str]),
    /// No direct `dreamvm` dependency, and no `dreamvm-*` package at all in
    /// the normal graph (standalone `erly-*` crates).
    Standalone,
    /// No direct `dreamvm` dependency; the graph is not otherwise limited.
    Unchecked,
}

/// A standalone Cargo project outside the root workspace that consumes the
/// public crates the way an application would.
struct Consumer {
    /// Directory holding `Cargo.toml`, relative to the workspace root.
    dir: &'static str,
    /// Cargo package name.
    package: &'static str,
    /// Exactly the declared dependencies the manifest may name.
    dependencies: &'static [(&'static str, DependencyKind)],
    profile: Profile,
    /// Whether `cargo test` runs the tests or only compiles them.
    run_tests: bool,
}

/// Every Cargo manifest under `examples/` plus the LiveView parity harness.
/// Examples whose Rust code is a leaf crate built by `dreamvm` itself (07, 09,
/// 10, 13) are exercised by `dreamvm run` and `dreamvm test` instead.
const EXAMPLES: &[Consumer] = &[
    Consumer {
        dir: "examples/01-rust-rate-limiter",
        package: "rust-rate-limiter",
        dependencies: &[("dreamvm", Normal), ("tokio", Normal)],
        profile: Profile::Features(&["actors"]),
        run_tests: true,
    },
    Consumer {
        dir: "examples/02-rust-supervised-workers",
        package: "rust-supervised-workers",
        dependencies: &[("dreamvm", Normal)],
        profile: Profile::Features(&["actors"]),
        run_tests: true,
    },
    Consumer {
        dir: "examples/03-rust-process-homes",
        package: "rust-process-homes",
        dependencies: &[("dreamvm", Normal), ("tokio", Normal)],
        profile: Profile::Features(&["actors", "fiber"]),
        run_tests: true,
    },
    Consumer {
        dir: "examples/04-rust-durable-grains",
        package: "rust-durable-grains",
        dependencies: &[("dreamvm", Normal), ("tempfile", Normal), ("tokio", Normal)],
        profile: Profile::Features(&["actors", "grains"]),
        run_tests: true,
    },
    Consumer {
        dir: "examples/05-sandboxed-tenant-rules",
        package: "sandboxed-tenant-rules",
        dependencies: &[("dreamvm", Normal), ("dreamvm-build", Build)],
        profile: Profile::Features(&["beam-core"]),
        run_tests: true,
    },
    Consumer {
        dir: "examples/06-rust-and-elixir-services",
        package: "rust-and-elixir-services",
        dependencies: &[("dreamvm", Normal)],
        profile: Profile::Default,
        // Its test boots the Mix application in `beam/`, which `dreamvm test`
        // compiles first; plain `cargo test` has no compiled application.
        run_tests: false,
    },
    Consumer {
        dir: "examples/11-distributed-cluster-and-grains",
        package: "distributed-cluster-and-grains",
        dependencies: &[("dreamvm", Normal), ("tokio", Normal)],
        profile: Profile::Features(&["actors", "cluster", "grains"]),
        run_tests: true,
    },
    Consumer {
        dir: "examples/12-deterministic-sim-and-chaos/rust",
        package: "lease-sim-tests",
        dependencies: &[("dreamvm-test", Development)],
        profile: Profile::Unchecked,
        run_tests: true,
    },
    Consumer {
        dir: "examples/14-standalone-erly-inspector",
        package: "standalone-erly-inspector",
        dependencies: &[
            ("erly-beam", Normal),
            ("erly-etf", Normal),
            ("erly-symbols", Normal),
        ],
        profile: Profile::Standalone,
        run_tests: true,
    },
    // The LiveView parity harness's real HTTP/WebSocket differential needs an
    // explicitly prepared Phoenix application (`just liveview-parity`), so
    // only its binary and test targets are compiled here.
    Consumer {
        dir: "acceptance/liveview_parity",
        package: "dreamvm-liveview-parity",
        dependencies: &[
            ("dreamvm", Normal),
            ("dreamvm-liveview", Normal),
            ("dreamvm", Development),
            ("dreamvm-acceptance", Development),
            ("dreamvm-host-runtime", Development),
            ("dreamvm-test", Development),
            ("tokio", Development),
            ("serde_json", Development),
            ("tempfile", Development),
        ],
        profile: Profile::Default,
        run_tests: false,
    },
];

/// Packages that only the BEAM bytecode engine needs. A `dreamvm` profile
/// without `beam-core` or `full` must not link any of them.
fn is_beam_engine_package(name: &str) -> bool {
    matches!(
        name,
        "dreamvm-ets"
            | "dreamvm-bif-io"
            | "dreamvm-core-code"
            | "dreamvm-core-exec"
            | "dreamvm-core-jit"
    ) || (name.starts_with("dreamvm-bif-") && name != "dreamvm-core-bif")
}

/// Resolves a consumer or example graph without letting cargo rewrite its
/// lockfile, so a stale lockfile fails the check instead of passing quietly.
fn locked_metadata(
    manifest: &cargo_metadata::camino::Utf8Path,
) -> Result<cargo_metadata::Metadata, cargo_metadata::Error> {
    MetadataCommand::new()
        .manifest_path(manifest)
        .other_options(vec!["--locked".to_owned()])
        .exec()
}

pub(crate) fn cmd_check_sdk_consumer() -> Result<(), String> {
    let root = MetadataCommand::new()
        .no_deps()
        .exec()
        .map_err(|error| format!("could not read workspace metadata: {error}"))?;
    let manifest = root
        .workspace_root
        .join("tests/external-consumers/Cargo.toml");

    let declined_allocator_manifest = root
        .workspace_root
        .join("tests/external-consumers/rustler-allocator-declined/Cargo.toml");

    let examples = EXAMPLES;

    // Resolve the standalone consumer and example graphs concurrently, once per
    // manifest (`graph.packages` already holds each package's declared
    // dependencies, avoiding a redundant `--no-deps` pass).
    let (declined_result, feature_graph_result, example_graph_results) = std::thread::scope(|s| {
        let declined_handle = s.spawn(|| {
            MetadataCommand::new()
                .manifest_path(&declined_allocator_manifest)
                .exec()
        });
        let fixture_handle = s.spawn(|| locked_metadata(&manifest));
        let example_handles: Vec<_> = examples
            .iter()
            .map(|example| {
                let example_manifest = root.workspace_root.join(example.dir).join("Cargo.toml");
                s.spawn(move || {
                    locked_metadata(&example_manifest).map_err(|error| {
                            format!(
                                "could not resolve {} graph (if its Cargo.lock is stale, refresh it with `cargo metadata --manifest-path {}/Cargo.toml`): {error}",
                                example.dir, example.dir
                            )
                        })
                })
            })
            .collect();
        let declined = declined_handle.join().expect("declined metadata worker");
        let fixture = fixture_handle
            .join()
            .expect("external consumer metadata worker")
            .map_err(|error| format!(
                    "could not resolve external consumer feature graph (if tests/external-consumers/Cargo.lock is stale, refresh it with `cargo metadata --manifest-path tests/external-consumers/Cargo.toml`): {error}"
                ));
        let example_graphs: Vec<_> = example_handles
            .into_iter()
            .map(|handle| handle.join().expect("example metadata worker"))
            .collect();
        (declined, fixture, example_graphs)
    });

    match declined_result {
        Ok(_) => {
            return Err(
                "Rustler's permanently declined allocator feature unexpectedly resolved".to_owned(),
            );
        }
        Err(error) => {
            let message = error.to_string();
            if !message.contains("feature `allocator`")
                || !message.contains("does not have that feature")
            {
                return Err(format!(
                    "Rustler allocator rejection did not identify the declined feature: {error}"
                ));
            }
        }
    }

    let feature_graph = feature_graph_result?;
    let fixture = &feature_graph;
    let native = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "native-sdk-consumer")
        .ok_or_else(|| "external consumers must include native-sdk-consumer".to_owned())?;
    let nif = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "nif-component-consumer")
        .ok_or_else(|| "external consumers must include nif-component-consumer".to_owned())?;
    let dependency_kinds = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "facade-dependency-kinds")
        .ok_or_else(|| "external consumers must include facade-dependency-kinds".to_owned())?;
    let native_capability = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "native-capability-requester")
        .ok_or_else(|| "external consumers must include native-capability-requester".to_owned())?;
    let beam_capability = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "beam-capability-requester")
        .ok_or_else(|| "external consumers must include beam-capability-requester".to_owned())?;
    let test_facade = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "test-facade-consumer")
        .ok_or_else(|| "external consumers must include test-facade-consumer".to_owned())?;
    let child_tools = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "embedded-child-tools")
        .ok_or_else(|| "external consumers must include embedded-child-tools".to_owned())?;
    let rustler_default = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "rustler-feature-default")
        .ok_or_else(|| "external consumers must include rustler-feature-default".to_owned())?;
    let rustler_requester = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "rustler-feature-requester")
        .ok_or_else(|| "external consumers must include rustler-feature-requester".to_owned())?;

    let dependencies = |package: &cargo_metadata::Package| {
        package
            .dependencies
            .iter()
            .map(|dependency| (dependency.name.to_string(), dependency.kind))
            .collect::<HashSet<_>>()
    };
    let native_dependencies = dependencies(native);
    let expected_native = HashSet::from([
        ("dreamvm".to_owned(), DependencyKind::Normal),
        ("dreamvm-test".to_owned(), DependencyKind::Development),
    ]);
    if native_dependencies != expected_native {
        return Err(format!(
            "native SDK consumer dependencies must be exactly dreamvm plus the dreamvm-test dev dependency; found {native_dependencies:?}"
        ));
    }
    if native
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm")
        .and_then(|dependency| dependency.rename.as_deref())
        != Some("sdk")
    {
        return Err("native SDK fixture must exercise a renamed facade dependency".to_owned());
    }
    let nif_dependencies = dependencies(nif);
    let expected_nif = HashSet::from([("dreamvm-nif".to_owned(), DependencyKind::Normal)]);
    if nif_dependencies != expected_nif {
        return Err(format!(
            "NIF component consumer must depend only on dreamvm-nif; found {nif_dependencies:?}"
        ));
    }
    if nif
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm-nif")
        .and_then(|dependency| dependency.rename.as_deref())
        != Some("codec")
    {
        return Err("NIF fixture must exercise a renamed component dependency".to_owned());
    }

    let kind_dependencies = dependencies(dependency_kinds);
    let expected_kinds = HashSet::from([
        ("dreamvm".to_owned(), DependencyKind::Normal),
        ("dreamvm-nif".to_owned(), DependencyKind::Development),
    ]);
    if kind_dependencies != expected_kinds {
        return Err(format!(
            "dependency-kind fixture must pair the normal facade with a dev-only component; found {kind_dependencies:?}"
        ));
    }

    let capability_dependencies = dependencies(native_capability);
    let expected_capability = HashSet::from([("dreamvm".to_owned(), DependencyKind::Normal)]);
    if capability_dependencies != expected_capability {
        return Err(format!(
            "native capability fixture must depend only on dreamvm; found {capability_dependencies:?}"
        ));
    }
    let native_sdk = native_capability
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm")
        .ok_or_else(|| "native capability fixture must depend on dreamvm".to_owned())?;
    if native_sdk.rename.as_deref() != Some("sdk")
        || native_sdk.uses_default_features
        || !(matches!(native_sdk.features.as_slice(), [f] if f == "actors")
            || matches!(
                native_sdk.features.as_slice(),
                [a, b] if (a == "actors" && b == "fiber") || (a == "fiber" && b == "actors")
            ))
    {
        return Err(format!(
            "native capability fixture must rename the facade and request only actors (+ optional fiber); rename={:?}, default_features={}, features={:?}",
            native_sdk.rename, native_sdk.uses_default_features, native_sdk.features
        ));
    }

    let beam_dependencies = dependencies(beam_capability);
    if beam_dependencies != expected_capability {
        return Err(format!(
            "BEAM capability fixture must depend only on dreamvm; found {beam_dependencies:?}"
        ));
    }
    let beam_sdk = beam_capability
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm")
        .ok_or_else(|| "BEAM capability fixture must depend on dreamvm".to_owned())?;
    if beam_sdk.uses_default_features
        || !matches!(beam_sdk.features.as_slice(), [f] if f == "beam-std" || f == "beam-core")
    {
        return Err(format!(
            "BEAM capability fixture must request only the additive beam-std/beam-core feature; default_features={}, features={:?}",
            beam_sdk.uses_default_features, beam_sdk.features
        ));
    }

    let test_facade_dependencies = dependencies(test_facade);
    let expected_test_facade = HashSet::from([("dreamvm-test".to_owned(), DependencyKind::Normal)]);
    if test_facade_dependencies != expected_test_facade {
        return Err(format!(
            "test facade consumer must depend only on dreamvm-test; found {test_facade_dependencies:?}"
        ));
    }

    // The toolchain host reaches `dispatch()` through the facade alone; the
    // CLI crate and `clap` must not be needed (or linked) to run embedded tools.
    let child_tools_dependencies = dependencies(child_tools);
    let expected_child_tools = HashSet::from([
        ("dreamvm".to_owned(), DependencyKind::Normal),
        ("tempfile".to_owned(), DependencyKind::Development),
    ]);
    if child_tools_dependencies != expected_child_tools {
        return Err(format!(
            "toolchain consumer must depend only on dreamvm plus the tempfile dev dependency; found {child_tools_dependencies:?}"
        ));
    }
    let child_tools_sdk = child_tools
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm")
        .ok_or_else(|| "toolchain consumer must depend on dreamvm".to_owned())?;
    if !child_tools_sdk
        .features
        .iter()
        .any(|feature| feature == "toolchain")
    {
        return Err(format!(
            "toolchain consumer must request the `toolchain` feature; features={:?}",
            child_tools_sdk.features
        ));
    }
    if feature_graph
        .packages
        .iter()
        .any(|package| package.name.as_str() == "dreamvm-cli")
    {
        return Err("external consumers must not pull in dreamvm-cli".to_owned());
    }
    if feature_graph
        .packages
        .iter()
        .any(|package| package.name.as_str() == "clap")
    {
        return Err("external consumers must not pull in clap via dreamvm/toolchain".to_owned());
    }

    let rustler_only = HashSet::from([("rustler".to_owned(), DependencyKind::Normal)]);
    for (label, package) in [
        ("Rustler default-feature fixture", rustler_default),
        ("Rustler explicit-feature fixture", rustler_requester),
    ] {
        let found = dependencies(package);
        if found != rustler_only {
            return Err(format!(
                "{label} must depend only on rustler; found {found:?}"
            ));
        }
    }

    let rustler_default_dependency = rustler_default
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "rustler")
        .ok_or_else(|| "Rustler default-feature fixture must depend on rustler".to_owned())?;
    if !rustler_default_dependency.uses_default_features
        || !rustler_default_dependency.features.is_empty()
    {
        return Err(format!(
            "Rustler default-feature fixture must request only defaults; default_features={}, features={:?}",
            rustler_default_dependency.uses_default_features, rustler_default_dependency.features
        ));
    }

    let rustler_explicit_dependency = rustler_requester
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "rustler")
        .ok_or_else(|| "Rustler explicit-feature fixture must depend on rustler".to_owned())?;
    let requested_rustler_features = rustler_explicit_dependency
        .features
        .iter()
        .map(ToString::to_string)
        .collect::<HashSet<_>>();
    let expected_rustler_request = HashSet::from([
        "big_integer".to_owned(),
        "derive".to_owned(),
        "nif_version_2_17".to_owned(),
        "serde".to_owned(),
    ]);
    if rustler_explicit_dependency.uses_default_features
        || requested_rustler_features != expected_rustler_request
    {
        return Err(format!(
            "Rustler explicit-feature fixture must disable defaults and request the safe 0.37.4 feature set; default_features={}, features={:?}",
            rustler_explicit_dependency.uses_default_features, rustler_explicit_dependency.features
        ));
    }

    let rustler_package = feature_graph
        .packages
        .iter()
        .find(|package| package.name.as_str() == "rustler")
        .ok_or_else(|| "external consumer graph must include the Rustler shim".to_owned())?;
    if rustler_package.version.to_string() != "0.37.4" {
        return Err(format!(
            "external consumer graph must resolve the Rustler 0.37.4 shim; found {}",
            rustler_package.version
        ));
    }
    let declared_rustler_features = rustler_package
        .features
        .iter()
        .map(|(feature, edges)| {
            (
                feature.to_string(),
                edges
                    .iter()
                    .map(ToString::to_string)
                    .collect::<HashSet<_>>(),
            )
        })
        .collect::<HashMap<_, _>>();
    let expected_declared_rustler_features = HashMap::from([
        (
            "big_integer".to_owned(),
            HashSet::from(["dep:num-bigint".to_owned()]),
        ),
        (
            "default".to_owned(),
            HashSet::from(["nif_version_2_15".to_owned()]),
        ),
        ("derive".to_owned(), HashSet::new()),
        ("nif_version_2_14".to_owned(), HashSet::new()),
        (
            "nif_version_2_15".to_owned(),
            HashSet::from(["nif_version_2_14".to_owned()]),
        ),
        (
            "nif_version_2_16".to_owned(),
            HashSet::from(["nif_version_2_15".to_owned()]),
        ),
        (
            "nif_version_2_17".to_owned(),
            HashSet::from(["nif_version_2_16".to_owned()]),
        ),
        ("serde".to_owned(), HashSet::from(["dep:serde".to_owned()])),
    ]);
    if declared_rustler_features != expected_declared_rustler_features {
        return Err(format!(
            "Rustler 0.37.4 must declare exactly the safe feature graph: found {declared_rustler_features:?}, expected {expected_declared_rustler_features:?}"
        ));
    }
    let optional_rustler_dependencies = rustler_package
        .dependencies
        .iter()
        .filter(|dependency| dependency.kind == DependencyKind::Normal && dependency.optional)
        .map(|dependency| (dependency.name.to_string(), dependency.req.to_string()))
        .collect::<HashSet<_>>();
    let expected_optional_rustler_dependencies = HashSet::from([
        ("num-bigint".to_owned(), "^0.4".to_owned()),
        ("serde".to_owned(), "^1".to_owned()),
    ]);
    if optional_rustler_dependencies != expected_optional_rustler_dependencies {
        return Err(format!(
            "Rustler 0.37.4 must declare exactly its safe optional dependencies: found {optional_rustler_dependencies:?}, expected {expected_optional_rustler_dependencies:?}"
        ));
    }
    let rustler_node = feature_graph
        .resolve
        .as_ref()
        .into_iter()
        .flat_map(|resolve| &resolve.nodes)
        .find(|node| node.id == rustler_package.id)
        .ok_or_else(|| "external consumer graph must resolve a Rustler feature node".to_owned())?;
    let unified_rustler_features = rustler_node
        .features
        .iter()
        .map(ToString::to_string)
        .collect::<HashSet<_>>();
    let expected_unified_rustler_features = HashSet::from([
        "big_integer".to_owned(),
        "default".to_owned(),
        "derive".to_owned(),
        "nif_version_2_14".to_owned(),
        "nif_version_2_15".to_owned(),
        "nif_version_2_16".to_owned(),
        "nif_version_2_17".to_owned(),
        "serde".to_owned(),
    ]);
    if unified_rustler_features != expected_unified_rustler_features {
        return Err(format!(
            "Rustler 0.37.4 features did not unify through the exact safe chain: found {unified_rustler_features:?}, expected {expected_unified_rustler_features:?}"
        ));
    }

    for (example, graph_result) in examples.iter().zip(example_graph_results) {
        let graph = graph_result?;
        check_example_graph(example, &graph)?;
        if let Profile::Features(wanted) = example.profile {
            let manifest = root.workspace_root.join(example.dir).join("Cargo.toml");
            let linked = normal_build_packages(
                example.dir,
                root.workspace_root.as_str(),
                root.target_directory.as_str(),
                manifest.as_str(),
            )?;
            check_profile_closure(example.dir, wanted, &linked)?;
        }
    }

    // Verify that `dreamvm` and `dreamvm-runner` under `--no-default-features
    // --features mobile-aot` include `dreamvm-core-jit` (`aot-runtime`) while
    // pulling zero `cranelift-*` and zero `memmap2` packages, and lint cleanly.
    for mobile_pkg in ["dreamvm", "dreamvm-runner"] {
        let tree_out = Command::new("cargo")
            .current_dir(&root.workspace_root)
            .env("CARGO_TARGET_DIR", root.target_directory.as_str())
            .args([
                "tree",
                "--frozen",
                "-p",
                mobile_pkg,
                "--no-default-features",
                "--features",
                "mobile-aot",
                "-e",
                "normal",
                "--prefix",
                "none",
            ])
            .output()
            .map_err(|error| {
                format!("failed to inspect `{mobile_pkg}` mobile-aot dependency tree: {error}")
            })?;
        if !tree_out.status.success() {
            return Err(format!(
                "`cargo tree` failed for `{mobile_pkg}` mobile-aot:\n{}",
                String::from_utf8_lossy(&tree_out.stderr)
            ));
        }
        let tree_stdout = String::from_utf8_lossy(&tree_out.stdout);
        let mut saw_core_jit = false;
        let mut forbidden_jit_pkgs = Vec::new();
        for line in tree_stdout.lines() {
            let Some(pkg) = line.split_whitespace().next() else {
                continue;
            };
            if pkg == "dreamvm-core-jit" {
                saw_core_jit = true;
            }
            if pkg.starts_with("cranelift") || pkg == "memmap2" {
                forbidden_jit_pkgs.push(pkg.to_owned());
            }
        }
        forbidden_jit_pkgs.sort();
        forbidden_jit_pkgs.dedup();
        if !saw_core_jit {
            return Err(format!(
                "`{mobile_pkg}` mobile-aot graph must include `dreamvm-core-jit` (`aot-runtime`)"
            ));
        }
        if !forbidden_jit_pkgs.is_empty() {
            return Err(format!(
                "`{mobile_pkg}` mobile-aot graph must contain zero cranelift/memmap2 packages, found: {forbidden_jit_pkgs:?}"
            ));
        }
    }

    let mobile_aot_clippy = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "clippy",
            "--frozen",
            "-p",
            "dreamvm",
            "-p",
            "dreamvm-runner",
            "--no-default-features",
            "--features",
            "mobile-aot",
            "--lib",
            "--",
            "-D",
            "warnings",
        ])
        .status()
        .map_err(|error| format!("failed to lint mobile-aot packages: {error}"))?;
    if !mobile_aot_clippy.success() {
        return Err(format!(
            "mobile-aot clippy failed (exit {})",
            mobile_aot_clippy.code().unwrap_or(-1)
        ));
    }

    // The workspace clippy pass exercises the default BEAM-enabled facade.
    // Check the native-only facade as a primary package too, so warnings in
    // feature-gated code fail the same gate instead of merely appearing while
    // the consumer fixtures compile.
    let native_clippy_status = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "clippy",
            "--frozen",
            "-p",
            "dreamvm-host-runtime",
            "-p",
            "dreamvm",
            "--no-default-features",
            "--features",
            "actors,fiber",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ])
        .status()
        .map_err(|error| format!("failed to lint the native-only SDK facade: {error}"))?;
    if !native_clippy_status.success() {
        return Err(format!(
            "native-only SDK facade lint failed (exit {})",
            native_clippy_status.code().unwrap_or(-1)
        ));
    }

    let beam_core_clippy_status = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "clippy",
            "--frozen",
            "-p",
            "dreamvm-host-runtime",
            "-p",
            "dreamvm",
            "--no-default-features",
            "--features",
            "beam-core",
            "--lib",
            "--",
            "-D",
            "warnings",
        ])
        .status()
        .map_err(|error| format!("failed to lint the beam-core SDK facade: {error}"))?;
    if !beam_core_clippy_status.success() {
        return Err(format!(
            "beam-core SDK facade lint failed (exit {})",
            beam_core_clippy_status.code().unwrap_or(-1)
        ));
    }

    let host_runtime_status = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "test",
            "--frozen",
            "-p",
            "dreamvm-host-runtime",
            "--no-default-features",
            "--features",
            "actors,fiber",
        ])
        .status()
        .map_err(|error| format!("failed to run native-only host-runtime tests: {error}"))?;
    if !host_runtime_status.success() {
        return Err(format!(
            "native-only host-runtime tests failed (exit {})",
            host_runtime_status.code().unwrap_or(-1)
        ));
    }

    // Run this package by itself before the external workspace's BEAM
    // requester can unify features. This is the one-dependency proof that the
    // native-only facade, its derives, and its runtime behavior stand alone.
    let native_capability_status = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "test",
            "--frozen",
            "--manifest-path",
            manifest.as_str(),
            "-p",
            "native-capability-requester",
            "--all-targets",
        ])
        .status()
        .map_err(|error| format!("failed to run native-only SDK consumer: {error}"))?;
    if !native_capability_status.success() {
        return Err(format!(
            "native-only SDK consumer failed (exit {})",
            native_capability_status.code().unwrap_or(-1)
        ));
    }

    // Compile this library without dev dependencies first. The fixture exists
    // to catch macros accidentally resolving through its dev-only component.
    let normal_build = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "check",
            "--frozen",
            "--manifest-path",
            manifest.as_str(),
            "-p",
            "facade-dependency-kinds",
            "--lib",
        ])
        .status()
        .map_err(|error| format!("failed to check normal facade dependencies: {error}"))?;
    if !normal_build.success() {
        return Err(format!(
            "normal facade dependency check failed (exit {})",
            normal_build.code().unwrap_or(-1)
        ));
    }

    let status = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "test",
            "--frozen",
            "--manifest-path",
            manifest.as_str(),
            "--workspace",
            "--all-targets",
        ])
        .status()
        .map_err(|error| format!("failed to run external consumer check: {error}"))?;
    if !status.success() {
        return Err(format!(
            "external consumer check failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    // Run the standalone example test suites with bounded concurrency: Cargo
    // serializes its brief fingerprint check on `CARGO_TARGET_DIR`, then drops
    // the build lock while the isolated test binaries execute in parallel.
    let next_index = AtomicUsize::new(0);
    let worker_count = examples.len().min(4);
    let results: Vec<std::sync::Mutex<Option<Result<(), String>>>> = (0..examples.len())
        .map(|_| std::sync::Mutex::new(None))
        .collect();
    std::thread::scope(|s| {
        let results_ref = &results;
        let next_ref = &next_index;
        let examples_ref = &examples;
        let root_ref = &root;
        for _ in 0..worker_count {
            s.spawn(move || {
                loop {
                    let index = next_ref.fetch_add(1, Ordering::Relaxed);
                    if index >= examples_ref.len() {
                        break;
                    }
                    let example = &examples_ref[index];
                    let name = example.dir;
                    let example_manifest =
                        root_ref.workspace_root.join(example.dir).join("Cargo.toml");
                    let mut command = Command::new("cargo");
                    command
                        .current_dir(&root_ref.workspace_root)
                        .env("CARGO_TARGET_DIR", root_ref.target_directory.as_str())
                        .args([
                            "test",
                            "--frozen",
                            "--manifest-path",
                            example_manifest.as_str(),
                            "--all-targets",
                        ]);
                    if !example.run_tests {
                        command.arg("--no-run");
                    }
                    let outcome = match command.output() {
                        Ok(output) if output.status.success() => Ok(()),
                        Ok(output) => Err(format!(
                            "{name} failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
                            output.status.code().unwrap_or(-1),
                            String::from_utf8_lossy(&output.stdout),
                            String::from_utf8_lossy(&output.stderr),
                        )),
                        Err(error) => Err(format!("failed to check {name}: {error}")),
                    };
                    *results_ref[index].lock().expect("example slot lock") = Some(outcome);
                }
            });
        }
    });
    for outcome in results
        .into_iter()
        .filter_map(|slot| slot.into_inner().expect("example slot lock"))
    {
        outcome?;
    }

    eprintln!("check-sdk-consumer: ok");
    Ok(())
}

/// Check one standalone consumer's declared dependencies, `dreamvm` profile,
/// and resolved package graph.
fn check_example_graph(example: &Consumer, graph: &cargo_metadata::Metadata) -> Result<(), String> {
    let name = example.dir;
    let package = graph
        .packages
        .iter()
        .find(|package| package.name.as_str() == example.package)
        .ok_or_else(|| format!("{name} must define package {}", example.package))?;
    let found: HashSet<(String, DependencyKind)> = package
        .dependencies
        .iter()
        .map(|dependency| (dependency.name.to_string(), dependency.kind))
        .collect();
    let expected: HashSet<(String, DependencyKind)> = example
        .dependencies
        .iter()
        .map(|(dependency, kind)| ((*dependency).to_owned(), *kind))
        .collect();
    if found != expected {
        return Err(format!(
            "{name} has unexpected dependencies: found {found:?}, expected {expected:?}"
        ));
    }

    let linked: Vec<&str> = graph
        .packages
        .iter()
        .map(|package| package.name.as_str())
        .collect();
    let sdk = package
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm");
    match (&example.profile, sdk) {
        (Profile::Default, Some(sdk)) => {
            if !sdk.uses_default_features {
                return Err(format!(
                    "{name} must use the default `dreamvm` features; features={:?}",
                    sdk.features
                ));
            }
        }
        (Profile::Features(wanted), Some(sdk)) => {
            let requested: HashSet<&str> = sdk.features.iter().map(String::as_str).collect();
            let wanted_set: HashSet<&str> = wanted.iter().copied().collect();
            if sdk.uses_default_features || requested != wanted_set {
                return Err(format!(
                    "{name} must disable default features and request exactly {wanted:?}; default_features={}, features={:?}",
                    sdk.uses_default_features, sdk.features
                ));
            }
        }
        (Profile::Standalone, None) => {
            let runtime: Vec<&str> = linked
                .iter()
                .copied()
                .filter(|package| package.starts_with("dreamvm"))
                .collect();
            if !runtime.is_empty() {
                return Err(format!(
                    "{name} uses standalone crates only but links {runtime:?}"
                ));
            }
        }
        (Profile::Unchecked, None) => {}
        (_, Some(_)) => return Err(format!("{name} must not depend on `dreamvm` directly")),
        (_, None) => return Err(format!("{name} must depend on `dreamvm`")),
    }

    if linked.contains(&"dreamvm-cli") {
        return Err(format!("{name} must not pull in dreamvm-cli"));
    }
    let archive_features = graph
        .resolve
        .as_ref()
        .into_iter()
        .flat_map(|resolve| &resolve.nodes)
        .flat_map(|node| &node.features)
        .filter(|feature| matches!(feature.as_str(), "embedded-otp" | "embedded-elixir"))
        .collect::<Vec<_>>();
    if !archive_features.is_empty() {
        return Err(format!(
            "{name} must not enable embedded runtime archives; found {archive_features:?}"
        ));
    }
    Ok(())
}

/// The packages `cargo tree` reports for an example's normal (non-dev,
/// non-build) dependency graph. Unlike `cargo metadata`, this is the graph
/// Cargo actually builds, so a weak `dep?/feature` reference does not count as
/// linking `dep`.
fn normal_build_packages(
    name: &str,
    workspace_root: &str,
    target_dir: &str,
    manifest: &str,
) -> Result<BTreeSet<String>, String> {
    let tree_out = Command::new("cargo")
        .current_dir(workspace_root)
        .env("CARGO_TARGET_DIR", target_dir)
        .args([
            "tree",
            "--frozen",
            "--manifest-path",
            manifest,
            "-e",
            "normal",
            "--prefix",
            "none",
        ])
        .output()
        .map_err(|error| format!("failed to inspect the {name} dependency tree: {error}"))?;
    if !tree_out.status.success() {
        return Err(format!(
            "`cargo tree` failed for {name}:\n{}",
            String::from_utf8_lossy(&tree_out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&tree_out.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_owned)
        .collect())
}

/// A feature-selected `dreamvm` profile links only what it asks for:
/// - without `beam-core`, none of the BEAM engine packages, and no
///   `dreamvm-cluster` unless `cluster` is requested;
/// - with `beam-core`, which evaluates BEAM code synchronously, no Tokio,
///   fibers, TLS, compression, clustering, or Cranelift code generator.
fn check_profile_closure(
    name: &str,
    wanted: &[&str],
    linked: &BTreeSet<String>,
) -> Result<(), String> {
    let excluded = |package: &str| {
        if wanted.contains(&"beam-core") {
            matches!(
                package,
                "tokio"
                    | "mio"
                    | "corosensei"
                    | "ring"
                    | "libz-sys"
                    | "zstd-sys"
                    | "dreamvm-cluster"
                    | "memmap2"
            ) || package.starts_with("cranelift")
        } else {
            is_beam_engine_package(package)
                || (package == "dreamvm-cluster" && !wanted.contains(&"cluster"))
        }
    };
    let found: Vec<&str> = linked
        .iter()
        .map(String::as_str)
        .filter(|package| excluded(package))
        .collect();
    if found.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{name} ({wanted:?}) links packages its profile excludes: {found:?}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::locked_metadata;
    use cargo_metadata::camino::Utf8PathBuf;

    #[test]
    fn locked_metadata_rejects_a_stale_lockfile_without_rewriting_it() {
        let dir = tempfile::tempdir().expect("scratch dir");
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf-8 temp dir");
        std::fs::create_dir(root.join("src")).expect("src dir");
        std::fs::write(root.join("src/lib.rs"), "").expect("lib.rs");
        let manifest = root.join("Cargo.toml");
        let lock = root.join("Cargo.lock");
        let package = |version: &str| {
            format!("[package]\nname = \"scratch\"\nversion = \"{version}\"\nedition = \"2021\"\n")
        };
        std::fs::write(&manifest, package("0.1.0")).expect("manifest");
        std::fs::write(
            &lock,
            "version = 4\n\n[[package]]\nname = \"scratch\"\nversion = \"0.1.0\"\n",
        )
        .expect("lockfile");
        locked_metadata(&manifest).expect("a fresh lockfile resolves");

        std::fs::write(&manifest, package("0.2.0")).expect("stale manifest");
        let before = std::fs::read(&lock).expect("read lockfile");
        assert!(
            locked_metadata(&manifest).is_err(),
            "a stale lockfile must be rejected"
        );
        assert_eq!(
            std::fs::read(&lock).expect("reread lockfile"),
            before,
            "the rejected resolution must leave the lockfile untouched"
        );
    }
}
