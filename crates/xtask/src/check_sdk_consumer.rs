//! SDK consumer check: compiles and tests the public Rust facade from external consumer workspaces.

use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use cargo_metadata::{DependencyKind, MetadataCommand};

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

    let native_only = HashSet::from([("dreamvm".to_owned(), DependencyKind::Normal)]);
    let embedded_rules = HashSet::from([
        ("dreamvm".to_owned(), DependencyKind::Normal),
        ("dreamvm-build".to_owned(), DependencyKind::Build),
    ]);
    let native_with_tokio = HashSet::from([
        ("dreamvm".to_owned(), DependencyKind::Normal),
        ("tokio".to_owned(), DependencyKind::Normal),
    ]);
    let interop_test = HashSet::from([
        ("dreamvm".to_owned(), DependencyKind::Normal),
        ("dreamvm-test".to_owned(), DependencyKind::Development),
    ]);
    let examples = [
        (
            "native-counter",
            "dreamvm-native-counter-example",
            native_only.clone(),
        ),
        (
            "native-supervision",
            "dreamvm-native-supervision-example",
            native_only.clone(),
        ),
        (
            "gleam-service",
            "dreamvm-gleam-service-example",
            HashSet::from([
                ("dreamvm".to_owned(), DependencyKind::Normal),
                ("dreamvm-build".to_owned(), DependencyKind::Build),
                ("dreamvm-test".to_owned(), DependencyKind::Development),
                ("tempfile".to_owned(), DependencyKind::Development),
            ]),
        ),
        (
            "native-event-handler",
            "dreamvm-native-event-handler-example",
            HashSet::from([
                ("dreamvm".to_owned(), DependencyKind::Normal),
                (
                    "dreamvm-test-support".to_owned(),
                    DependencyKind::Development,
                ),
                ("dreamvm-test".to_owned(), DependencyKind::Development),
                ("tempfile".to_owned(), DependencyKind::Development),
            ]),
        ),
        (
            "tokenboard",
            "dreamvm-tokenboard-example",
            HashSet::from([
                ("dreamvm".to_owned(), DependencyKind::Normal),
                ("dreamvm-liveview".to_owned(), DependencyKind::Normal),
            ]),
        ),
        (
            "acceptance/liveview_parity",
            "dreamvm-liveview-parity",
            HashSet::from([
                ("dreamvm".to_owned(), DependencyKind::Normal),
                ("dreamvm-liveview".to_owned(), DependencyKind::Normal),
                ("dreamvm-acceptance".to_owned(), DependencyKind::Development),
                ("dreamvm-test".to_owned(), DependencyKind::Development),
                ("tokio".to_owned(), DependencyKind::Development),
                ("serde_json".to_owned(), DependencyKind::Development),
            ]),
        ),
        (
            "embedded-rules",
            "dreamvm-embedded-rules-example",
            embedded_rules,
        ),
        (
            "embedded-elixir",
            "dreamvm-embedded-elixir-example",
            native_with_tokio.clone(),
        ),
        (
            "calling-beam",
            "dreamvm-calling-beam-example",
            native_only.clone(),
        ),
        (
            "process-homes",
            "dreamvm-process-homes-example",
            native_only.clone(),
        ),
        (
            "tokio-host",
            "dreamvm-tokio-host-example",
            native_with_tokio,
        ),
        (
            "interop-testing",
            "dreamvm-interop-testing-example",
            interop_test,
        ),
        (
            "script-sandbox",
            "dreamvm-script-sandbox-example",
            native_only,
        ),
        (
            "durable-grains",
            "dreamvm-durable-grains-example",
            HashSet::from([
                ("dreamvm".to_owned(), DependencyKind::Normal),
                ("tokio".to_owned(), DependencyKind::Normal),
                ("tempfile".to_owned(), DependencyKind::Development),
            ]),
        ),
    ];

    // Resolve the standalone consumer and example graphs concurrently, once per
    // manifest (`graph.packages` already holds each package's declared
    // dependencies, avoiding a redundant `--no-deps` pass).
    let (declined_result, feature_graph_result, example_graph_results) = std::thread::scope(|s| {
        let declined_handle = s.spawn(|| {
            MetadataCommand::new()
                .manifest_path(&declined_allocator_manifest)
                .exec()
        });
        let fixture_handle = s.spawn(|| MetadataCommand::new().manifest_path(&manifest).exec());
        let example_handles: Vec<_> = examples
            .iter()
            .map(|(name, _, _)| {
                let rel = if name.contains('/') {
                    format!("{name}/Cargo.toml")
                } else {
                    format!("examples/{name}/Cargo.toml")
                };
                let example_manifest = root.workspace_root.join(rel);
                s.spawn(move || {
                    MetadataCommand::new()
                        .manifest_path(&example_manifest)
                        .exec()
                        .map_err(|error| format!("could not resolve {name} graph: {error}"))
                })
            })
            .collect();
        let declined = declined_handle.join().expect("declined metadata worker");
        let fixture = fixture_handle
            .join()
            .expect("external consumer metadata worker")
            .map_err(|error| format!("could not resolve external consumer feature graph: {error}"));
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
        || !matches!(native_sdk.features.as_slice(), [f] if f == "native-processes" || f == "actors")
    {
        return Err(format!(
            "native capability fixture must rename the facade and request only native-processes/actors; rename={:?}, default_features={}, features={:?}",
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
        || !matches!(beam_sdk.features.as_slice(), [f] if f == "beam" || f == "beam-core")
    {
        return Err(format!(
            "BEAM capability fixture must request only the additive beam/beam-core feature; default_features={}, features={:?}",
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

    for ((name, package_name, expected_dependencies), graph_result) in
        examples.iter().zip(example_graph_results)
    {
        let graph = graph_result?;
        let example_package = graph
            .packages
            .iter()
            .find(|package| package.name.as_str() == *package_name)
            .ok_or_else(|| format!("examples must include {package_name}"))?;
        let example_dependencies = dependencies(example_package);
        if &example_dependencies != expected_dependencies {
            return Err(format!(
                "{name} has unexpected dependencies: found {example_dependencies:?}, expected {expected_dependencies:?}"
            ));
        }

        if *name == "durable-grains" {
            let sdk = example_package
                .dependencies
                .iter()
                .find(|dependency| dependency.name == "dreamvm")
                .ok_or_else(|| "durable-grains must depend on dreamvm".to_owned())?;
            let requested: HashSet<&str> = sdk.features.iter().map(String::as_str).collect();
            let expected = HashSet::from(["actors", "grains"]);
            if sdk.uses_default_features || requested != expected {
                return Err(format!(
                    "durable-grains must disable default features and request `actors` + `grains`; default_features={}, features={:?}",
                    sdk.uses_default_features, sdk.features
                ));
            }
            let forbidden_beam_packages = [
                "dreamvm-ets",
                "dreamvm-bif-io",
                "dreamvm-core-code",
                "dreamvm-core-exec",
                "dreamvm-core-jit",
            ];
            let forbidden_found = graph
                .packages
                .iter()
                .map(|package| package.name.as_str())
                .filter(|pkg| {
                    forbidden_beam_packages.contains(pkg)
                        || (pkg.starts_with("dreamvm-bif-") && *pkg != "dreamvm-core-bif")
                })
                .collect::<Vec<_>>();
            if !forbidden_found.is_empty() {
                return Err(format!(
                    "durable-grains (`actors, grains`) graph links BEAM engine packages: {forbidden_found:?}"
                ));
            }
        }

        if matches!(
            *name,
            "native-counter" | "native-supervision" | "process-homes" | "tokio-host"
        ) {
            let sdk = example_package
                .dependencies
                .iter()
                .find(|dependency| dependency.name == "dreamvm")
                .ok_or_else(|| format!("{name} must depend on dreamvm"))?;
            let valid_features = match (*name, sdk.features.as_slice()) {
                ("native-counter" | "native-supervision" | "tokio-host", [f]) => f == "actors",
                ("process-homes", [f]) => f == "native-processes",
                ("process-homes", [a, b]) => {
                    (a == "actors" && b == "fiber") || (a == "fiber" && b == "actors")
                }
                _ => false,
            };
            if sdk.uses_default_features || !valid_features {
                return Err(format!(
                    "{name} must request only `actors` (or `actors` + `fiber` / legacy `native-processes` for process-homes); default_features={}, features={:?}",
                    sdk.uses_default_features, sdk.features
                ));
            }
        }

        if *name == "script-sandbox" {
            let sdk = example_package
                .dependencies
                .iter()
                .find(|dependency| dependency.name == "dreamvm")
                .ok_or_else(|| "script-sandbox must depend on dreamvm".to_owned())?;
            if sdk.uses_default_features
                || !matches!(sdk.features.as_slice(), [f] if f == "beam-core")
            {
                return Err(format!(
                    "script-sandbox must disable default features and request only `beam-core`; default_features={}, features={:?}",
                    sdk.uses_default_features, sdk.features
                ));
            }
            let sandbox_manifest = root
                .workspace_root
                .join("examples/script-sandbox/Cargo.toml");
            let tree_out = Command::new("cargo")
                .current_dir(&root.workspace_root)
                .env("CARGO_TARGET_DIR", root.target_directory.as_str())
                .args([
                    "tree",
                    "--frozen",
                    "--manifest-path",
                    sandbox_manifest.as_str(),
                    "-e",
                    "normal",
                    "--prefix",
                    "none",
                ])
                .output()
                .map_err(|error| {
                    format!("failed to inspect `script-sandbox` dependency tree: {error}")
                })?;
            if !tree_out.status.success() {
                return Err(format!(
                    "`cargo tree` failed for `script-sandbox`:\n{}",
                    String::from_utf8_lossy(&tree_out.stderr)
                ));
            }
            let tree_stdout = String::from_utf8_lossy(&tree_out.stdout);
            let forbidden = [
                "tokio",
                "mio",
                "corosensei",
                "ring",
                "libz-sys",
                "zstd-sys",
                "dreamvm-cluster",
                "memmap2",
            ];
            let mut found_forbidden = Vec::new();
            for line in tree_stdout.lines() {
                let Some(pkg) = line.split_whitespace().next() else {
                    continue;
                };
                if forbidden.contains(&pkg) || pkg.starts_with("cranelift") {
                    found_forbidden.push(pkg.to_owned());
                }
            }
            found_forbidden.sort();
            found_forbidden.dedup();
            if !found_forbidden.is_empty() {
                return Err(format!(
                    "`script-sandbox` (`beam-core`) graph must pull 0 forbidden packages, found: {found_forbidden:?}"
                ));
            }
        }

        if graph
            .packages
            .iter()
            .any(|package| package.name.as_str() == "dreamvm-cli")
        {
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

        if matches!(
            *name,
            "native-counter" | "native-supervision" | "process-homes" | "tokio-host"
        ) {
            let forbidden_native_packages = [
                "dreamvm-ets",
                "dreamvm-cluster",
                "dreamvm-bif-io",
                "dreamvm-core-code",
                "dreamvm-core-exec",
                "dreamvm-core-jit",
            ];
            let forbidden_found = graph
                .packages
                .iter()
                .map(|package| package.name.as_str())
                .filter(|name| {
                    forbidden_native_packages.contains(name)
                        || (name.starts_with("dreamvm-bif-") && *name != "dreamvm-core-bif")
                })
                .collect::<Vec<_>>();
            if !forbidden_found.is_empty() {
                return Err(format!(
                    "native-only {name} graph links BEAM engine packages: {forbidden_found:?}"
                ));
            }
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
            "native-processes",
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
            "native-processes",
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
                    let (name, _, _) = &examples_ref[index];
                    let rel = if name.contains('/') {
                        format!("{name}/Cargo.toml")
                    } else {
                        format!("examples/{name}/Cargo.toml")
                    };
                    let example_manifest = root_ref.workspace_root.join(rel);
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
                    // The LiveView parity harness's real HTTP/WebSocket differential needs
                    // an explicitly prepared Phoenix application (`just liveview-parity`).
                    // Compile its binary and test targets here without starting Phoenix.
                    if *name == "acceptance/liveview_parity" {
                        command.arg("--no-run");
                    }
                    let outcome = match command.output() {
                        Ok(output) if output.status.success() => Ok(()),
                        Ok(output) => Err(format!(
                            "{name} example failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
                            output.status.code().unwrap_or(-1),
                            String::from_utf8_lossy(&output.stdout),
                            String::from_utf8_lossy(&output.stderr),
                        )),
                        Err(error) => Err(format!("failed to check {name} example: {error}")),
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
