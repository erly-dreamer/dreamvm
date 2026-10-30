use super::*;
use std::fs::{FileTimes, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use dreamvm_ir::{PortableModuleAtomImage, lower};
use dreamvm_loader::parse_beam;
#[cfg(feature = "unsafe-jit")]
use dreamvm_native_code::AbiLayout;
use dreamvm_native_code::{
    ArtifactDimensions, ArtifactFunctionSymbol, ArtifactKeyDigest, ArtifactMaterialKind,
    ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, CpuProfile, Endianness, Fingerprint,
    ObjectFormat, RuntimeIdentity, TEXT_ARTIFACT_UNAVAILABLE_COSTS, TargetSpec,
};

fn test_bif(bif_table: &BifTable, name: &str) -> dreamvm_term::BifRef {
    bif_table
        .lookup("erlang", name, 2)
        .unwrap_or_else(|| panic!("erlang:{name}/2 must be registered"))
}

fn lit(value: i64) -> Box<ModuleValue> {
    Box::new(ModuleValue::Small(value))
}

fn nil_lit() -> Box<ModuleValue> {
    Box::new(ModuleValue::Nil)
}

fn atom_lit(image: &PortableModuleAtomImage, name: &str) -> Box<ModuleValue> {
    let atom = name.parse::<Atom>().expect("valid atom");
    Box::new(ModuleValue::Atom(
        image.locus_of(&atom).expect("test atom belongs to image"),
    ))
}

fn synthetic_module(
    module_name: &str,
    functions: Vec<(&str, u32, u32, Vec<Instruction>)>,
) -> DreamModule {
    let canonical_module = module_name.parse::<Atom>().expect("valid module atom");
    let canonical_functions = functions
        .iter()
        .map(|(name, _, _, _)| name.parse::<Atom>().expect("valid function atom"))
        .collect::<Vec<_>>();
    let atom_image = PortableModuleAtomImage::deduplicated(
        std::iter::once(canonical_module.clone()).chain(canonical_functions.iter().cloned()),
    )
    .expect("synthetic module atom image");
    let module = atom_image
        .locus_of(&canonical_module)
        .expect("module locus belongs to image");
    let mut lowered = Vec::new();
    let mut function_irs = Vec::new();
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    let mut info_label = 1u32;
    for ((_, arity, entry, body), canonical_function) in
        functions.into_iter().zip(canonical_functions)
    {
        let function = atom_image
            .locus_of(&canonical_function)
            .expect("function locus belongs to image");
        offsets.insert(Label(info_label), lowered.len());
        lowered.push(Instruction::Label { n: info_label });
        lowered.push(Instruction::FuncInfo {
            module,
            function,
            arity,
        });
        offsets.insert(Label(entry), lowered.len());
        lowered.push(Instruction::Label { n: entry });
        for instruction in body {
            if let Instruction::Label { n } = &instruction {
                offsets.insert(Label(*n), lowered.len());
            }
            lowered.push(instruction);
        }
        function_irs.push(FunctionIr {
            name: function,
            arity,
            entry: Label(entry),
        });
        info_label = info_label.max(entry).saturating_add(1);
    }
    DreamModule::with_defaults(atom_image, module, function_irs, lowered, offsets)
}

fn portable_function_named<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module FunctionIr {
    module
        .functions
        .iter()
        .find(|function| {
            function.arity == arity
                && module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == name)
        })
        .unwrap_or_else(|| panic!("missing {name}/{arity}"))
}

fn portable_atom_image<const N: usize>(
    names: [&str; N],
) -> (PortableModuleAtomImage, [ModuleAtomIndex; N]) {
    let atoms = names.map(|name| name.parse::<Atom>().expect("valid test atom"));
    let image =
        PortableModuleAtomImage::deduplicated(atoms.iter().cloned()).expect("test atom image");
    let loci = atoms.map(|atom| {
        image
            .locus_of(&atom)
            .expect("test atom belongs to its image")
    });
    (image, loci)
}

fn empty_test_module(module_name: &str) -> DreamModule {
    let (image, [module]) = portable_atom_image([module_name]);
    DreamModule::with_defaults(
        image,
        module,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    )
}

fn s3d_graph_module() -> DreamModule {
    let mut large_callee = (0..140)
        .map(|_| Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
        })
        .collect::<Vec<_>>();
    large_callee.push(Instruction::Return);
    synthetic_module(
        "artifact_s3d",
        vec![
            (
                "head",
                1,
                2,
                vec![
                    Instruction::Call {
                        arity: 1,
                        label: Label(4),
                    },
                    Instruction::Call {
                        arity: 1,
                        label: Label(4),
                    },
                    Instruction::Return,
                ],
            ),
            ("callee", 1, 4, large_callee),
        ],
    )
}

fn recursion_callout_module() -> DreamModule {
    synthetic_module(
        "artifact_recursion_callout",
        vec![
            (
                "loop",
                0,
                2,
                vec![
                    Instruction::Call {
                        arity: 0,
                        label: Label(4),
                    },
                    Instruction::Call {
                        arity: 0,
                        label: Label(2),
                    },
                    Instruction::Return,
                ],
            ),
            (
                "callout",
                0,
                4,
                vec![
                    Instruction::Move {
                        src: Operand::Register(Register::X(0)),
                        dst: Register::X(0),
                    },
                    Instruction::Return,
                ],
            ),
        ],
    )
}

fn recursion_with_yielding_callout_module() -> DreamModule {
    synthetic_module(
        "artifact_yielding_callout",
        vec![
            (
                "loop",
                0,
                2,
                vec![
                    Instruction::Call {
                        arity: 0,
                        label: Label(4),
                    },
                    Instruction::Call {
                        arity: 0,
                        label: Label(2),
                    },
                    Instruction::Return,
                ],
            ),
            (
                "yielding",
                0,
                4,
                vec![Instruction::CallOnly {
                    arity: 0,
                    label: Label(4),
                }],
            ),
        ],
    )
}

fn fused_pair_module() -> DreamModule {
    synthetic_module(
        "artifact_fused_pair",
        vec![
            (
                "left",
                0,
                2,
                vec![
                    Instruction::Call {
                        arity: 0,
                        label: Label(4),
                    },
                    Instruction::Return,
                ],
            ),
            (
                "right",
                0,
                4,
                vec![
                    Instruction::Call {
                        arity: 0,
                        label: Label(2),
                    },
                    Instruction::Return,
                ],
            ),
        ],
    )
}

fn tail_cycle_module(name: &str, entries: &[u32]) -> DreamModule {
    let function_names = ["member_a", "member_b", "member_c"];
    assert!(!entries.is_empty());
    assert!(entries.len() <= function_names.len());
    let functions = entries
        .iter()
        .enumerate()
        .map(|(index, &entry)| {
            let next = entries[(index + 1) % entries.len()];
            (
                function_names[index],
                1,
                entry,
                vec![Instruction::CallOnly {
                    arity: 1,
                    label: Label(next),
                }],
            )
        })
        .collect();
    synthetic_module(name, functions)
}

fn non_fused_non_tail_cycle_module() -> DreamModule {
    synthetic_module(
        "artifact_non_fused_non_tail",
        vec![
            (
                "left",
                0,
                2,
                vec![
                    Instruction::Call {
                        arity: 0,
                        label: Label(4),
                    },
                    Instruction::CallOnly {
                        arity: 0,
                        label: Label(4),
                    },
                ],
            ),
            (
                "right",
                0,
                4,
                vec![
                    Instruction::Call {
                        arity: 0,
                        label: Label(2),
                    },
                    Instruction::Return,
                ],
            ),
        ],
    )
}

fn persistent_test_key(source: dreamvm_ir::BeamSourceIdentity) -> PersistentArtifactKey {
    persistent_test_key_for_target(source, TargetSpec::baseline_x86_64_linux())
}

fn persistent_test_key_for_target(
    source: dreamvm_ir::BeamSourceIdentity,
    target: TargetSpec,
) -> PersistentArtifactKey {
    PersistentArtifactKey::try_new(
        source,
        ArtifactDimensions {
            product: NativeExecutionProduct::LegacyOwningAbi12,
            schemas: ArtifactSchemaVersions::new(1, 3, 1, 1, 2, 1, 1, 1),
            compiler: CompilerIdentity {
                backend: "cranelift".to_owned(),
                version: cranelift_object::VERSION.to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target,
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "test".to_owned(),
                runtime_profile: "test".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
                bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&BifTable::new())
                    .expect("test BIF inventory is dense"),
            },
        },
    )
    .expect("real fixture source must admit a persistent test key")
}

fn lowered_fixture_module(name: &str, bif_table: &BifTable) -> DreamModule {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .expect("committed fixture must parse");
    lower(&repr, bif_table).expect("committed fixture must lower")
}

fn raw_lattice_labels_for_fixture(instrs: &[Instruction]) -> BTreeSet<u32> {
    let mut function = Function::new();
    let mut builder_context = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut function, &mut builder_context);
    let label_blocks = instrs
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::Label { n } => Some(((0, *n), builder.create_block())),
            _ => None,
        })
        .collect();
    raw_lattice_branch_param_labels(instrs, &label_blocks, 0)
}

fn assert_repeated_exact_artifact(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    shape: &str,
) {
    let first = emit_artifact_module_product(plan, module, bif_table)
        .unwrap_or_else(|error| panic!("first {shape} artifact emission: {error}"));
    for iteration in 0..16 {
        let repeated = emit_artifact_module_product(plan, module, bif_table)
            .unwrap_or_else(|error| panic!("repeated {shape} artifact emission: {error}"));
        assert_eq!(first, repeated, "{shape} emission {iteration}");
    }
}

#[test]
fn generic_artifact_module_seam_preserves_existing_mixed_material_product() {
    use sha2::{Digest as _, Sha256};

    let digest = |bytes: &[u8]| Fingerprint::new(Sha256::digest(bytes).into());
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("jit_shared_callout_literals", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("mixed fixture must plan exactly");
    let plan = ArtifactConsumerPlan::from_plan(&graph).expect("mixed fixture must project exactly");
    let product = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("mixed fixture must emit exactly");

    // Pin the complete private graph and consumer projection, not only
    // their definition counts. The closed key now also carries explicit
    // Legacy product inputs in its Debug projection. A backend-seam
    // refactor must consume the same recipes, bindings, symbols, and
    // rejection inventory. ADR 0042
    // makes the exact BIF ABI part of the key, and the complete key digest
    // namespaces object symbols. A corrected BIF inventory therefore
    // changes the graph, object, and manifest pins while the structural
    // and material assertions below must remain stable.

    assert_eq!(product.object().len(), 6_440);

    let manifest = product.manifest().canonical_bytes();
    assert_eq!(manifest.len(), 1_109);
    // The complete key binds the sorted BIF ABI inventory supplied by this
    // test binary. Select only an existing pinned identity: feature names
    // alone do not determine which registrations the linker retains.
    let golden = PREPARED_BUILD_BASE_GOLDENS
        .iter()
        .find(|golden| golden.fixture == "jit_shared_callout_literals")
        .expect("mixed fixture golden");
    let scoped_inventory =
        golden.uses_scoped_inventory(&digest(&key.canonical_bytes()).to_string());
    let (expected_graph, expected_plan, expected_object, expected_manifest) = if scoped_inventory {
        (
            "2007e095f9a2fc9a25a5c14c8dbf09553122c2626d5e8225d6ff7c8c3feb497f",
            "ae7086e9c276fedf00b2d26824b7c75c58ab2244259b584246d2ec052176884b",
            "fd7b90c692ff3d95478867dc2e8ca39c0d6b84362df394baf12cbc7486e13f01",
            "d045ca38712641a15031da8727c32d0908c1fbd37160eb0021e4760e292f7709",
        )
    } else {
        (
            "fc74b8575ba2b097c43410455309648547b39eddfdf0fb2d4b7a115e46acf1b4",
            "02ecc057e7c0457d21c5ac4f5ab471f024941cd66f255bd3e616fe06b2dd3a21",
            "22eda42634f9288059e9d2bafeb62a7e9ff4235725624bf475dce4c20019cb38",
            "0219d6473a88c290e1fdada0d60bef242c1679610ec3b5924457c9b369813eae",
        )
    };
    let digest_mismatches = [
        (
            "graph",
            digest(format!("{graph:#?}").as_bytes()).to_string(),
            expected_graph,
        ),
        (
            "plan",
            digest(format!("{plan:#?}").as_bytes()).to_string(),
            expected_plan,
        ),
        (
            "object",
            digest(product.object()).to_string(),
            expected_object,
        ),
        ("manifest", digest(&manifest).to_string(), expected_manifest),
    ]
    .into_iter()
    .filter_map(|(label, actual, expected)| {
        (actual != expected).then(|| {
            format!("jit_shared_callout_literals {label}: actual={actual}, expected={expected}")
        })
    })
    .collect::<Vec<_>>();

    let materials = product
        .manifest()
        .definitions()
        .iter()
        .flat_map(|definition| {
            definition
                .materials()
                .iter()
                .enumerate()
                .map(move |(ordinal, material)| {
                    format!(
                        "{}:{:?}:{ordinal}:{:?}:{}:{}\n",
                        definition.identity().entry_label(),
                        definition.identity().role(),
                        material.kind(),
                        material.byte_len(),
                        material.sha256(),
                    )
                })
        })
        .collect::<String>();
    assert_eq!(
        materials,
        concat!(
            "2:Entry:0:LiteralEtf:26:",
            "b60561c8046f2ec9c53138fe1974a1cb199b5d9c5a51f8e3a1f3a88269729a08\n",
            "2:Entry:1:LiteralEtf:29:",
            "c0a0df843da533bc1fd33e61cd63b209278f92708d8ff2e0ab71bffa5fa5cdec\n",
            "2:Entry:2:LiteralEtf:27:",
            "db6d3c734add6932a6333ea6a3946a9169dcf24f346723715d4b0b6ad9ba7100\n",
            "2:Entry:3:OperandEncoding:48:",
            "8a63e339139f4b17cf0767326c81c3812427a69a4c29d0b828aff90af46ad845\n",
            "19:Entry:0:ModuleValueCoordinate:24:",
            "61fc3bed9e561b4963738961f9010198c980c5b6dc3beff44386a7c939e0f9c1\n",
            "19:Entry:1:LiteralEtf:26:",
            "1080bff4461228086b3a07fc852baff749b7984448ce46e6491137953e1135ee\n",
            "19:Entry:2:OperandEncoding:47:",
            "9dc63afc321ef7de205c849fa5628bbbd36cba11b6e05ec619152263de6cbe31\n",
            "19:Entry:3:LiteralEtf:27:",
            "56ee8f57ac1633ba2661ab96cb1c790c7d35b943e46f6503674a44688903a357\n",
        )
    );
    assert!(
        digest_mismatches.is_empty(),
        "mixed artifact digest mismatches:\n{}",
        digest_mismatches.join("\n")
    );
}

const AOT_DETERMINISM_CHILD_OUTPUT: &str = "DREAM_AOT_DETERMINISM_CHILD_OUTPUT";
const AOT_DETERMINISM_FIXTURE: &str = "DREAM_AOT_DETERMINISM_FIXTURE";
const AOT_DETERMINISM_REVERSE_ROOTS: &str = "DREAM_AOT_DETERMINISM_REVERSE_ROOTS";
const AOT_DETERMINISM_ALLOCATIONS: &str = "DREAM_AOT_DETERMINISM_ALLOCATIONS";
const AOT_DETERMINISM_WARM_EMITTER: &str = "DREAM_AOT_DETERMINISM_WARM_EMITTER";
const AOT_DETERMINISM_RUNTIME_PROFILE: &str = "DREAM_AOT_DETERMINISM_RUNTIME_PROFILE";

#[derive(Debug, PartialEq, Eq)]
struct DeterminismProduct {
    object: Vec<u8>,
    manifest: Vec<u8>,
    rejections: Vec<u8>,
}

fn read_determinism_product(directory: &Path) -> DeterminismProduct {
    DeterminismProduct {
        object: std::fs::read(directory.join("module.o")).expect("child object"),
        manifest: std::fs::read(directory.join("module.manifest")).expect("child manifest"),
        rejections: std::fs::read(directory.join("module.rejections"))
            .expect("child rejection provenance"),
    }
}

fn rejection_provenance_snapshot(plan: &ArtifactModulePlan) -> Vec<u8> {
    let mut snapshot = String::new();
    for (entry_label, rejection) in &plan.rejection_provenance {
        snapshot.push_str(&format!(
            "{entry_label}\t{:?}\t{:?}\t{:?}\t{:?}\t{:?}\n",
            rejection.phase(),
            rejection.reason(),
            rejection.detail(),
            rejection.source(),
            rejection.dependency_entry_label(),
        ));
    }
    snapshot.into_bytes()
}

fn run_determinism_child(
    fixture: &Path,
    output: &Path,
    cwd: &Path,
    reverse_roots: bool,
    allocations: usize,
    warm_emitter: bool,
    runtime_profile: &str,
) -> DeterminismProduct {
    let mut command = Command::new(std::env::current_exe().expect("current test executable"));
    command
        .arg("--exact")
        .arg("compiler::tests::aot_determinism_child")
        .arg("--nocapture")
        .current_dir(cwd)
        .env(AOT_DETERMINISM_CHILD_OUTPUT, output)
        .env(AOT_DETERMINISM_FIXTURE, fixture)
        .env(
            AOT_DETERMINISM_REVERSE_ROOTS,
            if reverse_roots { "1" } else { "0" },
        )
        .env(AOT_DETERMINISM_ALLOCATIONS, allocations.to_string())
        .env(
            AOT_DETERMINISM_WARM_EMITTER,
            if warm_emitter { "1" } else { "0" },
        )
        .env(AOT_DETERMINISM_RUNTIME_PROFILE, runtime_profile)
        .env_remove("DREAM_JIT_BUDGET")
        .env_remove("DREAM_JIT_FORCE_INLINE");
    if reverse_roots {
        command
            .env("DREAM_JIT_BUDGET", "1")
            .env("DREAM_JIT_FORCE_INLINE", "1");
    }
    let status = command.status().expect("determinism child must start");
    assert!(status.success(), "determinism child failed: {status}");
    read_determinism_product(output)
}

#[test]
fn aot_determinism_child() {
    let Some(output) = std::env::var_os(AOT_DETERMINISM_CHILD_OUTPUT) else {
        return;
    };
    let fixture =
        PathBuf::from(std::env::var_os(AOT_DETERMINISM_FIXTURE).expect("child fixture path"));
    let reverse_roots =
        std::env::var(AOT_DETERMINISM_REVERSE_ROOTS).expect("child root-order setting") == "1";
    let allocations = std::env::var(AOT_DETERMINISM_ALLOCATIONS)
        .expect("child allocation count")
        .parse::<usize>()
        .expect("allocation count");
    let warm_emitter =
        std::env::var(AOT_DETERMINISM_WARM_EMITTER).expect("child emitter state") == "1";
    let runtime_profile =
        std::env::var(AOT_DETERMINISM_RUNTIME_PROFILE).expect("child runtime profile");

    let retained_allocations = (0..allocations)
        .map(|index| {
            vec![u8::try_from(index % 251).expect("bounded allocation byte"); 17 + index % 4093]
                .into_boxed_slice()
        })
        .collect::<Vec<_>>();
    std::hint::black_box(&retained_allocations);

    let bif_table = BifTable::new();
    if warm_emitter {
        let warmup_module = lowered_fixture_module("arith", &bif_table);
        let warmup_key = persistent_test_key(warmup_module.metadata.source_identity);
        let warmup = emit_static_module_artifact(&warmup_module, &warmup_key, &bif_table)
            .expect("warm-up production emission")
            .expect("arith fixture must contain admitted definitions");
        warmup
            .manifest()
            .validate_object(warmup.object())
            .expect("warm-up product must validate");
    }

    let bytes = std::fs::read(fixture).expect("child fixture bytes");
    let repr = parse_beam(&bytes).expect("copied committed fixture must parse");
    let mut module = lower(&repr, &bif_table).expect("fixture must lower");
    if reverse_roots {
        module.functions.reverse();
    }
    let mut runtime = persistent_test_key(module.metadata.source_identity)
        .dimensions()
        .runtime
        .clone();
    runtime.runtime_profile = runtime_profile;
    let key = static_artifact_key(module.metadata.source_identity, runtime)
        .expect("real fixture must admit a production key");
    let plan = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("real fixture must produce a static plan");
    let product = emit_static_module_artifact(&module, &key, &bif_table)
        .expect("production emission")
        .expect("fixture must contain admitted definitions");
    product
        .manifest()
        .validate_object(product.object())
        .expect("child product must validate");

    let output = PathBuf::from(output);
    std::fs::create_dir_all(&output).expect("child output directory");
    std::fs::write(output.join("module.o"), product.object()).expect("child object output");
    std::fs::write(
        output.join("module.manifest"),
        product.manifest().canonical_bytes(),
    )
    .expect("child manifest output");
    std::fs::write(
        output.join("module.rejections"),
        rejection_provenance_snapshot(&plan),
    )
    .expect("child rejection provenance output");
}

#[test]
fn production_artifact_is_cross_process_environment_independent_and_key_sensitive() {
    let temp = tempfile::tempdir().expect("determinism temp directory");
    let first_root = temp.path().join("short");
    let second_root = temp
        .path()
        .join("a-deliberately-different-and-deeper")
        .join("fixture-root");
    std::fs::create_dir_all(&first_root).expect("first fixture root");
    std::fs::create_dir_all(&second_root).expect("second fixture root");
    let first_fixture = first_root.join("first-name.beam");
    let second_fixture = second_root.join("unrelated-name.bin");
    let fixture_bytes = dreamvm_test_fixtures::fixture_bytes("bin_match");
    std::fs::write(&first_fixture, fixture_bytes).expect("first fixture copy");
    std::fs::write(&second_fixture, fixture_bytes).expect("second fixture copy");
    OpenOptions::new()
        .write(true)
        .open(&first_fixture)
        .expect("first fixture file")
        .set_times(
            FileTimes::new()
                .set_accessed(UNIX_EPOCH + Duration::from_secs(11))
                .set_modified(UNIX_EPOCH + Duration::from_secs(13)),
        )
        .expect("first fixture timestamps");
    OpenOptions::new()
        .write(true)
        .open(&second_fixture)
        .expect("second fixture file")
        .set_times(
            FileTimes::new()
                .set_accessed(UNIX_EPOCH + Duration::from_secs(1_700_000_011))
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_013)),
        )
        .expect("second fixture timestamps");

    let first_output = temp.path().join("first-output");
    let second_output = temp.path().join("second-output");
    let first = run_determinism_child(
        &first_fixture,
        &first_output,
        &first_root,
        false,
        0,
        false,
        "determinism",
    );
    let second = run_determinism_child(
        &second_fixture,
        &second_output,
        &second_root,
        true,
        4096,
        true,
        "determinism",
    );
    assert_eq!(
        first, second,
        "paths, timestamps, root traversal, allocation pointers, \
             JIT policy environment, prior production emission, and fresh-process state \
             must not affect the production product"
    );

    let changed_key_output = temp.path().join("changed-key-output");
    let changed_key = run_determinism_child(
        &second_fixture,
        &changed_key_output,
        &second_root,
        true,
        8192,
        true,
        "determinism-changed",
    );
    assert_ne!(
        first.object, changed_key.object,
        "the exact persistent key must affect object identity"
    );
    assert_ne!(
        first.manifest, changed_key.manifest,
        "the exact persistent key must affect the canonical manifest"
    );
}

#[test]
fn otp_rejection_provenance_is_canonical_across_processes() {
    let temp = tempfile::tempdir().expect("rejection determinism temp directory");
    let first_root = temp.path().join("first");
    let second_root = temp.path().join("second");
    std::fs::create_dir_all(&first_root).expect("first fixture root");
    std::fs::create_dir_all(&second_root).expect("second fixture root");
    let first_fixture = first_root.join("maps.beam");
    let second_fixture = second_root.join("renamed-maps.bin");
    let fixture_bytes = dreamvm_test_fixtures::fixture_bytes("otp/maps");
    std::fs::write(&first_fixture, fixture_bytes).expect("first fixture copy");
    std::fs::write(&second_fixture, fixture_bytes).expect("second fixture copy");

    let first = run_determinism_child(
        &first_fixture,
        &first_root.join("output"),
        &first_root,
        false,
        0,
        false,
        "rejection-determinism",
    );
    let second = run_determinism_child(
        &second_fixture,
        &second_root.join("output"),
        &second_root,
        false,
        4096,
        true,
        "rejection-determinism",
    );

    assert_eq!(
        first.rejections, second.rejections,
        "fresh-process hash seeds and compiler state must not change typed rejection provenance"
    );
    let snapshot = String::from_utf8(first.rejections).expect("ASCII rejection snapshot");
    let maps_filtermap_rejection = snapshot.lines().find(|line| line.starts_with("95\t"));
    assert_eq!(
        maps_filtermap_rejection,
        Some("95\tAdmission\tUnsupportedOpcode\t\"CallFun2\"\tNone\tNone"),
        "the real maps corpus case must select the rejection from the lowest-label repeated callee"
    );
}

fn emit_test_artifact_graph(
    module: &DreamModule,
    roots: impl IntoIterator<Item = u32>,
    bif_table: &BifTable,
) -> (ArtifactConsumerPlan, StaticModuleArtifact) {
    let raw = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("committed fixture must parse")
        .source_identity;
    let key = persistent_test_key(raw);
    let graph = ArtifactModulePlan::from_roots(module, key.digest(), bif_table, roots);
    assert!(
        graph.rejected_entries.is_empty(),
        "constructed recipe graph must be fully admitted"
    );
    let plan = ArtifactConsumerPlan::from_plan(&graph).expect("test graph must project exactly");
    let product = emit_artifact_module_product_with_key(&plan, module, bif_table, &key)
        .expect("complete material-free recipe graph must produce an artifact");
    (plan, product)
}

#[test]
fn artifact_plan_retains_an_exact_matching_persistent_key() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("jit_callext_b", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);

    let plan = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("the exact raw module/key pair must plan");

    assert_eq!(
        plan.artifact_key,
        ArtifactPlanKey::Persistent(Box::new(key.clone()))
    );
    assert_eq!(plan.artifact_key.digest(), key.digest());
}

#[test]
fn artifact_plan_rejects_a_mismatched_raw_source_key() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("jit_callext_b", &bif_table);
    let foreign = parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
        .expect("foreign committed fixture must parse")
        .source_identity;
    let key = persistent_test_key(foreign);
    let dreamvm_ir::BeamSourceIdentity::RawBeam(module_source) = module.metadata.source_identity
    else {
        panic!("lowered fixture must retain raw source identity");
    };

    assert_eq!(
        ArtifactModulePlan::new(&module, &key, &bif_table),
        Err(ArtifactPlanError::SourceMismatch {
            module: module_source.into_bytes(),
            key: key.beam().into_bytes(),
        })
    );
}

#[test]
fn artifact_plan_rejects_a_synthetic_module_before_planning() {
    let bif_table = BifTable::new();
    let raw = parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_callext_b"))
        .expect("committed fixture must parse")
        .source_identity;
    let key = persistent_test_key(raw);

    assert_eq!(
        ArtifactModulePlan::new(&s3d_graph_module(), &key, &bif_table),
        Err(ArtifactPlanError::SyntheticSource)
    );
}

#[test]
fn artifact_plan_is_canonical_and_closes_s3d_contexts_once() {
    let module = s3d_graph_module();
    let artifact = ArtifactKeyDigest::new([0x42; 32]);
    let bif_table = BifTable::new();
    let forward = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4, 2]);
    let reverse = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [4, 2]);
    let complete = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4]);

    assert_eq!(forward, reverse);
    assert_eq!(forward, complete);
    assert!(complete.rejected_entries.is_empty());
    assert_eq!(complete.definitions.len(), 2);
    let head = NativeFunctionIdentity::new(2, NativeFunctionRole::Entry);
    let callee = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);
    assert_eq!(complete.definitions[&head].local_contexts, [callee]);
    assert!(complete.definitions[&head].catalog_entry);
    assert!(complete.definitions[&callee].catalog_entry);
    assert_eq!(
        complete.definitions[&head].recipe,
        ArtifactEmissionRecipe::Ordinary { entry_label: 2 }
    );
    assert_eq!(
        complete.definitions[&callee].recipe,
        ArtifactEmissionRecipe::Ordinary { entry_label: 4 }
    );
    assert!(complete.definitions.values().all(|definition| {
        definition.symbol
            == ArtifactFunctionSymbol::new(artifact, definition.identity).linker_name()
    }));
}

#[test]
fn artifact_consumer_projection_is_value_only_canonical_and_closed() {
    let module = fused_pair_module();
    let artifact = ArtifactKeyDigest::new([0x43; 32]);
    let bif_table = BifTable::new();
    let forward = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4]);
    let reverse = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [4, 2]);

    let forward =
        ArtifactConsumerPlan::from_plan(&forward).expect("closed plan must project exactly");
    let reverse =
        ArtifactConsumerPlan::from_plan(&reverse).expect("root order must not affect projection");
    assert_eq!(forward, reverse);
    assert_eq!(forward.artifact_key.digest(), artifact);

    let body = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedBody);
    assert_eq!(
        forward.definitions[&body].linkage,
        ArtifactConsumerLinkage::InternalBody
    );
    assert!(forward.definitions[&body].local_bindings.is_empty());
    for entry in [2, 4] {
        let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::FusedEntry);
        let definition = &forward.definitions[&identity];
        assert_eq!(definition.linkage, ArtifactConsumerLinkage::CatalogEntry);
        assert_eq!(
            definition.local_bindings,
            [ArtifactLocalBinding {
                ordinal: 0,
                target: body,
            }]
        );
        assert_eq!(
            definition.calling_convention,
            ArtifactCallConvention::Standard
        );
    }

    let mut malformed = ArtifactModulePlan::from_roots(
        &module,
        ArtifactKeyDigest::new([0x44; 32]),
        &bif_table,
        [2],
    );
    let entry = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedEntry);
    malformed
        .definitions
        .get_mut(&entry)
        .expect("fused entry")
        .identity = body;
    assert!(matches!(
        ArtifactConsumerPlan::from_plan(&malformed),
        Err(ArtifactConsumerError::DefinitionIdentityMismatch {
            key,
            definition,
        }) if key == entry && definition == body
    ));

    malformed
        .definitions
        .get_mut(&entry)
        .expect("fused entry")
        .identity = entry;
    malformed.definitions.remove(&body);
    assert!(matches!(
        ArtifactConsumerPlan::from_plan(&malformed),
        Err(ArtifactConsumerError::UnresolvedLocalBinding {
            definition,
            target,
        }) if definition == entry && target == body
    ));
}

#[derive(Debug, PartialEq, Eq)]
struct IndependentPreparedIdentityDimensions {
    definition_count: u64,
    local_binding_count: u64,
    recipe_member_count: u64,
    rejected_entry_count: u64,
    canonical_key_bytes: u64,
    identity_heap_payload_bytes: u64,
}

fn independent_fixture_u64(value: usize, dimension: &str) -> u64 {
    u64::try_from(value).unwrap_or_else(|_| panic!("{dimension} must fit u64 in the test fixture"))
}

fn independent_fixture_product(left: u64, right: u64, dimension: &str) -> u64 {
    left.checked_mul(right)
        .unwrap_or_else(|| panic!("{dimension} must not overflow in the test fixture"))
}

fn independent_fixture_sum(left: u64, right: u64, dimension: &str) -> u64 {
    left.checked_add(right)
        .unwrap_or_else(|| panic!("{dimension} must not overflow in the test fixture"))
}

fn independently_enumerated_identity_dimensions(
    identity: &PreparedTextArtifactIdentity,
) -> IndependentPreparedIdentityDimensions {
    let definition_count = independent_fixture_u64(identity.definitions.len(), "definition count");
    let rejected_entry_count =
        independent_fixture_u64(identity.rejected_entries.len(), "rejected entry count");
    let canonical_key_bytes =
        independent_fixture_u64(identity.canonical_key.len(), "canonical key bytes");

    // Boxed definition storage includes each inline value and its padding.
    // Nested String and Vec allocations are enumerated separately below.
    let mut identity_heap_payload_bytes = independent_fixture_sum(
        canonical_key_bytes,
        independent_fixture_product(
            definition_count,
            independent_fixture_u64(
                std::mem::size_of::<ArtifactConsumerDefinition>(),
                "definition width",
            ),
            "definition array bytes",
        ),
        "key and definition bytes",
    );
    identity_heap_payload_bytes = independent_fixture_sum(
        identity_heap_payload_bytes,
        independent_fixture_product(
            rejected_entry_count,
            independent_fixture_u64(std::mem::size_of::<u32>(), "rejected entry width"),
            "rejected entry bytes",
        ),
        "rejected inventory bytes",
    );

    let mut local_binding_count = 0_u64;
    let mut recipe_member_count = 0_u64;
    for definition in &identity.definitions {
        identity_heap_payload_bytes = independent_fixture_sum(
            identity_heap_payload_bytes,
            independent_fixture_u64(definition.symbol.capacity(), "symbol allocation bytes"),
            "symbol payload bytes",
        );

        let binding_len =
            independent_fixture_u64(definition.local_bindings.len(), "local binding count");
        local_binding_count =
            independent_fixture_sum(local_binding_count, binding_len, "local binding count");
        identity_heap_payload_bytes = independent_fixture_sum(
            identity_heap_payload_bytes,
            independent_fixture_product(
                independent_fixture_u64(
                    definition.local_bindings.capacity(),
                    "local binding allocation count",
                ),
                independent_fixture_u64(
                    std::mem::size_of::<ArtifactLocalBinding>(),
                    "local binding width",
                ),
                "local binding allocation bytes",
            ),
            "local binding payload bytes",
        );

        let recipe_members = match &definition.recipe {
            ArtifactEmissionRecipe::IntegerBody { members, .. }
            | ArtifactEmissionRecipe::RecursionBody { members, .. }
            | ArtifactEmissionRecipe::FusedCall { members, .. }
            | ArtifactEmissionRecipe::FusedSharedBody { members }
            | ArtifactEmissionRecipe::FusedTail { members, .. } => Some(members),
            #[cfg(feature = "scoped-transaction-jit")]
            ArtifactEmissionRecipe::TransactionEntry { .. }
            | ArtifactEmissionRecipe::TransactionBody { .. }
            | ArtifactEmissionRecipe::TransactionThunk { .. } => None,
            ArtifactEmissionRecipe::TermEntry { .. }
            | ArtifactEmissionRecipe::TermBody { .. }
            | ArtifactEmissionRecipe::TermThunk { .. }
            | ArtifactEmissionRecipe::IntegerEntryWrapper { .. }
            | ArtifactEmissionRecipe::Ordinary { .. }
            | ArtifactEmissionRecipe::ListFilterRemNeZero { .. }
            | ArtifactEmissionRecipe::TailEntryWrapper { .. }
            | ArtifactEmissionRecipe::FusedEntryWrapper { .. } => None,
        };
        let recipe_member_len =
            independent_fixture_u64(recipe_members.map_or(0, Vec::len), "recipe member count");
        recipe_member_count = independent_fixture_sum(
            recipe_member_count,
            recipe_member_len,
            "recipe member count",
        );
        identity_heap_payload_bytes = independent_fixture_sum(
            identity_heap_payload_bytes,
            independent_fixture_product(
                independent_fixture_u64(
                    recipe_members.map_or(0, Vec::capacity),
                    "recipe member allocation count",
                ),
                independent_fixture_u64(std::mem::size_of::<u32>(), "recipe member width"),
                "recipe member allocation bytes",
            ),
            "recipe member payload bytes",
        );
    }

    IndependentPreparedIdentityDimensions {
        definition_count,
        local_binding_count,
        recipe_member_count,
        rejected_entry_count,
        canonical_key_bytes,
        identity_heap_payload_bytes,
    }
}

struct BaseArtifactGolden {
    fixture: &'static str,
    key_bytes: usize,
    key_sha256: &'static str,
    scoped_key_sha256: &'static str,
    object_bytes: usize,
    object_sha256: &'static str,
    scoped_object_sha256: &'static str,
    manifest_bytes: usize,
    manifest_sha256: &'static str,
    scoped_manifest_sha256: &'static str,
    definition_descriptor_count: usize,
    definition_descriptor_sha256: &'static str,
    relocation_count: usize,
    relocation_sha256: &'static str,
    rejected_entries: &'static [u32],
}

impl BaseArtifactGolden {
    fn uses_scoped_inventory(&self, key_digest: &str) -> bool {
        if key_digest == self.key_sha256 {
            false
        } else if key_digest == self.scoped_key_sha256 {
            true
        } else {
            panic!("{} has unpinned artifact key {key_digest}", self.fixture);
        }
    }
}

// BifTable fingerprints this executable's actual sorted linker inventory,
// including unused rows and lookup metadata. Provider linkage and feature
// composition can change that inventory, so these pins require the
// canonical workspace composition. The keys retain LegacyOwningAbi12 and
// an empty runtime feature set; the default does not retag this fixture.
// ADR 0042 binds each artifact key to the exact BIF ABI, and canonical
// object symbols include that key digest. A BIF inventory correction must
// therefore refresh key, object, and manifest pins together. The default and
// scoped test compositions have different linked BIF ABI identities, so keep
// exact identity pins for both. Definition, relocation, rejection, and size
// pins remain common and independently prevent blessing a compiler-shape
// drift as if it were only an ABI identity change. The manifest assertion
// separately keeps the LegacyOwningAbi12 frame at its existing 272-byte
// layout while the BIF identity changes.
const PREPARED_BUILD_BASE_GOLDENS: &[BaseArtifactGolden] = &[
    BaseArtifactGolden {
        fixture: "arith",
        key_bytes: 328,
        key_sha256: "844da91c856fd46cd9ea4a397f884359f37a39902ebb0d065d30391d92f03ac0",
        scoped_key_sha256: "58edf803987730eced730ee913b2f1b151e4c6facb5cdec1e27b940518234984",
        object_bytes: 2_392,
        object_sha256: "4f772c4d9996132140790d171e084da55caf0b7c007aad92f1eba372509fec32",
        scoped_object_sha256: "c91b5b35dc22409cfe02f0fec99a77225b4232e1232bdea6f26baf839488bd2d",
        manifest_bytes: 668,
        manifest_sha256: "cb28ad5f7e986e1af64a1960cb8f408aa8c12a119f6ce96b9ee82dda1fe2ad47",
        scoped_manifest_sha256: "0bc906038fe465adc8adfb49d756f0ebd187c937e12a538a04461bc49af9b3e3",
        definition_descriptor_count: 5,
        definition_descriptor_sha256: "27f5b435e8a7b2eb40f9fb58cd5fdf4411679519e031c5ee1a9714cc887a6a58",
        relocation_count: 0,
        relocation_sha256: "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945",
        rejected_entries: &[12, 14],
    },
    // Two-argument tagged groups and checked Small multiplication change
    // the fused text and its section descriptors, while retaining the
    // original key, relocation closure and native-frame ABI.
    BaseArtifactGolden {
        fixture: "rec_mutual",
        key_bytes: 328,
        key_sha256: "d1bf22d724ac29ed700104323b405a4958b6918c169f1132b5b027d5bbfe49b2",
        scoped_key_sha256: "1e8f8a126c858c4bad1119e5e038d671b48fd1bf530a4ab8e1997e41f6f0203f",
        object_bytes: 23_832,
        object_sha256: "94ee55a8f200bf4bada35bc9c1be787bce00d747e5aeb8dfa27b766d0f1706c5",
        scoped_object_sha256: "8972ca6285f071f5f2b660001d47c843a6972a59494d67082a80ce1defd4405c",
        manifest_bytes: 1_611,
        manifest_sha256: "f78d2ca60996fb6516b1b6e3ed740ad64eed9378996c91ae53eec549e9b6ca9e",
        scoped_manifest_sha256: "2e7a044ac5415a80972c3a4ba2dde2d9369959e349567dd16c37c5b6549ed495",
        definition_descriptor_count: 19,
        definition_descriptor_sha256: "0ccf04ffe8e3d76f5e1c98450f4239dea40523e374d4782ca92f7ecad0f81ecd",
        relocation_count: 13,
        relocation_sha256: "549cdbce1e822a31b8651ddd96b62392bf7288823b71e7f6a6ce9656396ec4fe",
        rejected_entries: &[31, 40, 48, 50],
    },
    BaseArtifactGolden {
        fixture: "sieve",
        key_bytes: 328,
        key_sha256: "6235b53430086d7e2e1c56ee3a74ae760b7658153b47bfe15a8c62e407c7d9d0",
        scoped_key_sha256: "53740fc91182b770c522e86c31a3ec99c5e1d0fee13f6e085d35ace113f5604a",
        object_bytes: 2_040,
        object_sha256: "1c8051ceda39993c309c64877db9365dcb6dc535150f91d87a488c13d5a22483",
        scoped_object_sha256: "a2fcda372aaa545843a21b274357ad7ede51f8d975d9c5fdd5087e2f35a9c705",
        manifest_bytes: 599,
        manifest_sha256: "3388039181db1f7bc0020b8460da4e80090a33819be8eef191835138e9b25ea0",
        scoped_manifest_sha256: "6bcefa0c3adee7910e8c9aad43ff7df344c6d997b06c2c474527f4e8a8e33d09",
        definition_descriptor_count: 2,
        definition_descriptor_sha256: "147c4d98d9ec54809030e0de5a721d257cc7a45a5991311665ad9b22f8f697b7",
        relocation_count: 1,
        relocation_sha256: "273640413c48815304c936cc6f7762105abee9d1287f6644a7cece6e6c2cff17",
        rejected_entries: &[2, 8, 10],
    },
    BaseArtifactGolden {
        fixture: "jit_shared_callout_literals",
        key_bytes: 328,
        key_sha256: "70eb892b168d61aecad66cbc1a57f1faa3831bb0fcac0623e15010050d481c83",
        scoped_key_sha256: "a8f5d9c964d8c1faae2ab0934541cab90764233d21ef449bddd636071bf4477f",
        object_bytes: 6_440,
        object_sha256: "22eda42634f9288059e9d2bafeb62a7e9ff4235725624bf475dce4c20019cb38",
        scoped_object_sha256: "fd7b90c692ff3d95478867dc2e8ca39c0d6b84362df394baf12cbc7486e13f01",
        manifest_bytes: 1_109,
        manifest_sha256: "0219d6473a88c290e1fdada0d60bef242c1679610ec3b5924457c9b369813eae",
        scoped_manifest_sha256: "d045ca38712641a15031da8727c32d0908c1fbd37160eb0021e4760e292f7709",
        definition_descriptor_count: 5,
        definition_descriptor_sha256: "4d414cc522a383ea5b0e6b1b0280db24e84cd32682c304047996a5d95548cd06",
        relocation_count: 3,
        relocation_sha256: "942d224525a16e40b550ee8948433b460b438726e51865107a4f385b909d3662",
        rejected_entries: &[12, 15, 23, 25],
    },
];

#[test]
fn prepared_artifact_build_matches_independent_base_goldens() {
    use sha2::{Digest as _, Sha256};

    let digest = |bytes: &[u8]| Fingerprint::new(Sha256::digest(bytes).into());
    let bif_table = BifTable::new();
    let mut digest_mismatches = Vec::new();

    for golden in PREPARED_BUILD_BASE_GOLDENS {
        let module = lowered_fixture_module(golden.fixture, &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .unwrap_or_else(|error| panic!("{} graph: {error}", golden.fixture));
        let consumer = ArtifactConsumerPlan::from_plan(&graph)
            .unwrap_or_else(|error| panic!("{} consumer: {error}", golden.fixture));
        let prepared = PreparedTextArtifactBuild::try_new(consumer)
            .unwrap_or_else(|error| panic!("{} preparation: {error}", golden.fixture));
        let dimensions = independently_enumerated_identity_dimensions(&prepared.identity);

        assert_eq!(
            prepared.identity.canonical_key.as_ref(),
            key.canonical_bytes()
        );
        assert_eq!(
            prepared
                .identity
                .definitions
                .iter()
                .map(|definition| definition.identity)
                .collect::<Vec<_>>(),
            graph.definitions.keys().copied().collect::<Vec<_>>(),
            "{} closed definition identity",
            golden.fixture
        );
        assert_eq!(prepared.declarations.artifact_count, 1);
        assert_eq!(
            prepared.declarations.source_entry_count,
            u64::try_from(module.functions.len()).expect("fixture source entry count fits"),
            "{} source entry count",
            golden.fixture
        );
        assert_eq!(
            prepared.declarations.definition_count, dimensions.definition_count,
            "{} definition count",
            golden.fixture
        );
        assert_eq!(
            prepared.declarations.local_binding_count, dimensions.local_binding_count,
            "{} local binding count",
            golden.fixture
        );
        assert_eq!(
            prepared.declarations.recipe_count, dimensions.definition_count,
            "{} recipe count",
            golden.fixture
        );
        assert_eq!(
            prepared.declarations.recipe_member_count, dimensions.recipe_member_count,
            "{} recipe member count",
            golden.fixture
        );
        assert_eq!(
            prepared.declarations.rejected_entry_count, dimensions.rejected_entry_count,
            "{} rejected entry count",
            golden.fixture
        );
        assert_eq!(
            prepared.declarations.canonical_key_bytes,
            PreparedTextArtifactDeclaredBytes::Exact(dimensions.canonical_key_bytes),
            "{} canonical key bytes",
            golden.fixture
        );
        assert_eq!(
            prepared.declarations.identity_heap_payload_bytes,
            PreparedTextArtifactDeclaredBytes::Exact(dimensions.identity_heap_payload_bytes),
            "{} exact identity payload bytes",
            golden.fixture
        );
        assert_eq!(
            prepared.declarations.object_bytes,
            PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
        );
        assert_eq!(
            prepared.declarations.text_mapped_bytes,
            PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
        );
        assert_eq!(
            prepared.declarations.material_mapped_bytes,
            PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
        );
        assert_eq!(
            prepared.declarations.sealed_metadata_bytes,
            PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
        );
        assert_eq!(
            prepared.declarations.retained_requested_bytes,
            PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
        );
        assert_eq!(
            prepared.declarations.transient_build_bytes,
            PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
        );

        let product = emit_prepared_artifact_module_product(prepared, &module, &bif_table)
            .unwrap_or_else(|error| panic!("{} prepared emission: {error}", golden.fixture));
        let key_bytes = key.canonical_bytes();
        let manifest_bytes = product.manifest().canonical_bytes();
        let definition_descriptors = format!("{:#?}", product.manifest().definitions());
        let relocations = format!("{:#?}", product.manifest().relocations());
        let (key_sha256, object_sha256, manifest_sha256) =
            if golden.uses_scoped_inventory(&digest(&key_bytes).to_string()) {
                (
                    golden.scoped_key_sha256,
                    golden.scoped_object_sha256,
                    golden.scoped_manifest_sha256,
                )
            } else {
                (
                    golden.key_sha256,
                    golden.object_sha256,
                    golden.manifest_sha256,
                )
            };
        for (label, actual, expected) in [
            ("key", digest(&key_bytes).to_string(), key_sha256),
            (
                "object",
                digest(product.object()).to_string(),
                object_sha256,
            ),
            (
                "manifest",
                digest(&manifest_bytes).to_string(),
                manifest_sha256,
            ),
            (
                "definition descriptors",
                digest(definition_descriptors.as_bytes()).to_string(),
                golden.definition_descriptor_sha256,
            ),
            (
                "relocations",
                digest(relocations.as_bytes()).to_string(),
                golden.relocation_sha256,
            ),
        ] {
            if actual != expected {
                digest_mismatches.push(format!(
                    "{} {label}: actual={actual}, expected={expected}",
                    golden.fixture
                ));
            }
        }

        assert_eq!(
            product.manifest().abi().native_frame().minimum_layout,
            AbiLayout::new(272, 8),
            "{} legacy native-frame ABI",
            golden.fixture
        );

        assert_eq!(key_bytes.len(), golden.key_bytes, "{} key", golden.fixture);

        assert_eq!(
            product.object().len(),
            golden.object_bytes,
            "{} object",
            golden.fixture
        );

        assert_eq!(
            manifest_bytes.len(),
            golden.manifest_bytes,
            "{} manifest",
            golden.fixture
        );

        assert_eq!(
            product.manifest().definitions().len(),
            golden.definition_descriptor_count,
            "{} definition descriptors",
            golden.fixture
        );

        assert_eq!(
            product.manifest().relocations().len(),
            golden.relocation_count,
            "{} relocations",
            golden.fixture
        );

        assert_eq!(
            product.manifest().rejected_entries(),
            golden.rejected_entries,
            "{} rejected entries",
            golden.fixture
        );
    }
    assert!(
        digest_mismatches.is_empty(),
        "artifact digest mismatches:\n{}",
        digest_mismatches.join("\n")
    );
}

fn assert_object_reservation_error_observation(
    error: ArtifactObjectError,
    expected: TextArtifactObjectReservationObservation,
) {
    match (&error, expected.terminal) {
        (
            ArtifactObjectError::DiagnosticObjectLimit { observation },
            TextArtifactObjectReservationTerminal::RejectedByLimit,
        )
        | (
            ArtifactObjectError::DiagnosticObjectAllocation { observation },
            TextArtifactObjectReservationTerminal::AllocationFailed,
        ) => assert_eq!(*observation, expected),
        (
            ArtifactObjectError::DiagnosticObjectProtocol {
                detail,
                observation,
            },
            TextArtifactObjectReservationTerminal::ProtocolViolation,
        ) => {
            assert_eq!(*detail, "object writer violated its exact reservation");
            assert_eq!(*observation, expected);
        }
        (actual, terminal) => {
            panic!("unexpected reservation error {actual:?} for {terminal:?}")
        }
    }
    assert_eq!(
        budget_object_failure_observation(&error),
        (
            TextArtifactBudgetFailureStage::ObjectOutputReservation,
            Some(expected),
        )
    );
}

#[test]
fn bounded_object_buffer_reports_pre_reservation_mutations_exactly() {
    let expected = TextArtifactObjectReservationObservation {
        exact_serialized_bytes: None,
        diagnostic_limit_bytes: Some(64),
        allocation_attempted_before_exact_size: true,
        allocation_attempted_after_exact_size: false,
        terminal: TextArtifactObjectReservationTerminal::ProtocolViolation,
    };

    let mut resized = BoundedObjectBuffer::new(Some(64));
    object::write::WritableBuffer::resize(&mut resized, 1);
    assert_eq!(
        object::write::WritableBuffer::reserve(&mut resized, 8),
        Err(())
    );
    assert_object_reservation_error_observation(
        resized.finish(Ok(())).expect_err("resize before reserve"),
        expected,
    );

    let mut written = BoundedObjectBuffer::new(Some(64));
    object::write::WritableBuffer::write_bytes(&mut written, &[1]);
    assert_eq!(
        object::write::WritableBuffer::reserve(&mut written, 8),
        Err(())
    );
    assert_object_reservation_error_observation(
        written.finish(Ok(())).expect_err("write before reserve"),
        expected,
    );
}

#[test]
fn bounded_object_buffer_repeated_reserve_preserves_first_exact_size() {
    for repeated_size in [8, 9] {
        let mut buffer = BoundedObjectBuffer::new(Some(64));
        assert_eq!(
            object::write::WritableBuffer::reserve(&mut buffer, 8),
            Ok(())
        );
        assert_eq!(
            object::write::WritableBuffer::reserve(&mut buffer, repeated_size),
            Err(())
        );

        object::write::WritableBuffer::resize(&mut buffer, 8);
        object::write::WritableBuffer::write_bytes(&mut buffer, &[1]);
        assert_eq!(
            object::write::WritableBuffer::reserve(&mut buffer, 4),
            Err(())
        );
        assert_object_reservation_error_observation(
            buffer.finish(Ok(())).expect_err("repeated reserve"),
            TextArtifactObjectReservationObservation {
                exact_serialized_bytes: Some(8),
                diagnostic_limit_bytes: Some(64),
                allocation_attempted_before_exact_size: false,
                allocation_attempted_after_exact_size: true,
                terminal: TextArtifactObjectReservationTerminal::ProtocolViolation,
            },
        );
    }
}

#[test]
fn bounded_object_buffer_rejection_terminals_are_sticky_and_complete() {
    let limit_observation = TextArtifactObjectReservationObservation {
        exact_serialized_bytes: Some(8),
        diagnostic_limit_bytes: Some(7),
        allocation_attempted_before_exact_size: false,
        allocation_attempted_after_exact_size: false,
        terminal: TextArtifactObjectReservationTerminal::RejectedByLimit,
    };
    let mut limited = BoundedObjectBuffer::new(Some(7));
    assert_eq!(
        object::write::WritableBuffer::reserve(&mut limited, 8),
        Err(())
    );
    object::write::WritableBuffer::resize(&mut limited, 8);
    object::write::WritableBuffer::write_bytes(&mut limited, &[1]);
    assert_eq!(
        object::write::WritableBuffer::reserve(&mut limited, 4),
        Err(())
    );
    assert_object_reservation_error_observation(
        limited.finish(Ok(())).expect_err("sticky limit rejection"),
        limit_observation,
    );

    let allocation_observation = TextArtifactObjectReservationObservation {
        exact_serialized_bytes: Some(8),
        diagnostic_limit_bytes: Some(16),
        allocation_attempted_before_exact_size: false,
        allocation_attempted_after_exact_size: true,
        terminal: TextArtifactObjectReservationTerminal::AllocationFailed,
    };
    let mut allocation_failed = BoundedObjectBuffer {
        max_bytes: Some(16),
        bytes: Vec::new(),
        exact_size: Some(8),
        allocation_attempted_before_exact_size: false,
        allocation_attempted_after_exact_size: true,
        terminal: BoundedObjectBufferTerminal::AllocationFailed,
    };
    object::write::WritableBuffer::resize(&mut allocation_failed, 8);
    object::write::WritableBuffer::write_bytes(&mut allocation_failed, &[1]);
    assert_eq!(
        object::write::WritableBuffer::reserve(&mut allocation_failed, 4),
        Err(())
    );
    assert_object_reservation_error_observation(
        allocation_failed
            .finish(Ok(()))
            .expect_err("sticky allocation failure"),
        allocation_observation,
    );
}

#[derive(Clone, Copy)]
struct TextArtifactMapBudgetGolden {
    content_bytes: u64,
    logical_bytes: u64,
    mapped_bytes: u64,
    internal_padding_bytes: u64,
    tail_padding_bytes: u64,
    section_count: u32,
}

#[derive(Clone, Copy)]
struct TextArtifactBudgetGolden {
    fixture: &'static str,
    source_entry_count: u64,
    definition_count: u64,
    rejected_entry_count: u64,
    local_binding_count: u64,
    recipe_member_count: u64,
    identity_heap_payload_bytes: u64,
    object_bytes: u64,
    text: TextArtifactMapBudgetGolden,
    material: Option<TextArtifactMapBudgetGolden>,
    canonical_descriptor_bytes: u64,
    section_inventory_bytes: u64,
    definition_inventory_bytes: u64,
    material_inventory_bytes: u64,
    relocation_inventory_bytes: u64,
    retained_schema_bytes: u64,
    retained_heap_bytes: u64,
    retained_requested_bytes: u64,
    material_payload_bytes: u64,
    relocation_field_bytes: u64,
    p1_build_scratch_peak_bytes: u64,
    p2_seal_scratch_peak_bytes: u64,
    transient_peak_bytes: u64,
}

const TEXT_ARTIFACT_BUDGET_GOLDENS: &[TextArtifactBudgetGolden] = &[
    TextArtifactBudgetGolden {
        fixture: "arith",
        source_entry_count: 7,
        definition_count: 5,
        rejected_entry_count: 2,
        local_binding_count: 0,
        recipe_member_count: 0,
        identity_heap_payload_bytes: 1_281,
        object_bytes: 2_392,
        text: TextArtifactMapBudgetGolden {
            content_bytes: 910,
            logical_bytes: 910,
            mapped_bytes: 4_096,
            internal_padding_bytes: 0,
            tail_padding_bytes: 3_186,
            section_count: 5,
        },
        material: None,
        canonical_descriptor_bytes: 668,
        section_inventory_bytes: 240,
        definition_inventory_bytes: 240,
        material_inventory_bytes: 0,
        relocation_inventory_bytes: 0,
        retained_schema_bytes: 1_000,
        retained_heap_bytes: 2_172,
        retained_requested_bytes: 6_268,
        material_payload_bytes: 0,
        relocation_field_bytes: 0,
        p1_build_scratch_peak_bytes: 1_336,
        p2_seal_scratch_peak_bytes: 1_536,
        transient_peak_bytes: 3_728,
    },
    TextArtifactBudgetGolden {
        fixture: "rec_mutual",
        source_entry_count: 17,
        definition_count: 19,
        rejected_entry_count: 4,
        local_binding_count: 13,
        recipe_member_count: 13,
        identity_heap_payload_bytes: 4_143,
        object_bytes: 23_832,
        text: TextArtifactMapBudgetGolden {
            content_bytes: 18_648,
            logical_bytes: 18_648,
            mapped_bytes: 20_480,
            internal_padding_bytes: 0,
            tail_padding_bytes: 1_832,
            section_count: 19,
        },
        material: None,
        canonical_descriptor_bytes: 1_611,
        section_inventory_bytes: 912,
        definition_inventory_bytes: 912,
        material_inventory_bytes: 0,
        relocation_inventory_bytes: 1_040,
        retained_schema_bytes: 3_384,
        retained_heap_bytes: 5_499,
        retained_requested_bytes: 25_979,
        material_payload_bytes: 0,
        relocation_field_bytes: 52,
        p1_build_scratch_peak_bytes: 5_550,
        p2_seal_scratch_peak_bytes: 3_704,
        transient_peak_bytes: 29_382,
    },
    TextArtifactBudgetGolden {
        fixture: "sieve",
        source_entry_count: 5,
        definition_count: 2,
        rejected_entry_count: 3,
        local_binding_count: 1,
        recipe_member_count: 1,
        identity_heap_payload_bytes: 734,
        object_bytes: 2_040,
        text: TextArtifactMapBudgetGolden {
            content_bytes: 1_008,
            logical_bytes: 1_008,
            mapped_bytes: 4_096,
            internal_padding_bytes: 0,
            tail_padding_bytes: 3_088,
            section_count: 2,
        },
        material: None,
        canonical_descriptor_bytes: 599,
        section_inventory_bytes: 96,
        definition_inventory_bytes: 96,
        material_inventory_bytes: 0,
        relocation_inventory_bytes: 80,
        retained_schema_bytes: 792,
        retained_heap_bytes: 1_895,
        retained_requested_bytes: 5_991,
        material_payload_bytes: 0,
        relocation_field_bytes: 4,
        p1_build_scratch_peak_bytes: 804,
        p2_seal_scratch_peak_bytes: 1_344,
        transient_peak_bytes: 2_844,
    },
    TextArtifactBudgetGolden {
        fixture: "jit_shared_callout_literals",
        source_entry_count: 9,
        definition_count: 5,
        rejected_entry_count: 4,
        local_binding_count: 3,
        recipe_member_count: 2,
        identity_heap_payload_bytes: 1_333,
        object_bytes: 6_440,
        text: TextArtifactMapBudgetGolden {
            content_bytes: 3_294,
            logical_bytes: 3_296,
            mapped_bytes: 4_096,
            internal_padding_bytes: 2,
            tail_padding_bytes: 800,
            section_count: 5,
        },
        material: Some(TextArtifactMapBudgetGolden {
            content_bytes: 254,
            logical_bytes: 254,
            mapped_bytes: 4_096,
            internal_padding_bytes: 0,
            tail_padding_bytes: 3_842,
            section_count: 1,
        }),
        canonical_descriptor_bytes: 1_109,
        section_inventory_bytes: 288,
        definition_inventory_bytes: 240,
        material_inventory_bytes: 320,
        relocation_inventory_bytes: 240,
        retained_schema_bytes: 1_608,
        retained_heap_bytes: 3_221,
        retained_requested_bytes: 11_413,
        material_payload_bytes: 254,
        relocation_field_bytes: 12,
        p1_build_scratch_peak_bytes: 3_064,
        p2_seal_scratch_peak_bytes: 2_440,
        transient_peak_bytes: 9_504,
    },
];

fn assert_budget_map(
    actual: crate::text_artifact_observation::TextArtifactMapBudgetObservation,
    expected: TextArtifactMapBudgetGolden,
    fixture: &str,
) {
    assert_eq!(actual.content_bytes, expected.content_bytes, "{fixture}");
    assert_eq!(actual.logical_bytes, expected.logical_bytes, "{fixture}");
    assert_eq!(actual.mapped_bytes, expected.mapped_bytes, "{fixture}");
    assert_eq!(
        actual.internal_padding_bytes, expected.internal_padding_bytes,
        "{fixture}"
    );
    assert_eq!(
        actual.tail_padding_bytes, expected.tail_padding_bytes,
        "{fixture}"
    );
    assert_eq!(actual.section_count, expected.section_count, "{fixture}");
}

#[test]
#[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
fn text_artifact_budget_observation_matches_exact_goldens_and_conserves_drop() {
    use crate::text_artifact_observation::TextArtifactAccountingObservation;

    let unavailable = TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection;
    // The scoped test composition carries its optional term commitment in
    // every TextArtifact owner, including legacy artifacts where it is None.
    // Keep the measured owner cost explicit instead of deriving the expected
    // value from the same type whose size the ledger reports.
    let concrete_owner_bytes = if cfg!(feature = "scoped-term-control-jit") {
        240
    } else {
        176
    };
    let scoped_owner_extra_bytes = concrete_owner_bytes - 176;
    let bif_table = BifTable::new();
    for golden in TEXT_ARTIFACT_BUDGET_GOLDENS {
        let module = lowered_fixture_module(golden.fixture, &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let observation = observe_text_artifact_budget(&module, &key, &bif_table, None);
        let repeated = observe_text_artifact_budget(&module, &key, &bif_table, None);
        assert_eq!(observation, repeated, "{} determinism", golden.fixture);
        assert_eq!(
            observation.artifact,
            key.digest(),
            "{} identity",
            golden.fixture
        );
        assert_eq!(observation.terminal, TextArtifactBudgetTerminal::Completed);
        assert_eq!(observation.source_entry_count, golden.source_entry_count);

        let declarations = observation.declarations.expect("completed declarations");
        assert_eq!(declarations.artifact_count, 1);
        assert_eq!(declarations.source_entry_count, golden.source_entry_count);
        assert_eq!(
            declarations.admitted_source_entry_count,
            golden.source_entry_count - golden.rejected_entry_count
        );
        assert_eq!(declarations.definition_count, golden.definition_count);
        assert_eq!(
            declarations.rejected_entry_count,
            golden.rejected_entry_count
        );
        assert_eq!(declarations.local_binding_count, golden.local_binding_count);
        assert_eq!(declarations.recipe_count, golden.definition_count);
        assert_eq!(declarations.recipe_member_count, golden.recipe_member_count);
        assert_eq!(
            declarations.canonical_key_bytes,
            TextArtifactBudgetDeclaredBytes::Exact(328)
        );
        assert_eq!(
            declarations.identity_heap_payload_bytes,
            TextArtifactBudgetDeclaredBytes::Exact(golden.identity_heap_payload_bytes)
        );
        assert_eq!(declarations.object_bytes, unavailable);
        assert_eq!(declarations.text_mapped_bytes, unavailable);
        assert_eq!(declarations.material_mapped_bytes, unavailable);
        assert_eq!(declarations.sealed_metadata_bytes, unavailable);
        assert_eq!(declarations.retained_requested_bytes, unavailable);
        assert_eq!(declarations.transient_build_bytes, unavailable);

        assert_eq!(
            observation.object_reservation,
            Some(TextArtifactObjectReservationObservation {
                exact_serialized_bytes: Some(golden.object_bytes),
                diagnostic_limit_bytes: None,
                allocation_attempted_before_exact_size: false,
                allocation_attempted_after_exact_size: true,
                terminal: TextArtifactObjectReservationTerminal::Accepted,
            })
        );
        let actuals = observation.actuals.expect("completed actuals");
        assert_eq!(actuals.object_bytes, golden.object_bytes);
        assert_eq!(actuals.definition_count, golden.definition_count);
        assert_eq!(actuals.material_count == 0, golden.material.is_none());
        assert_eq!(actuals.relocation_count, golden.relocation_field_bytes / 4);
        assert_budget_map(actuals.text, golden.text, golden.fixture);
        assert_eq!(
            actuals.material.is_some(),
            golden.material.is_some(),
            "{} budget",
            golden.fixture
        );
        if let (Some(actual), Some(expected)) = (actuals.material, golden.material) {
            assert_budget_map(actual, expected, golden.fixture);
        }
        let expected_logical = golden.text.logical_bytes
            + golden.material.map_or(0, |material| material.logical_bytes);
        let expected_mapped =
            golden.text.mapped_bytes + golden.material.map_or(0, |material| material.mapped_bytes);
        let expected_content = golden.text.content_bytes
            + golden.material.map_or(0, |material| material.content_bytes);
        assert_eq!(
            actuals.logical_bytes, expected_logical,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.mapped_bytes, expected_mapped,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.padding_bytes,
            expected_mapped - expected_content,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.canonical_descriptor_bytes, golden.canonical_descriptor_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.canonical_key_bytes, 328,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.section_inventory_bytes, golden.section_inventory_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.definition_inventory_bytes, golden.definition_inventory_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.material_inventory_bytes, golden.material_inventory_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.relocation_inventory_bytes, golden.relocation_inventory_bytes,
            "{} budget",
            golden.fixture
        );
        // The closed product enum now has a discriminant. Its descriptor
        // field adds eight aligned bytes to the original schema owner.
        assert_eq!(
            actuals.metadata.schema_owner_bytes, 520,
            "{} budget",
            golden.fixture
        );
        // The selected machine-child commitment is retained in every artifact.
        // The scoped composition adds its optional term commitment to the
        // physical owner, even when the legacy product stores None.
        assert_eq!(
            actuals.metadata.concrete_owner_bytes, concrete_owner_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.retained_schema_bytes, golden.retained_schema_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.retained_heap_bytes,
            golden.retained_heap_bytes + scoped_owner_extra_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.source_map_bytes, 0,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.metadata.platform_unwind_bytes, 0,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.retained_requested_bytes,
            golden.retained_requested_bytes + scoped_owner_extra_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.material_payload_bytes, golden.material_payload_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.relocation_field_bytes, golden.relocation_field_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.p1_build_scratch_peak_bytes, golden.p1_build_scratch_peak_bytes,
            "{} budget",
            golden.fixture
        );
        // The manifest owns its key, including the closed product-input
        // enum and selected product discriminant. Their aligned owner
        // growth adds 80 bytes to the exact P2 scratch inventory.
        assert_eq!(
            actuals.p2_seal_scratch_peak_bytes, golden.p2_seal_scratch_peak_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.transient_peak_bytes, golden.transient_peak_bytes,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            actuals.unavailable_costs, TEXT_ARTIFACT_UNAVAILABLE_COSTS,
            "{} budget",
            golden.fixture
        );
        assert_eq!(
            observation.slack,
            Some(TextArtifactBudgetSlack {
                object_bytes: unavailable,
                text_mapped_bytes: unavailable,
                material_mapped_bytes: unavailable,
                sealed_metadata_bytes: unavailable,
                retained_requested_bytes: unavailable,
                transient_build_bytes: unavailable,
            }),
            "{} budget",
            golden.fixture
        );

        let map_count = if golden.material.is_some() { 2 } else { 1 };
        let relocation_writes = golden.relocation_field_bytes / 4;
        let while_live = TextArtifactAccountingObservation {
            load_attempts: 1,
            build_failures: 0,
            successful_loads: 1,
            drafts_constructed: 1,
            object_bytes_received: golden.object_bytes,
            object_bytes_retired: golden.object_bytes,
            scratch_owners_received: 2,
            scratch_owners_retired: 2,
            maps_created: map_count,
            mapped_bytes_created: expected_mapped,
            relocation_writes,
            final_owner_drops: 0,
            proven_map_drop_completions: 0,
            proven_mapped_bytes_retired: 0,
            unconfirmed_map_reclaims: 0,
            unconfirmed_mapped_bytes: 0,
            contained_dependency_unwinds: 0,
            saturated: false,
        };
        let after_drop = TextArtifactAccountingObservation {
            final_owner_drops: 1,
            proven_map_drop_completions: map_count,
            proven_mapped_bytes_retired: expected_mapped,
            ..while_live
        };
        assert_eq!(observation.accounting_while_live, Some(while_live));
        assert_eq!(observation.accounting_after_drop, Some(after_drop));
        assert!(while_live.load_terminals_conserve());
        assert!(while_live.final_owner_terminals_conserve(1));
        assert!(while_live.map_terminals_conserve(map_count, expected_mapped));
        assert!(after_drop.load_terminals_conserve());
        assert!(after_drop.final_owner_terminals_conserve(0));
        assert!(after_drop.map_terminals_conserve(0, 0));
    }
}

#[test]
fn text_artifact_budget_observation_reports_no_definition_terminal() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("d1c_stub", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);

    let observation = observe_text_artifact_budget(&module, &key, &bif_table, None);

    assert_eq!(observation.artifact, key.digest());
    assert_eq!(observation.source_entry_count, 3);
    assert_eq!(
        observation.terminal,
        TextArtifactBudgetTerminal::NoDefinitions {
            rejected_entry_count: 3,
        }
    );
    assert_eq!(observation.declarations, None);
    assert_eq!(observation.object_reservation, None);
    assert_eq!(observation.actuals, None);
    assert_eq!(observation.accounting_while_live, None);
    assert_eq!(observation.accounting_after_drop, None);
}

#[test]
#[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
fn text_artifact_budget_object_limit_rejects_before_output_allocation() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("arith", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);

    let rejected = observe_text_artifact_budget(&module, &key, &bif_table, Some(2_391));
    assert!(matches!(
        rejected.terminal,
        TextArtifactBudgetTerminal::Rejected(ref failure)
            if failure.stage == TextArtifactBudgetFailureStage::ObjectOutputReservation
    ));
    assert_eq!(
        rejected.object_reservation,
        Some(TextArtifactObjectReservationObservation {
            exact_serialized_bytes: Some(2_392),
            diagnostic_limit_bytes: Some(2_391),
            allocation_attempted_before_exact_size: false,
            allocation_attempted_after_exact_size: false,
            terminal: TextArtifactObjectReservationTerminal::RejectedByLimit,
        })
    );
    assert!(rejected.declarations.is_some());
    assert_eq!(rejected.actuals, None);
    assert_eq!(rejected.accounting_after_drop, None);

    let accepted = observe_text_artifact_budget(&module, &key, &bif_table, Some(2_392));
    assert_eq!(accepted.terminal, TextArtifactBudgetTerminal::Completed);
    assert_eq!(
        accepted
            .object_reservation
            .expect("exact-limit reservation")
            .terminal,
        TextArtifactObjectReservationTerminal::Accepted
    );
}

#[test]
fn text_artifact_budget_p1_rejection_is_typed_and_conserves() {
    use crate::text_artifact_observation::TextArtifactAccountingObservation;

    let bif_table = BifTable::new();
    let module = lowered_fixture_module("arith", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let mut artifact = emit_static_module_artifact(&module, &key, &bif_table)
        .expect("arithmetic artifact emits")
        .expect("arithmetic artifact has definitions");
    let last = artifact.object.len() - 1;
    artifact.object[last] ^= 1;

    let observation = crate::safe_artifact_loader::observe_static_module_artifact_budget(artifact);

    assert!(matches!(
        observation.failure,
        Some(ref failure) if failure.stage == TextArtifactBudgetFailureStage::P1Load
    ));
    assert!(matches!(
        observation.failure_witness,
        Some(
            crate::text_artifact_observation::TextArtifactBudgetFailureWitness::P1Load(
                crate::text_artifact_observation::TextArtifactP1FailureWitness {
                    object_bytes: 2_392,
                    text: None,
                    material: None,
                    applied_relocation_count: 0,
                }
            )
        )
    ));
    assert_eq!(observation.actuals, None);
    assert_eq!(observation.accounting_while_live, None);
    let after_drop = TextArtifactAccountingObservation {
        load_attempts: 1,
        build_failures: 1,
        successful_loads: 0,
        drafts_constructed: 0,
        object_bytes_received: 2_392,
        object_bytes_retired: 2_392,
        scratch_owners_received: 1,
        scratch_owners_retired: 1,
        ..TextArtifactAccountingObservation::default()
    };
    assert_eq!(observation.accounting_after_drop, after_drop);
    assert!(after_drop.load_terminals_conserve());
    assert!(after_drop.final_owner_terminals_conserve(0));
    assert!(after_drop.map_terminals_conserve(0, 0));
}

fn prepared_fixture_build(fixture: &str, bif_table: &BifTable) -> PreparedTextArtifactBuild {
    let module = lowered_fixture_module(fixture, bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, bif_table)
        .unwrap_or_else(|error| panic!("{fixture} graph: {error}"));
    let consumer = ArtifactConsumerPlan::from_plan(&graph)
        .unwrap_or_else(|error| panic!("{fixture} consumer: {error}"));
    PreparedTextArtifactBuild::try_new(consumer)
        .unwrap_or_else(|error| panic!("{fixture} preparation: {error}"))
}

fn assert_prepared_rejection_before_consumer_handoff(
    case: &str,
    prepared: PreparedTextArtifactBuild,
    expected: PreparedTextArtifactBuildError,
) {
    let mut consumer_handoffs = 0_u32;
    let result = prepared.into_persistent_consumer().inspect(|_consumer| {
        consumer_handoffs += 1;
    });
    let error = result.unwrap_err();
    assert_eq!(error, expected, "{case}");
    assert_eq!(
        consumer_handoffs, 0,
        "{case} must reject before any emitter can receive a partial consumer"
    );
}

#[test]
fn prepared_artifact_build_rejects_every_corrupted_handoff_before_emission() {
    let bif_table = BifTable::new();

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    prepared.identity.canonical_key[0] ^= 1;
    assert_prepared_rejection_before_consumer_handoff(
        "persistent key",
        prepared,
        PreparedTextArtifactBuildError::PersistentIdentityMismatch,
    );

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    prepared
        .consumer
        .definitions
        .values_mut()
        .next()
        .expect("fixture definition")
        .symbol
        .push('x');
    assert_prepared_rejection_before_consumer_handoff(
        "symbol",
        prepared,
        PreparedTextArtifactBuildError::ConsumerClosureMismatch,
    );

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    let definition = prepared
        .consumer
        .definitions
        .values_mut()
        .next()
        .expect("fixture definition");
    definition.linkage = match definition.linkage {
        ArtifactConsumerLinkage::CatalogEntry => ArtifactConsumerLinkage::InternalBody,
        ArtifactConsumerLinkage::InternalBody => ArtifactConsumerLinkage::CatalogEntry,
    };
    assert_prepared_rejection_before_consumer_handoff(
        "linkage",
        prepared,
        PreparedTextArtifactBuildError::ConsumerClosureMismatch,
    );

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    let definition = prepared
        .consumer
        .definitions
        .values_mut()
        .next()
        .expect("fixture definition");
    definition.calling_convention = match definition.calling_convention {
        ArtifactCallConvention::Standard => ArtifactCallConvention::Tail,
        ArtifactCallConvention::Tail => ArtifactCallConvention::Standard,
    };
    assert_prepared_rejection_before_consumer_handoff(
        "calling convention",
        prepared,
        PreparedTextArtifactBuildError::ConsumerClosureMismatch,
    );

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    prepared
        .consumer
        .definitions
        .values_mut()
        .next()
        .expect("fixture definition")
        .recipe = ArtifactEmissionRecipe::Ordinary {
        entry_label: u32::MAX,
    };
    assert_prepared_rejection_before_consumer_handoff(
        "recipe",
        prepared,
        PreparedTextArtifactBuildError::ConsumerClosureMismatch,
    );

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    let binding = prepared
        .consumer
        .definitions
        .values_mut()
        .find_map(|definition| definition.local_bindings.first_mut())
        .expect("recursive fixture must retain a local binding");
    binding.ordinal = binding.ordinal.checked_add(1).expect("test ordinal");
    assert_prepared_rejection_before_consumer_handoff(
        "local binding ordinal",
        prepared,
        PreparedTextArtifactBuildError::ConsumerClosureMismatch,
    );

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    let binding = prepared
        .consumer
        .definitions
        .values_mut()
        .find_map(|definition| definition.local_bindings.first_mut())
        .expect("recursive fixture must retain a local binding");
    binding.target = NativeFunctionIdentity::new(u32::MAX, binding.target.role());
    assert_prepared_rejection_before_consumer_handoff(
        "local binding target",
        prepared,
        PreparedTextArtifactBuildError::ConsumerClosureMismatch,
    );

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    assert!(prepared.consumer.rejected_entries.insert(u32::MAX));
    assert_prepared_rejection_before_consumer_handoff(
        "rejected entry inventory",
        prepared,
        PreparedTextArtifactBuildError::ConsumerClosureMismatch,
    );

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    prepared.declarations.artifact_count = 2;
    assert_prepared_rejection_before_consumer_handoff(
        "declarations",
        prepared,
        PreparedTextArtifactBuildError::InvalidDeclaration {
            dimension: "prepared build dimensions",
        },
    );
}

#[test]
fn prepared_artifact_build_preserves_handoff_rejection_order() {
    let bif_table = BifTable::new();

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    prepared.identity.canonical_key[0] ^= 1;
    prepared
        .consumer
        .definitions
        .values_mut()
        .next()
        .expect("fixture definition")
        .symbol
        .push('x');
    prepared.declarations.artifact_count = 2;
    assert_prepared_rejection_before_consumer_handoff(
        "persistent identity precedes closure and declarations",
        prepared,
        PreparedTextArtifactBuildError::PersistentIdentityMismatch,
    );

    let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
    prepared
        .consumer
        .definitions
        .values_mut()
        .next()
        .expect("fixture definition")
        .symbol
        .push('x');
    prepared.declarations.artifact_count = 2;
    assert_prepared_rejection_before_consumer_handoff(
        "consumer closure precedes declarations",
        prepared,
        PreparedTextArtifactBuildError::ConsumerClosureMismatch,
    );
}

#[test]
fn prepared_artifact_build_declarations_fail_closed_before_emission() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("arith", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph =
        ArtifactModulePlan::new(&module, &key, &bif_table).expect("arithmetic fixture must plan");
    let mut consumer =
        ArtifactConsumerPlan::from_plan(&graph).expect("arithmetic consumer must close");
    consumer.definitions.clear();

    let mut emission_calls = 0_u32;
    let result = PreparedTextArtifactBuild::try_new(consumer).and_then(|prepared| {
        emission_calls += 1;
        emit_prepared_artifact_module_product(prepared, &module, &bif_table).map_err(|error| {
            match error {
                ArtifactObjectError::Preparation(error) => error,
                other => panic!("unexpected object error after preparation: {other}"),
            }
        })
    });
    assert_eq!(
        result,
        Err(PreparedTextArtifactBuildError::InvalidDeclaration {
            dimension: "definition count",
        })
    );
    assert_eq!(
        emission_calls, 0,
        "a failed declaration must not hand a partial plan to the emitter"
    );

    assert_eq!(
        prepared_declared_product(u64::MAX, 2, "test product"),
        Err(PreparedTextArtifactBuildError::DeclarationOverflow {
            dimension: "test product",
        })
    );
    assert_eq!(
        prepared_declared_sum([u64::MAX, 1], "test sum"),
        Err(PreparedTextArtifactBuildError::DeclarationOverflow {
            dimension: "test sum",
        })
    );
}

fn artifact_test_module() -> ObjectModule {
    let builder = ObjectBuilder::new(
        diagnostic_isa().expect("test target ISA"),
        "artifact-inspection-test",
        default_libcall_names(),
    )
    .expect("test object builder");
    ObjectModule::new(builder)
}

fn empty_bound_artifact_function(
    arena: &ArtifactModuleBindingArena,
    identity: NativeFunctionIdentity,
) -> Function {
    let bound = &arena.definitions[&identity];
    Function::with_name_signature(
        UserFuncName::user(0, bound.func_id.as_u32()),
        bound.signature.clone(),
    )
}

#[test]
fn artifact_binding_arena_resolves_local_ids_and_accepts_only_bound_clif_imports() {
    let module = fused_pair_module();
    let artifact = ArtifactKeyDigest::new([0x45; 32]);
    let graph = ArtifactModulePlan::from_roots(&module, artifact, &BifTable::new(), [4, 2]);
    let projection = ArtifactConsumerPlan::from_plan(&graph).expect("fused graph must project");
    let mut backend = artifact_test_module();
    let arena = ArtifactModuleBindingArena::declare(&mut backend, &projection)
        .expect("closed projection must bind");

    let body = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedBody);
    let entry = NativeFunctionIdentity::new(4, NativeFunctionRole::FusedEntry);
    let body_id = arena.definitions[&body].func_id;
    let entry_binding = &arena.definitions[&entry];
    assert_eq!(entry_binding.local_bindings, [(0, body, body_id)]);
    assert_eq!(
        backend.declarations().get_function_decl(body_id).linkage,
        Linkage::Local
    );
    assert_eq!(
        backend
            .declarations()
            .get_function_decl(entry_binding.func_id)
            .linkage,
        Linkage::Export
    );

    let mut function = empty_bound_artifact_function(&arena, entry);
    let mut builder_context = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut function, &mut builder_context);
    let block = builder.create_block();
    builder.append_block_params_for_function_params(block);
    builder.switch_to_block(block);
    builder.seal_block(block);
    let frame = builder.block_params(block)[0];
    let code_ctx = builder.block_params(block)[1];
    let body_ref = backend.declare_func_in_func(body_id, builder.func);
    let call = builder.ins().call(body_ref, &[frame, code_ctx]);
    let status = builder.inst_results(call)[0];
    builder.ins().return_(&[status]);
    builder.finalize();

    arena
        .validate_completed_clif(entry, &function)
        .expect("the wrapper's one declared local edge is closed");

    let rogue_signature = main_sig(&backend, None);
    let rogue = backend
        .declare_function(
            "rogue_object_import",
            Linkage::Preemptible,
            &rogue_signature,
        )
        .expect("rogue declaration");
    let mut rogue_function = empty_bound_artifact_function(&arena, entry);
    backend.declare_func_in_func(rogue, &mut rogue_function);
    assert!(matches!(
        arena.validate_completed_clif(entry, &rogue_function),
        Err(ArtifactConsumerError::UnknownFunctionImport {
            definition,
            function_index,
        }) if definition == entry && function_index == rogue.as_u32()
    ));
}

#[test]
fn artifact_import_validation_rejects_libcalls_and_foreign_namespaces() {
    let module = s3d_graph_module();
    let artifact = ArtifactKeyDigest::new([0x46; 32]);
    let graph = ArtifactModulePlan::from_roots(&module, artifact, &BifTable::new(), [2, 4]);
    let projection = ArtifactConsumerPlan::from_plan(&graph).expect("ordinary graph must project");
    let mut backend = artifact_test_module();
    let arena = ArtifactModuleBindingArena::declare(&mut backend, &projection)
        .expect("ordinary graph must bind");
    let leaf = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);

    let mut libcall_function = empty_bound_artifact_function(&arena, leaf);
    let signature = libcall_function.import_signature(main_sig(&backend, None));
    libcall_function.import_function(cranelift_codegen::ir::ExtFuncData {
        name: ExternalName::LibCall(LibCall::Memcpy),
        signature,
        colocated: false,
        patchable: false,
    });
    assert!(matches!(
        arena.validate_completed_clif(leaf, &libcall_function),
        Err(ArtifactConsumerError::UnsupportedLibCall {
            definition,
            libcall: LibCall::Memcpy,
        }) if definition == leaf
    ));

    let mut foreign_function = empty_bound_artifact_function(&arena, leaf);
    let name = foreign_function
        .declare_imported_user_function(cranelift_codegen::ir::UserExternalName::new(7, 11));
    let signature = foreign_function.import_signature(main_sig(&backend, None));
    foreign_function.import_function(cranelift_codegen::ir::ExtFuncData {
        name: ExternalName::user(name),
        signature,
        colocated: false,
        patchable: false,
    });
    assert!(matches!(
        arena.validate_completed_clif(leaf, &foreign_function),
        Err(ArtifactConsumerError::UnsupportedUserNamespace {
            definition,
            namespace: 7,
            index: 11,
        }) if definition == leaf
    ));
}

#[test]
fn complete_arith_module_object_is_exact_pic_elf_and_byte_deterministic() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("arith", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph =
        ArtifactModulePlan::new(&module, &key, &bif_table).expect("arith must plan exactly");
    let plan = ArtifactConsumerPlan::from_plan(&graph).expect("arith plan must project exactly");
    assert!(plan.definitions.len() > 1);
    assert!(plan.definitions.values().all(|definition| {
        matches!(definition.recipe, ArtifactEmissionRecipe::Ordinary { .. })
    }));

    let backend = baseline_object_module(&key).expect("baseline object backend");
    assert!(backend.isa().flags().is_pic());
    assert!(backend.isa().flags().preserve_frame_pointers());
    assert!(!backend.isa().flags().unwind_info());
    assert!(!backend.isa().flags().use_colocated_libcalls());
    assert_eq!(backend.isa().flags().opt_level(), settings::OptLevel::Speed);

    let first = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("complete arithmetic module must emit");
    let second = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("repeated complete arithmetic module must emit");
    assert_eq!(first, second);
    assert_eq!(first.manifest.artifact(), key.digest());
    assert_eq!(first.manifest.key(), &key);
    assert_eq!(
        first
            .manifest
            .definitions()
            .iter()
            .map(|definition| definition.identity())
            .collect::<Vec<_>>(),
        plan.definitions.keys().copied().collect::<Vec<_>>()
    );
    assert_eq!(
        first.manifest.rejected_entries(),
        graph.rejected_entries.iter().copied().collect::<Vec<_>>()
    );
    first
        .manifest
        .validate_object(&first.object)
        .expect("manifest must bind the finished object exactly");

    let file = object::File::parse(first.object.as_slice()).expect("emitted ELF must parse");
    assert_eq!(file.format(), object::BinaryFormat::Elf);
    assert_eq!(file.architecture(), object::Architecture::X86_64);
    assert!(file.is_little_endian());
    assert!(file.is_64());
    assert_eq!(file.kind(), object::ObjectKind::Relocatable);
    for definition in plan.definitions.values() {
        let symbol = file
            .symbol_by_name(&definition.symbol)
            .expect("every planned artifact symbol");
        assert!(symbol.is_definition());
        assert_eq!(symbol.kind(), SymbolKind::Text);
        assert_eq!(symbol.scope(), SymbolScope::Dynamic);
    }
    assert!(
        file.sections()
            .filter(|section| section.kind() == SectionKind::Text)
            .any(|section| section.name() == Ok(".text.subsection")),
        "per-function object policy must retain a dedicated text subsection"
    );
}

#[test]
fn real_mutual_recursion_product_records_exact_local_relocations() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("rec_mutual", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("mutual-recursion fixture must plan exactly");
    let plan = ArtifactConsumerPlan::from_plan(&graph).expect("mutual-recursion plan must project");
    assert!(
        plan.definitions
            .values()
            .any(|definition| !definition.local_bindings.is_empty()),
        "the real recursive fixture must retain a local native edge"
    );

    let product = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("material-free recursive fixture must produce one closed artifact");
    assert!(!product.manifest.relocations().is_empty());
    for definition in product.manifest.definitions() {
        assert!(definition.code_size() > 0);
        assert!(definition.materials().is_empty());
        assert_eq!(
            definition.local_contexts(),
            plan.definitions[&definition.identity()]
                .local_bindings
                .iter()
                .map(|binding| binding.target)
                .collect::<Vec<_>>()
        );
    }
    let file = object::File::parse(product.object.as_slice()).expect("product ELF must parse");
    for relocation in product.manifest.relocations() {
        let source_definition = product
            .manifest
            .definitions()
            .iter()
            .find(|definition| definition.identity() == relocation.source())
            .expect("relocation source definition");
        assert!(
            source_definition
                .local_contexts()
                .contains(&relocation.target()),
            "actual relocation must target a declared context binding"
        );
        let source_name =
            ArtifactFunctionSymbol::new(product.manifest.artifact(), relocation.source())
                .linker_name();
        let source = file
            .symbol_by_name(&source_name)
            .expect("relocation source symbol");
        let section = file
            .section_by_index(source.section_index().expect("source text section"))
            .expect("source section must exist");
        let section_offset = source
            .address()
            .checked_add(relocation.offset())
            .expect("definition-relative relocation offset must fit");
        assert!(relocation.offset() < source.size());
        let (_, object_relocation) = section
            .relocations()
            .find(|(offset, _)| *offset == section_offset)
            .expect("manifest offset must resolve within the source definition");
        let RelocationTarget::Symbol(target_index) = object_relocation.target() else {
            panic!("reviewed relocation must target a symbol");
        };
        let target = file
            .symbol_by_index(target_index)
            .expect("relocation target symbol");
        let expected_target =
            ArtifactFunctionSymbol::new(product.manifest.artifact(), relocation.target())
                .linker_name();
        assert_eq!(target.name(), Ok(expected_target.as_str()));
    }
    product
        .manifest
        .validate_object(&product.object)
        .expect("manifest must retain exact recursive object identity");
}

#[test]
fn recursive_artifact_lattice_flush_order_is_deterministic() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("rec_mutual", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("mutual-recursion fixture must plan exactly");
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).expect("recursive plan must project exactly");

    let first = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("first recursive artifact emission");
    for iteration in 0..16 {
        let repeated = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated recursive artifact emission");
        assert_eq!(first, repeated, "recursive emission {iteration}");
    }
}

#[test]
fn fused_tail_artifact_raw_lattice_label_order_is_deterministic() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("jit_tailchain", &bif_table);
    let ping = portable_function_named(&module, "ping", 2);
    let mut members = recursion_scc(&module, ping, &bif_table).expect("tailchain recursion SCC");
    members.sort_by_key(|member| member.func_ir.entry.0);
    assert!(fused_tail_cycle_admitted(&module, &members));
    let selected = members
        .iter()
        .position(|member| member.func_ir.entry.0 == ping.entry.0)
        .expect("ping is a fused-tail member");
    let (instrs, _, _) = fused_tail_body_inputs(&module, &members, selected);
    let raw_labels = raw_lattice_labels_for_fixture(&instrs);
    assert!(
        raw_labels.len() >= 2,
        "the real fused-tail fixture must exercise multiple raw lattice labels"
    );

    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("fused-tail fixture must plan exactly");
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).expect("fused-tail plan must project exactly");
    let definition = &plan.definitions
        [&NativeFunctionIdentity::new(ping.entry.0, NativeFunctionRole::FusedTail)];
    assert!(matches!(
        definition.recipe,
        ArtifactEmissionRecipe::FusedTail { .. }
    ));
    assert_repeated_exact_artifact(&plan, &module, &bif_table, "raw-lattice-label");
}

#[test]
fn fused_tail_artifact_block_param_order_is_deterministic() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("jit_tailchain", &bif_table);
    let ping = portable_function_named(&module, "ping", 2);
    let mut members = recursion_scc(&module, ping, &bif_table).expect("tailchain recursion SCC");
    members.sort_by_key(|member| member.func_ir.entry.0);
    assert!(fused_tail_cycle_admitted(&module, &members));
    assert_eq!(
        members.len(),
        2,
        "fused-tail member map must have two entries"
    );
    let selected = members
        .iter()
        .position(|member| member.func_ir.entry.0 == ping.entry.0)
        .expect("ping is a fused-tail member");
    let (instrs, _, _) = fused_tail_body_inputs(&module, &members, selected);
    assert!(
        raw_lattice_labels_for_fixture(&instrs).len() >= 2,
        "the real fused-tail body must exercise multiple raw lattice labels"
    );
    assert!(
        members
            .iter()
            .all(|member| instrs.iter().any(|instruction| {
                matches!(instruction, Instruction::Label { n }
                if *n == member.func_ir.entry.0)
            }))
    );

    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("fused-tail fixture must plan exactly");
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).expect("fused-tail plan must project exactly");
    let definition = &plan.definitions
        [&NativeFunctionIdentity::new(ping.entry.0, NativeFunctionRole::FusedTail)];
    let ArtifactEmissionRecipe::FusedTail {
        members: planned,
        selected_entry,
    } = &definition.recipe
    else {
        panic!("jit_tailchain:ping/2 must retain the fused-tail recipe");
    };
    assert_eq!(*selected_entry, ping.entry.0);
    assert_eq!(
        planned,
        &members
            .iter()
            .map(|member| member.func_ir.entry.0)
            .collect::<Vec<_>>()
    );
    assert_repeated_exact_artifact(&plan, &module, &bif_table, "fused-tail");
}

#[test]
fn portable_image_literal_is_retained_as_a_private_artifact_coordinate() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("bignum_literal", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("literal fixture must plan exactly");
    let plan = ArtifactConsumerPlan::from_plan(&graph).expect("literal plan must project exactly");

    let product = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("portable image artifact emission succeeds");
    let kinds: Vec<_> = product
        .manifest
        .definitions()
        .iter()
        .flat_map(|definition| definition.materials())
        .map(|material| material.kind())
        .collect();
    assert!(kinds.contains(&ArtifactMaterialKind::ModuleValueCoordinate));
}

#[test]
fn foreign_portable_image_coordinate_is_rejected_before_artifact_publication() {
    let left = lowered_fixture_module("bignum_literal", &BifTable::new());
    let right = lowered_fixture_module("bignum_literal", &BifTable::new());
    let foreign = right
        .literal_image
        .indices()
        .next()
        .expect("foreign fixture has a portable image entry");
    let mut materials = MaterializationStore::default();
    materials.pin_module_value(ModuleValue::Image(foreign));

    assert!(matches!(
        materials.serialize_artifact_materials(&left),
        Err((
            0,
            ArtifactMaterialEncodingError::ForeignModuleValueCoordinate
        ))
    ));
}

#[test]
fn real_operand_encodings_are_embedded_and_manifested_deterministically() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("jit_shared_callout_literals", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("mixed material fixture must plan exactly");
    let plan = ArtifactConsumerPlan::from_plan(&graph).expect("mixed material plan must project");

    let first = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("operand-bearing product must emit");
    let second = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("repeated operand-bearing product must emit");
    assert_eq!(first, second);

    let kinds = first
        .manifest
        .definitions()
        .iter()
        .flat_map(|definition| definition.materials())
        .map(|material| material.kind())
        .collect::<Vec<_>>();
    assert!(kinds.contains(&ArtifactMaterialKind::OperandEncoding));
    assert!(
        kinds.iter().all(|kind| matches!(
            kind,
            ArtifactMaterialKind::LiteralEtf
                | ArtifactMaterialKind::ModuleValueCoordinate
                | ArtifactMaterialKind::OperandEncoding
        )),
        "the real fixture must exercise only represented material families"
    );
    first
        .manifest
        .validate_object(&first.object)
        .expect("operand product object identity");
}

#[test]
fn real_bit_syntax_materials_are_embedded_and_manifested_deterministically() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("bin_match", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("bit-syntax fixture must plan exactly");
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).expect("bit-syntax plan must project exactly");

    let first = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("bit-syntax product must emit");
    let second = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("repeated bit-syntax product must emit");
    assert_eq!(first, second);
    assert!(
        first
            .manifest
            .definitions()
            .iter()
            .flat_map(|definition| definition.materials())
            .any(|material| material.kind() == ArtifactMaterialKind::BitSyntaxCommands)
    );
    first
        .manifest
        .validate_object(&first.object)
        .expect("bit-syntax product object identity");
}

#[test]
fn production_static_emission_seam_returns_one_exact_product() {
    let bif_table = BifTable::new();
    let list_to_tuple = bif_table
        .lookup("erlang", "list_to_tuple", 1)
        .expect("the active production table registers erlang:list_to_tuple/1");
    let module = lowered_fixture_module("list_to_tuple_selected", &bif_table);
    assert!(module.instructions.iter().any(|instruction| {
        let Instruction::CallExt { arity, dest } = instruction else {
            return false;
        };
        *arity == 1
            && dest.arity == 1
            && dest.bif_ref() == Some(list_to_tuple)
            && module
                .atom(dest.module)
                .is_some_and(|atom| atom.as_str() == "erlang")
            && module
                .atom(dest.function)
                .is_some_and(|atom| atom.as_str() == "list_to_tuple")
    }));
    let fixture_key = persistent_test_key(module.metadata.source_identity);
    let key = static_artifact_key(
        module.metadata.source_identity,
        fixture_key.dimensions().runtime.clone(),
    )
    .expect("raw fixture admits the production static key");
    assert_eq!(key.dimensions().compiler.version, cranelift_object::VERSION);
    assert_eq!(
        key.dimensions().schemas.manifest(),
        ARTIFACT_MANIFEST_ENCODING_VERSION
    );

    let first = emit_static_module_artifact(&module, &key, &bif_table)
        .expect("production static emission")
        .expect("selected-BIF fixture has admitted definitions");
    let second = emit_static_module_artifact(&module, &key, &bif_table)
        .expect("repeated production static emission")
        .expect("selected-BIF fixture has admitted definitions");
    assert_eq!(first, second);
    first
        .manifest()
        .validate_object(first.object())
        .expect("public product halves must retain exact identity");

    let (object, manifest) = second.into_parts();
    assert_eq!(manifest.object().byte_len(), object.len() as u64);
    manifest
        .validate_object(&object)
        .expect("consuming the product preserves its exact contract");

    let foreign_source = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("foreign real fixture must parse")
        .source_identity;
    let foreign_key = persistent_test_key(foreign_source);
    let error = emit_static_module_artifact(&module, &foreign_key, &bif_table)
        .expect_err("a key for different raw BEAM bytes must fail closed");
    assert!(
        error
            .to_string()
            .contains("artifact key BEAM identity does not match"),
        "public error must preserve the exact source mismatch: {error}"
    );
}

#[test]
fn offline_aot_projection_accounts_for_mixed_real_module_entries() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("jit_shared_callout_literals", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);

    let projection =
        project_static_module_aot(&module, &key, &bif_table).expect("mixed fixture must project");
    assert_eq!(projection.module(), "jit_shared_callout_literals");
    assert_eq!(projection.raw_beam(), key.beam());
    assert_eq!(projection.artifact(), key.digest());
    assert_eq!(projection.source_entries().len(), module.functions.len());
    assert!(
        projection
            .source_entries()
            .windows(2)
            .all(|pair| pair[0].entry_label() < pair[1].entry_label())
    );
    assert!(
        projection
            .source_entries()
            .iter()
            .all(|entry| match entry.admission() {
                StaticSourceEntryAdmission::Admitted(identity) => {
                    identity.entry_label() == entry.entry_label()
                }
                StaticSourceEntryAdmission::Rejected(_) => true,
            })
    );
    assert!(projection.object_identity().is_some());
    assert!(
        projection
            .source_entries()
            .iter()
            .any(|entry| matches!(entry.admission(), StaticSourceEntryAdmission::Admitted(_)))
    );
    assert!(
        projection
            .source_entries()
            .iter()
            .any(|entry| matches!(entry.admission(), StaticSourceEntryAdmission::Rejected(_)))
    );

    let mut projected_rejections = projection
        .source_entries()
        .iter()
        .filter_map(|entry| match entry.admission() {
            StaticSourceEntryAdmission::Rejected(_) => Some(entry.entry_label()),
            StaticSourceEntryAdmission::Admitted(_) => None,
        })
        .collect::<Vec<_>>();
    projected_rejections.sort_unstable();
    let artifact = emit_static_module_artifact(&module, &key, &bif_table)
        .expect("mixed fixture artifact emission")
        .expect("mixed fixture has admitted definitions");
    assert_eq!(projected_rejections, artifact.manifest().rejected_entries());
}

#[test]
fn offline_aot_projection_retains_ordinary_counters_dispatch() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("subsys_counters", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let function = portable_function_named(&module, "add_loop", 2);
    let projection =
        project_static_module_aot(&module, &key, &bif_table).expect("counter fixture must project");
    let entry = projection
        .source_entries()
        .iter()
        .find(|entry| entry.function() == "add_loop" && entry.arity() == 2)
        .expect("projection accounts for add_loop/2");
    // The deleted owning counters helper has no selected execution ABI.
    // Preserve the actual source rejection instead of admitting a product
    // which could replay the stateful counters update.
    let StaticSourceEntryAdmission::Rejected(rejection) = entry.admission() else {
        panic!("stateful counters dispatch remains outside static admission");
    };
    assert_eq!(rejection.phase(), NativeRejectionPhase::Admission);
    assert_eq!(rejection.reason(), NativeRejectionReason::UnsupportedOpcode);
    assert_eq!(
        rejection.detail(),
        "external call to counters:add/3 is outside static artifact admission"
    );
    assert!(rejection.source().is_some());
    assert!(!projection.definitions().iter().any(|definition| {
        definition.identity()
            == NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry)
    }));
    // Every function in this fixture is outside current static admission.
    // A rejection-only projection has no native object or artifact; the
    // runtime retains ordinary interpreter counters dispatch.
    assert!(projection.definitions().is_empty());
    assert!(projection.object_identity().is_none());
    assert!(
        emit_static_module_artifact(&module, &key, &bif_table)
            .expect("counter fixture artifact planning must succeed")
            .is_none()
    );
}

#[test]
fn offline_aot_projection_reports_recursive_object_shape_deterministically() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("rec_mutual", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);

    let first = project_static_module_aot(&module, &key, &bif_table)
        .expect("recursive fixture must project");
    let second = project_static_module_aot(&module, &key, &bif_table)
        .expect("repeated recursive projection must succeed");
    assert_eq!(first, second);
    assert!(first.object_identity().is_some());
    assert!(!first.definitions().is_empty());
    let bodies = first
        .definitions()
        .iter()
        .filter_map(|definition| {
            assert!(definition.code_size() > 0);
            assert!(definition.materials().is_empty());
            match definition.identity().role() {
                NativeFunctionRole::FusedBody => {
                    assert_eq!(definition.catalog_ordinal(), None);
                    assert!(definition.local_contexts().is_empty());
                    Some(definition.identity())
                }
                NativeFunctionRole::FusedEntry => {
                    assert!(definition.catalog_ordinal().is_some());
                    assert_eq!(definition.local_contexts().len(), 1);
                    None
                }
                role => panic!("unexpected rec_mutual definition role {role:?}"),
            }
        })
        .collect::<BTreeSet<_>>();
    assert!(!bodies.is_empty());
    let entry_count = first
        .definitions()
        .len()
        .checked_sub(bodies.len())
        .expect("fused bodies are a definition subset");
    assert_eq!(first.relocations().len(), entry_count);
    for relocation in first.relocations() {
        let source = first
            .definitions()
            .iter()
            .find(|definition| definition.identity() == relocation.source())
            .expect("every relocation source is projected");
        assert_eq!(source.identity().role(), NativeFunctionRole::FusedEntry);
        assert_eq!(source.local_contexts(), [relocation.target()]);
        assert!(bodies.contains(&relocation.target()));
        assert!(relocation.offset() < source.code_size());
    }
}

#[test]
fn real_select_cases_are_embedded_and_manifested_deterministically() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("select_arity_test", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
        .expect("select-case fixture must plan exactly");
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).expect("select-case plan must project exactly");

    let first = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("select-case product must emit");
    let second = emit_artifact_module_product(&plan, &module, &bif_table)
        .expect("repeated select-case product must emit");
    assert_eq!(first, second);

    let kinds = first
        .manifest
        .definitions()
        .iter()
        .flat_map(|definition| definition.materials())
        .map(|material| material.kind())
        .collect::<Vec<_>>();
    assert!(kinds.contains(&ArtifactMaterialKind::SelectCases));
    assert!(
        kinds.iter().all(|kind| matches!(
            kind,
            ArtifactMaterialKind::LiteralEtf | ArtifactMaterialKind::SelectCases
        )),
        "the real fixture must exercise only represented material families"
    );
    first
        .manifest
        .validate_object(&first.object)
        .expect("select-case product object identity");
}

#[test]
fn complete_product_emission_consumes_every_canonical_recipe_shape() {
    let bif_table = BifTable::new();
    let cases = vec![
        ("ordinary local graph", s3d_graph_module(), vec![2, 4]),
        (
            "single-member fused call",
            recursion_callout_module(),
            vec![2, 4],
        ),
        (
            "shared fused body and wrappers",
            fused_pair_module(),
            vec![2, 4],
        ),
        (
            "fused tail bodies",
            tail_cycle_module("artifact_object_fused_tail", &[2, 4]),
            vec![2, 4],
        ),
        (
            "tail bodies and wrappers",
            tail_cycle_module("artifact_object_tail_wrappers", &[2, 4, 6]),
            vec![2, 4, 6],
        ),
        (
            "ordinary recursion bodies",
            non_fused_non_tail_cycle_module(),
            vec![2, 4],
        ),
    ];
    let mut recipes = BTreeSet::new();
    let mut loaded_roles = BTreeSet::new();

    for (name, module, roots) in cases {
        let (plan, first) = emit_test_artifact_graph(&module, roots.clone(), &bif_table);
        let (_, second) = emit_test_artifact_graph(&module, roots, &bif_table);
        for definition in plan.definitions.values() {
            recipes.insert(match definition.recipe {
                ArtifactEmissionRecipe::Ordinary { .. } => "ordinary",
                ArtifactEmissionRecipe::ListFilterRemNeZero { .. } => "list-filter",
                ArtifactEmissionRecipe::RecursionBody { .. } => "recursion",
                ArtifactEmissionRecipe::TailEntryWrapper { .. } => "tail-wrapper",
                ArtifactEmissionRecipe::FusedCall { .. } => "fused-call",
                ArtifactEmissionRecipe::FusedSharedBody { .. } => "fused-body",
                ArtifactEmissionRecipe::FusedEntryWrapper { .. } => "fused-wrapper",
                ArtifactEmissionRecipe::FusedTail { .. } => "fused-tail",
                #[cfg(feature = "scoped-transaction-jit")]
                ArtifactEmissionRecipe::TransactionEntry { .. } => "transaction-entry",
                #[cfg(feature = "scoped-transaction-jit")]
                ArtifactEmissionRecipe::TransactionBody { .. } => "transaction-body",
                #[cfg(feature = "scoped-transaction-jit")]
                ArtifactEmissionRecipe::TransactionThunk { .. } => "transaction-thunk",
                ArtifactEmissionRecipe::TermEntry { .. } => "term-entry",
                ArtifactEmissionRecipe::TermBody { .. } => "term-body",
                ArtifactEmissionRecipe::TermThunk { .. } => "term-thunk",
                ArtifactEmissionRecipe::IntegerBody { .. } => "integer-body",
                ArtifactEmissionRecipe::IntegerEntryWrapper { .. } => "integer-wrapper",
            });
        }
        assert_eq!(first, second, "{name} object determinism");
        assert_eq!(
            first
                .manifest
                .definitions()
                .iter()
                .map(|definition| definition.identity())
                .collect::<Vec<_>>(),
            plan.definitions.keys().copied().collect::<Vec<_>>(),
            "{name} complete definition inventory"
        );
        for definition in first.manifest.definitions() {
            let expected_contexts = plan.definitions[&definition.identity()]
                .local_bindings
                .iter()
                .map(|binding| binding.target)
                .collect::<Vec<_>>();
            assert!(
                definition.local_contexts() == expected_contexts,
                "{name} must preserve the complete dense context inventory"
            );
        }
        let inspected = inspect_artifact_module_object(&first.object, &plan, &BTreeMap::new())
            .expect("finished object must pass exact inspection");
        assert_eq!(
            first.manifest.relocations(),
            inspected.relocations,
            "{name} manifest must record every actual ELF relocation exactly"
        );
        let expected_roles = first
            .manifest
            .definitions()
            .iter()
            .map(|definition| definition.identity().role())
            .collect::<Vec<_>>();
        let actual_roles =
            crate::safe_artifact_loader::load_test_artifact_roles(first.clone(), name);
        assert_eq!(
            actual_roles, expected_roles,
            "{name} loader must retain the ObjectModule role inventory"
        );
        loaded_roles.extend(actual_roles);
        for relocation in first.manifest.relocations() {
            let source = first
                .manifest
                .definitions()
                .iter()
                .find(|definition| definition.identity() == relocation.source())
                .expect("relocation source definition");
            assert!(
                source.local_contexts().contains(&relocation.target()),
                "{name} actual relocation must target a declared context binding"
            );
        }
    }

    let sieve = lowered_fixture_module("sieve", &bif_table);
    let key = persistent_test_key(sieve.metadata.source_identity);
    let graph = ArtifactModulePlan::new(&sieve, &key, &bif_table).expect("sieve must plan exactly");
    let plan = ArtifactConsumerPlan::from_plan(&graph).expect("sieve plan must project exactly");
    let first = emit_artifact_module_product(&plan, &sieve, &bif_table)
        .expect("complete sieve object must emit");
    let second = emit_artifact_module_product(&plan, &sieve, &bif_table)
        .expect("repeated complete sieve object must emit");
    assert_eq!(first, second);
    assert_eq!(
        first
            .manifest
            .definitions()
            .iter()
            .map(|definition| definition.identity())
            .collect::<Vec<_>>(),
        plan.definitions.keys().copied().collect::<Vec<_>>()
    );
    for definition in plan.definitions.values() {
        if matches!(
            definition.recipe,
            ArtifactEmissionRecipe::ListFilterRemNeZero { .. }
        ) {
            recipes.insert("list-filter");
        }
    }

    assert_eq!(
        recipes,
        BTreeSet::from([
            "ordinary",
            "list-filter",
            "recursion",
            "tail-wrapper",
            "fused-call",
            "fused-body",
            "fused-wrapper",
            "fused-tail",
        ])
    );
    assert_eq!(
        loaded_roles,
        BTreeSet::from([
            NativeFunctionRole::Entry,
            NativeFunctionRole::TailBody,
            NativeFunctionRole::TailEntry,
            NativeFunctionRole::FusedCall,
            NativeFunctionRole::FusedBody,
            NativeFunctionRole::FusedEntry,
            NativeFunctionRole::FusedTail,
        ]),
        "the private loader must exercise every admitted definition role"
    );
}

#[test]
fn finished_object_rejects_a_defined_but_unbound_local_relocation() {
    let bif_table = BifTable::new();
    let module = fused_pair_module();
    let (mut plan, object) = emit_test_artifact_graph(&module, [2, 4], &bif_table);
    assert!(
        plan.definitions
            .values()
            .any(|definition| !definition.local_bindings.is_empty())
    );
    for definition in plan.definitions.values_mut() {
        definition.local_bindings.clear();
    }

    assert!(matches!(
        inspect_artifact_module_object(&object.object, &plan, &BTreeMap::new()),
        Err(ArtifactObjectError::UnboundLocalRelocation { .. })
    ));
}

#[test]
fn artifact_module_object_rejects_every_unaccepted_target_dimension_before_codegen() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("arith", &bif_table);
    let accepted_key = persistent_test_key(module.metadata.source_identity);
    let changed_targets = [
        {
            let mut target = TargetSpec::baseline_x86_64_linux();
            target.triple = "aarch64-unknown-linux-gnu".to_owned();
            (target, ArtifactDimensionKind::TargetTriple)
        },
        {
            let mut target = TargetSpec::baseline_x86_64_linux();
            target.object_format = ObjectFormat::MachO;
            (target, ArtifactDimensionKind::TargetObjectFormat)
        },
        {
            let mut target = TargetSpec::baseline_x86_64_linux();
            target.endianness = Endianness::Big;
            (target, ArtifactDimensionKind::TargetEndianness)
        },
        {
            let mut target = TargetSpec::baseline_x86_64_linux();
            target.pointer_width = 32;
            (target, ArtifactDimensionKind::TargetPointerWidth)
        },
        {
            let mut target = TargetSpec::baseline_x86_64_linux();
            target.cpu_profile = CpuProfile::Native {
                cpu_name: "test-cpu".to_owned(),
            };
            (target, ArtifactDimensionKind::TargetCpuProfile)
        },
        {
            let mut target = TargetSpec::baseline_x86_64_linux();
            target.isa_flags = BTreeMap::from([("has_sse3".to_owned(), "true".to_owned())]);
            (target, ArtifactDimensionKind::TargetIsaFlags)
        },
    ];
    let mut digests = BTreeSet::from([accepted_key.digest()]);

    for (target, expected) in changed_targets {
        let key = persistent_test_key_for_target(module.metadata.source_identity, target);
        assert!(
            digests.insert(key.digest()),
            "each exact target dimension must produce a distinct persistent identity"
        );
        let graph =
            ArtifactModulePlan::new(&module, &key, &bif_table).expect("arith must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("arith plan must project exactly");
        match emit_artifact_module_product(&plan, &module, &bif_table) {
            Err(ArtifactObjectError::DimensionMismatch { kind }) => {
                assert_eq!(kind, expected);
            }
            result => panic!("object adapter must reject {expected:?}: {result:?}"),
        }
        let error = emit_static_module_artifact(&module, &key, &bif_table)
            .expect_err("the public production seam must reject an unaccepted target");
        assert!(matches!(
            error.inner,
            StaticArtifactEmissionErrorInner::Object(
                ArtifactObjectError::DimensionMismatch { kind }
            ) if kind == expected
        ));
    }
}

#[test]
fn production_seams_revalidate_a_publicly_constructed_closed_schema() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("arith", &bif_table);
    let current = persistent_test_key(module.metadata.source_identity);
    let mut dimensions = current.dimensions().clone();
    let schemas = dimensions.schemas;
    dimensions.schemas = ArtifactSchemaVersions::new(
        schemas.manifest(),
        schemas.lowering() + 1,
        schemas.helper(),
        schemas.dispatch(),
        schemas.admission(),
        schemas.deopt(),
        schemas.continuation(),
        schemas.cost(),
    );
    let key = PersistentArtifactKey::try_new(module.metadata.source_identity, dimensions)
        .expect("public key construction remains a value boundary");

    let error = emit_static_module_artifact(&module, &key, &bif_table)
        .expect_err("production emission must revalidate the closed current schema");
    assert!(matches!(
        error.inner,
        StaticArtifactEmissionErrorInner::Object(ArtifactObjectError::DimensionMismatch {
            kind: ArtifactDimensionKind::LoweringSchema,
        })
    ));

    let error = project_static_module_aot(&module, &key, &bif_table)
        .expect_err("production projection must revalidate the closed current schema");
    assert!(matches!(
        error.inner,
        StaticArtifactEmissionErrorInner::Object(ArtifactObjectError::DimensionMismatch {
            kind: ArtifactDimensionKind::LoweringSchema,
        })
    ));

    let mut no_definitions = lowered_fixture_module("arith", &bif_table);
    no_definitions.functions.clear();
    let error = emit_static_module_artifact(&no_definitions, &key, &bif_table)
        .expect_err("an empty plan must not bypass closed-schema validation");
    assert!(matches!(
        error.inner,
        StaticArtifactEmissionErrorInner::Object(ArtifactObjectError::DimensionMismatch {
            kind: ArtifactDimensionKind::LoweringSchema,
        })
    ));
}

#[test]
fn production_seams_reject_the_prior_small_admission_policy() {
    let bif_table = BifTable::new();
    let module = lowered_fixture_module("arith", &bif_table);
    let current = persistent_test_key(module.metadata.source_identity);
    let mut dimensions = current.dimensions().clone();
    let schemas = dimensions.schemas;
    dimensions.schemas = ArtifactSchemaVersions::new(
        schemas.manifest(),
        schemas.lowering(),
        schemas.helper(),
        schemas.dispatch(),
        schemas.admission() - 1,
        schemas.deopt(),
        schemas.continuation(),
        schemas.cost(),
    );
    let prior = PersistentArtifactKey::try_new(module.metadata.source_identity, dimensions)
        .expect("the prior schema is a valid passive key");
    assert_ne!(prior.digest(), current.digest());
    let error = emit_static_module_artifact(&module, &prior, &bif_table)
        .expect_err("old Small guards cannot enter current emission");
    assert!(matches!(
        error.inner,
        StaticArtifactEmissionErrorInner::Object(ArtifactObjectError::DimensionMismatch {
            kind: ArtifactDimensionKind::AdmissionSchema,
        })
    ));
    let error = project_static_module_aot(&module, &prior, &bif_table)
        .expect_err("old Small guards cannot enter current projection");
    assert!(matches!(
        error.inner,
        StaticArtifactEmissionErrorInner::Object(ArtifactObjectError::DimensionMismatch {
            kind: ArtifactDimensionKind::AdmissionSchema,
        })
    ));
}

#[test]
fn persistent_object_entry_rejects_a_digest_only_test_plan() {
    let bif_table = BifTable::new();
    let module = s3d_graph_module();
    let graph = ArtifactModulePlan::from_roots(
        &module,
        ArtifactKeyDigest::new([0x77; 32]),
        &bif_table,
        [2, 4],
    );
    let plan = ArtifactConsumerPlan::from_plan(&graph).expect("test graph must project exactly");

    assert!(matches!(
        emit_artifact_module_product(&plan, &module, &bif_table),
        Err(ArtifactObjectError::NonPersistentPlan)
    ));
}

#[test]
fn final_object_inspection_rejects_machine_import_relocations() {
    use cranelift_module::Linkage as ClLink;

    let bif_table = BifTable::new();
    let module = lowered_fixture_module("arith", &bif_table);
    let key = persistent_test_key(module.metadata.source_identity);
    let graph =
        ArtifactModulePlan::new(&module, &key, &bif_table).expect("arith must plan exactly");
    let plan = ArtifactConsumerPlan::from_plan(&graph).expect("arith plan must project exactly");
    let definition = plan
        .definitions
        .values()
        .find(|definition| {
            matches!(definition.recipe, ArtifactEmissionRecipe::Ordinary { .. })
                && definition.local_bindings.is_empty()
        })
        .expect("arith must contain an ordinary leaf");

    let mut backend = baseline_object_module(&key).expect("baseline object backend");
    let signature = main_sig(&backend, None);
    let imported = backend
        .declare_function("forbidden_machine_import", ClLink::Import, &signature)
        .expect("test import");
    let function_id = backend
        .declare_function(&definition.symbol, Linkage::Export, &signature)
        .expect("test definition");
    let mut context = Context::new();
    context.func =
        Function::with_name_signature(UserFuncName::user(0, function_id.as_u32()), signature);
    let imported_ref = backend.declare_func_in_func(imported, &mut context.func);
    let mut builder_context = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut builder_context);
    let block = builder.create_block();
    builder.append_block_params_for_function_params(block);
    builder.switch_to_block(block);
    builder.seal_block(block);
    let arguments = builder.block_params(block).to_vec();
    let call = builder.ins().call(imported_ref, &arguments);
    let status = builder.inst_results(call)[0];
    builder.ins().return_(&[status]);
    builder.finalize();
    backend
        .define_function(function_id, &mut context)
        .expect("test definition must compile");
    let bytes = backend.finish().emit().expect("test object");

    let file = object::File::parse(bytes.as_slice()).expect("test object must parse");
    let import_index = file
        .symbol_by_name("forbidden_machine_import")
        .expect("test import symbol")
        .index();
    assert!(
        file.sections().any(|section| {
            section.relocations().any(|(_, relocation)| {
                relocation.target() == RelocationTarget::Symbol(import_index)
            })
        }),
        "the final machine object must contain the import relocation under test"
    );
    assert!(matches!(
        inspect_artifact_module_object(&bytes, &plan, &BTreeMap::new()),
        Err(ArtifactObjectError::UndefinedSymbol { symbol })
            if symbol == "forbidden_machine_import"
    ));
}

#[test]
fn artifact_plan_closes_recursion_callout_with_resolved_catalog_identity() {
    let module = recursion_callout_module();
    let artifact = ArtifactKeyDigest::new([0x24; 32]);
    let plan = ArtifactModulePlan::from_roots(&module, artifact, &BifTable::new(), [2, 4]);

    assert!(plan.rejected_entries.is_empty());
    let callout = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);
    let loop_entry = plan
        .definitions
        .values()
        .find(|definition| definition.identity.entry_label() == 2 && definition.catalog_entry)
        .expect("recursion loop must have one canonical catalog entry");
    assert_eq!(loop_entry.local_contexts, [callout]);
    assert_eq!(
        plan.definitions
            .keys()
            .filter(|identity| identity.entry_label() == 4)
            .count(),
        1,
        "the nonmember callout is one closed per-module definition"
    );
    assert!(plan.definitions[&callout].catalog_entry);
    assert_eq!(
        plan.definitions[&callout].recipe,
        ArtifactEmissionRecipe::Ordinary { entry_label: 4 }
    );
    assert_eq!(
        loop_entry.recipe,
        ArtifactEmissionRecipe::FusedCall {
            members: vec![2],
            selected_entry: 2,
        }
    );
}

#[test]
fn artifact_plan_rejects_a_non_single_shot_recursion_callout() {
    let module = recursion_with_yielding_callout_module();
    let plan = ArtifactModulePlan::from_roots(
        &module,
        ArtifactKeyDigest::new([0x25; 32]),
        &BifTable::new(),
        [2, 4],
    );

    assert!(plan.rejected_entries.contains(&2));
    let rejection = &plan.rejection_provenance[&2];
    assert_eq!(rejection.phase(), NativeRejectionPhase::Planning);
    assert_eq!(rejection.reason(), NativeRejectionReason::UnsupportedShape);
    assert_eq!(rejection.dependency_entry_label(), Some(4));
    assert!(
        !plan
            .definitions
            .keys()
            .any(|identity| identity.entry_label() == 2)
    );
}

#[test]
fn artifact_recipes_cover_non_fused_and_fused_tail_cycles() {
    let artifact = ArtifactKeyDigest::new([0x67; 32]);
    let bif_table = BifTable::new();

    let fused_tail = ArtifactModulePlan::from_roots(
        &tail_cycle_module("artifact_fused_tail", &[2, 4]),
        artifact,
        &bif_table,
        [4, 2],
    );
    assert!(fused_tail.rejected_entries.is_empty());
    assert_eq!(fused_tail.definitions.len(), 2);
    for entry in [2, 4] {
        let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::FusedTail);
        assert_eq!(
            fused_tail.definitions[&identity].recipe,
            ArtifactEmissionRecipe::FusedTail {
                members: vec![2, 4],
                selected_entry: entry,
            }
        );
    }

    let tail = ArtifactModulePlan::from_roots(
        &tail_cycle_module("artifact_tail_wrappers", &[2, 4, 6]),
        artifact,
        &bif_table,
        [6, 2, 4],
    );
    assert!(tail.rejected_entries.is_empty());
    assert_eq!(tail.definitions.len(), 6);
    for entry in [2, 4, 6] {
        let body = NativeFunctionIdentity::new(entry, NativeFunctionRole::TailBody);
        let wrapper = NativeFunctionIdentity::new(entry, NativeFunctionRole::TailEntry);
        assert_eq!(
            tail.definitions[&body].recipe,
            ArtifactEmissionRecipe::RecursionBody {
                members: vec![2, 4, 6],
                selected_entry: entry,
                calling_convention: ArtifactCallConvention::Tail,
            }
        );
        assert_eq!(
            tail.definitions[&wrapper].recipe,
            ArtifactEmissionRecipe::TailEntryWrapper { body }
        );
    }

    let non_fused = ArtifactModulePlan::from_roots(
        &non_fused_non_tail_cycle_module(),
        artifact,
        &bif_table,
        [4, 2],
    );
    assert!(non_fused.rejected_entries.is_empty());
    assert_eq!(non_fused.definitions.len(), 2);
    for entry in [2, 4] {
        let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::Entry);
        assert_eq!(
            non_fused.definitions[&identity].recipe,
            ArtifactEmissionRecipe::RecursionBody {
                members: vec![2, 4],
                selected_entry: entry,
                calling_convention: ArtifactCallConvention::Standard,
            }
        );
    }
}

#[test]
fn artifact_scc_and_fused_roles_are_distinct_inside_one_namespace() {
    let namespace = NativeSymbolNamespace(ArtifactKeyDigest::new([0x45; 32]));
    let entry = 17;
    let roles = [
        NativeFunctionRole::Entry,
        NativeFunctionRole::TailBody,
        NativeFunctionRole::TailEntry,
        NativeFunctionRole::FusedCall,
        NativeFunctionRole::FusedBody,
        NativeFunctionRole::FusedEntry,
        NativeFunctionRole::FusedTail,
    ];
    let names: HashSet<_> = roles
        .into_iter()
        .map(|role| namespace.function_name(NativeFunctionIdentity::new(entry, role)))
        .collect();

    assert_eq!(names.len(), roles.len());
}

#[test]
fn fused_body_artifact_identity_is_independent_of_scc_member_order() {
    let (_image, [member_name]) = portable_atom_image(["member"]);
    let member = |entry_label: u32| SccMember {
        func_ir: FunctionIr {
            name: member_name,
            arity: 0,
            entry: Label(entry_label),
        },
        y_depth: Vec::new(),
        cache_guarded_x_operands: false,
    };

    let requested_head_first = [member(23), member(7), member(41)];
    let different_head_first = [member(41), member(23), member(7)];
    let first_identity = canonical_fused_body_identity(&requested_head_first);
    let second_identity = canonical_fused_body_identity(&different_head_first);

    assert_eq!(first_identity, second_identity);
    assert_eq!(first_identity.entry_label(), 7);
    let artifact = ArtifactKeyDigest::new([0x5a; 32]);
    assert_eq!(
        ArtifactFunctionSymbol::new(artifact, first_identity).linker_name(),
        ArtifactFunctionSymbol::new(artifact, second_identity).linker_name()
    );
}

fn static_append_ext(module: &DreamModule) -> dreamvm_ir::ExtFunc {
    let bif_table = BifTable::new();
    let mut ext = dreamvm_ir::ExtFunc::new(
        module
            .atom_image
            .locus_of(&"erlang".parse().expect("valid atom"))
            .expect("erlang belongs to append image"),
        module
            .atom_image
            .locus_of(&"++".parse().expect("valid atom"))
            .expect("++ belongs to append image"),
        2,
    );
    if let Some(bif_ref) = bif_table.lookup("erlang", "++", 2) {
        ext.set_bif_ref(bif_ref);
    }
    ext
}

fn append_nil_window_instrs(
    module: &DreamModule,
    extra_after_restore: Vec<Instruction>,
) -> Vec<Instruction> {
    let mut instrs = vec![
        Instruction::Label { n: 2 },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: Operand::Literal(nil_lit()),
            dst: Register::X(1),
        },
        Instruction::CallExt {
            arity: 2,
            dest: static_append_ext(module),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(1),
        },
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
    ];
    instrs.extend(extra_after_restore);
    instrs.push(Instruction::CallOnly {
        label: Label(2),
        arity: 2,
    });
    instrs
}

fn append_nil_frame_window_instrs(module: &DreamModule, tail_label: u32) -> Vec<Instruction> {
    vec![
        Instruction::Label { n: 2 },
        Instruction::Allocate {
            stack_need: 1,
            live: 2,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: Operand::Literal(nil_lit()),
            dst: Register::X(1),
        },
        Instruction::CallExt {
            arity: 2,
            dest: static_append_ext(module),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(1),
        },
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::CallOnly {
            label: Label(tail_label),
            arity: 2,
        },
    ]
}

#[test]
fn append_nil_rhs_window_is_cacheable_when_source_is_invariant() {
    let (image, [name, _, _]) = portable_atom_image(["append_window", "erlang", "++"]);
    let module = DreamModule::with_defaults(
        image,
        name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let instrs = append_nil_window_instrs(&module, Vec::new());
    let window =
        static_append_nil_rhs_window(&module, &instrs, 1).expect("append nil window should match");

    assert_eq!(window.src_x, 1);
    assert!(
        window.cacheable,
        "source X register is only clobbered inside the skipped append window"
    );
}

#[test]
fn append_nil_rhs_window_rejects_cache_when_source_is_written_later() {
    let (image, [name, _, _, _]) =
        portable_atom_image(["append_window", "erlang", "++", "changed"]);
    let module = DreamModule::with_defaults(
        image,
        name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let instrs = append_nil_window_instrs(
        &module,
        vec![Instruction::Move {
            src: Operand::Literal(atom_lit(&module.atom_image, "changed")),
            dst: Register::X(1),
        }],
    );
    let window =
        static_append_nil_rhs_window(&module, &instrs, 1).expect("append nil window should match");

    assert!(
        !window.cacheable,
        "a source write outside the skipped window must keep validation uncached"
    );
}

#[test]
fn append_nil_rhs_frame_window_matches_self_tail_save_restore() {
    let (image, [name, _, _]) = portable_atom_image(["append_frame", "erlang", "++"]);
    let module = DreamModule::with_defaults(
        image,
        name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let instrs = append_nil_frame_window_instrs(&module, 2);
    let window = static_append_nil_rhs_frame_window(&module, &instrs, 1, 2, 2)
        .expect("self-tail append frame window should match");

    assert_eq!(window.append_src_x, 1);
    assert_eq!(window.end, 9);
}

#[test]
fn append_nil_rhs_frame_window_requires_self_tail_backedge() {
    let (image, [name, _, _]) = portable_atom_image(["append_frame", "erlang", "++"]);
    let module = DreamModule::with_defaults(
        image,
        name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let instrs = append_nil_frame_window_instrs(&module, 99);

    assert!(
        static_append_nil_rhs_frame_window(&module, &instrs, 1, 2, 2).is_none(),
        "frame elision is only valid for the self-tail loop backedge"
    );
}

#[test]
fn lattice_eligible_allows_nonfixnum_base_case_exit_write() {
    let bif_table = BifTable::new();
    let (image, [module_name, _]) = portable_atom_image(["lattice_exit", "done"]);
    let module = DreamModule::with_defaults(
        image,
        module_name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let instrs = vec![
        Instruction::Label { n: 2 },
        Instruction::IsLt {
            fail: Label(100),
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(lit(1)),
        },
        Instruction::Move {
            src: Operand::Literal(atom_lit(&module.atom_image, "done")),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 100 },
        Instruction::GcBif2 {
            fail: Label(0),
            live: 2,
            bif: test_bif(&bif_table, "-"),
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(lit(1)),
            dst: Register::X(0),
        },
        Instruction::GcBif2 {
            fail: Label(0),
            live: 2,
            bif: test_bif(&bif_table, "+"),
            a: Operand::Register(Register::X(1)),
            b: Operand::Literal(lit(1)),
            dst: Register::X(1),
        },
        Instruction::CallOnly {
            label: Label(2),
            arity: 2,
        },
    ];

    assert!(
        lattice_eligible_for(&module, &instrs, 2, 2, &bif_table),
        "an exit-only non-fixnum accumulator write must not poison the \
             recursive backedge"
    );
}

#[test]
fn lattice_eligible_rejects_nonfixnum_accumulator_write_reaching_backedge() {
    let bif_table = BifTable::new();
    let (image, [module_name, _]) = portable_atom_image(["lattice_backedge", "done"]);
    let module = DreamModule::with_defaults(
        image,
        module_name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let instrs = vec![
        Instruction::Label { n: 2 },
        Instruction::IsLt {
            fail: Label(100),
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(lit(1)),
        },
        Instruction::Return,
        Instruction::Label { n: 100 },
        Instruction::Move {
            src: Operand::Literal(atom_lit(&module.atom_image, "done")),
            dst: Register::X(1),
        },
        Instruction::GcBif2 {
            fail: Label(0),
            live: 2,
            bif: test_bif(&bif_table, "-"),
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(lit(1)),
            dst: Register::X(0),
        },
        Instruction::CallOnly {
            label: Label(2),
            arity: 2,
        },
    ];

    assert!(
        !lattice_eligible_for(&module, &instrs, 2, 2, &bif_table),
        "a non-fixnum accumulator value that can reach the self-tail \
             backedge must keep the lattice inactive"
    );
}

#[test]
fn lattice_eligible_rejects_call_clobbered_accumulator_at_backedge() {
    let bif_table = BifTable::new();
    let module = empty_test_module("lattice_call");
    let instrs = vec![
        Instruction::Label { n: 2 },
        Instruction::Call {
            label: Label(100),
            arity: 1,
        },
        // Rewrite X0 after the call, but leave X1 as whatever the callee
        // may have put in the shared X bank. The backedge must reject the
        // lattice because not every accumulator is known fixnum anymore.
        Instruction::GcBif2 {
            fail: Label(0),
            live: 2,
            bif: test_bif(&bif_table, "-"),
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(lit(1)),
            dst: Register::X(0),
        },
        Instruction::CallOnly {
            label: Label(2),
            arity: 2,
        },
    ];

    assert!(
        !lattice_eligible_for(&module, &instrs, 2, 2, &bif_table),
        "a native non-tail call must invalidate accumulator facts for the \
             shared X bank unless every accumulator is rewritten before the \
             self-tail backedge"
    );
}

/// S3d TRANSITIVE PURITY GATE (the ratified soundness invariant): a region
/// only forms if EVERY function in the native-call/inline tree is pure
/// (JIT-able Tier-1 ops only). An impure op ANYWHERE -- even two callees deep
/// -- must reject the whole region so it stays interpreter-only, because
/// S3d's deopt re-run-from-outermost would re-execute (re-send / re-mutate)
/// an impure op. `region_inlinable` is the gate; with an unbounded budget it
/// is also the S3d "native-callable" check, so this pins that the recursive
/// `unsupported_name` walk catches a `Send` buried in a transitive callee.
#[test]
fn region_gate_rejects_a_transitively_impure_callee() {
    use dreamvm_ir::LabelOffsets;

    let (image, [m, head, mid, bad]) = portable_atom_image(["puretree", "head", "mid", "bad"]);

    // head/0 -> Call mid/0 -> Call bad/0 -> Send (impure, two levels deep).
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: head,
            arity: 0,
        },
        Instruction::Label { n: 2 }, // head entry
        Instruction::Call {
            arity: 0,
            label: Label(4),
        },
        Instruction::Return,
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: m,
            function: mid,
            arity: 0,
        },
        Instruction::Label { n: 4 }, // mid entry
        Instruction::Call {
            arity: 0,
            label: Label(6),
        },
        Instruction::Return,
        Instruction::Label { n: 5 },
        Instruction::FuncInfo {
            module: m,
            function: bad,
            arity: 0,
        },
        Instruction::Label { n: 6 }, // bad entry
        Instruction::Send,           // <-- the impure op the gate must catch
        Instruction::Return,
    ];
    let mut offsets = LabelOffsets::new();
    for (i, ins) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = ins {
            offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        image,
        m,
        vec![
            FunctionIr {
                name: head,
                arity: 0,
                entry: Label(2),
            },
            FunctionIr {
                name: mid,
                arity: 0,
                entry: Label(4),
            },
            FunctionIr {
                name: bad,
                arity: 0,
                entry: Label(6),
            },
        ],
        instrs,
        offsets,
    );

    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();
    let head_ir = &module.functions[0];
    let (s, e) = function_instruction_range(&module, head_ir);
    let mut stack = vec![(head_ir.name, head_ir.arity)];
    // Unbounded budget == the S3d "native-callable" check (a native callee
    // may be any size, but must be pure + acyclic transitively).
    let mut budget = usize::MAX;
    let no_native = HashSet::new();
    let res = region_inlinable(
        &module,
        &label_map,
        &module.instructions[s..e],
        &mut stack,
        &mut budget,
        &no_native,
        true,
        false,
        &BifTable::new(),
    );
    assert_eq!(
        res,
        Err("Send"),
        "a Send two callees deep must reject the WHOLE region (transitive purity)"
    );

    // Sanity: the SAME tree without the impure op forms cleanly (proves the
    // rejection is caused by the impurity, not a structural walk bug).
    let mut instrs_ok = module.instructions.clone();
    // Replace the `Send` (index of bad's entry + 1) with a no-op Line.
    let bad_send_ip = *module.label_offsets.get(&Label(6)).expect("bad entry") + 1;
    assert!(matches!(instrs_ok[bad_send_ip], Instruction::Send));
    instrs_ok[bad_send_ip] = Instruction::Line { index: 0 };
    let module_ok = DreamModule::with_defaults(
        module.atom_image.clone(),
        module.name,
        module.functions.clone(),
        instrs_ok,
        module.label_offsets.clone(),
    );
    let label_map_ok: HashMap<u32, &FunctionIr> =
        module_ok.functions.iter().map(|f| (f.entry.0, f)).collect();
    let head_ok = &module_ok.functions[0];
    let (s2, e2) = function_instruction_range(&module_ok, head_ok);
    let mut stack2 = vec![(head_ok.name, head_ok.arity)];
    let mut budget2 = usize::MAX;
    assert_eq!(
        region_inlinable(
            &module_ok,
            &label_map_ok,
            &module_ok.instructions[s2..e2],
            &mut stack2,
            &mut budget2,
            &no_native,
            true,
            false,
            &BifTable::new(),
        ),
        Ok(()),
        "the impurity-free tree must form (the gate rejects impurity, not structure)"
    );
}

/// A process-dictionary BIF (`erlang:get/1`) is served by the interpreter's
/// pdict intercept, which reads the live process pdict. The JIT's
/// `shim_bif1` has only a `BifTable` handle (no process), so it would reach
/// the misroute stub and raise `error:dream_pdict_misroute`. The admission
/// gate must therefore reject any region containing a pdict BIF so it stays
/// interpreter-only. Regression: before the gate, an escript boot under
/// `unsafe-jit` emitted `dream_pdict_misroute` for `erlang:get/1` compiled
/// into an otherwise JIT-shaped leaf.
#[test]
fn region_gate_rejects_a_pdict_bif() {
    use dreamvm_ir::{LabelOffsets, Operand, Register};

    let bif_table = BifTable::new();
    let get1 = bif_table
        .lookup("erlang", "get", 1)
        .expect("erlang:get/1 is a registered BIF");

    let (image, [m, f]) = portable_atom_image(["pdictleaf", "lookup"]);

    // lookup/1: X0 = erlang:get(X0); return. A leaf (no Call), Tier-1 shaped
    // except the Bif1 targets a pdict BIF -- the gate must reject it.
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: f,
            arity: 1,
        },
        Instruction::Label { n: 2 }, // entry
        Instruction::Bif1 {
            fail: Label(0),
            bif: get1,
            a: Operand::Register(Register::X(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut offsets = LabelOffsets::new();
    for (i, ins) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = ins {
            offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        image,
        m,
        vec![FunctionIr {
            name: f,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );

    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();
    let head = &module.functions[0];
    let (s, e) = function_instruction_range(&module, head);
    let mut stack = vec![(head.name, head.arity)];
    let mut budget = usize::MAX;
    let no_native = HashSet::new();
    assert_eq!(
        region_inlinable(
            &module,
            &label_map,
            &module.instructions[s..e],
            &mut stack,
            &mut budget,
            &no_native,
            true,
            false,
            &bif_table,
        ),
        Err("Bif1-pdict"),
        "a leaf calling erlang:get/1 must stay interpreter-only (pdict intercept)"
    );
}

/// `Trim` renumbers Y registers in the interpreter (`op_trim` lowers
/// `y_top` by N so old Y(N..) becomes new Y(0..)), but the JIT used to
/// lower it as a NO-OP -- so a region that trims and then touches a Y
/// register read the WRONG slot natively (silent value divergence, a
/// BEAM-compat violation). The admission gate must reject any trimming
/// region so it stays interpreter-only. Regression for the latent leaf
/// mismatch found during the recursion-unwind Y-depth work (2026-07-02).
#[test]
fn region_gate_rejects_a_trimming_region() {
    use dreamvm_ir::{LabelOffsets, Operand, Register};

    let (image, [m, f]) = portable_atom_image(["trimleaf", "shifty"]);

    // shifty/1: allocate 2; Y1=X0; Y0=X0; trim 1; X0=Y0; deallocate 1;
    // return. Interp: after `trim 1`, Y0 IS the old Y1 -- the no-op JIT
    // lowering would read the old Y0 instead.
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: f,
            arity: 1,
        },
        Instruction::Label { n: 2 }, // entry
        Instruction::Allocate {
            stack_need: 2,
            live: 1,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(1),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        Instruction::Trim {
            words: 1,
            remaining: 1,
        },
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];
    let mut offsets = LabelOffsets::new();
    for (i, ins) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = ins {
            offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        image,
        m,
        vec![FunctionIr {
            name: f,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );

    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();
    let head = &module.functions[0];
    let (s, e) = function_instruction_range(&module, head);
    let mut stack = vec![(head.name, head.arity)];
    let mut budget = usize::MAX;
    let no_native = HashSet::new();
    assert_eq!(
        region_inlinable(
            &module,
            &label_map,
            &module.instructions[s..e],
            &mut stack,
            &mut budget,
            &no_native,
            true,
            false,
            &BifTable::new(),
        ),
        Err("Trim-y-renumber"),
        "a trimming region must stay interpreter-only (Y renumbering unmodelled)"
    );
}

#[test]
fn recursive_external_integer_admission_preserves_legacy_refusal() {
    let bifs = BifTable::new();
    let module = lowered_fixture_module("jit_retained_recursive", &bifs);
    for head in ["hold", "hold_pause", "hold_zero", "hold_zero_pause"] {
        let function = portable_function_named(&module, head, 2);
        assert!(recursion_scc(&module, function, &bifs).is_none(), "{head}");
        let (start, end) = function_instruction_range(&module, function);
        let members = HashSet::from([(function.entry.0, function.arity)]);
        assert_eq!(
            recursion_admit(&module, &module.instructions[start..end], &members, &bifs),
            Err("CallExt"),
            "the legacy emitter has no recursive external context: {head}"
        );
        let body = lower_execution_word_integer_body(&module, function, &bifs, CallConv::SystemV)
            .expect("actual integer emitter owns the external handoff");
        let (_, packet) = body
            .into_context_and_statepoints()
            .unwrap_or_else(|error| panic!("{head}/2 recursive external statepoints: {error:?}"));
        let call = module.instructions[start..end]
            .iter()
            .position(|instruction| matches!(instruction, Instruction::CallExt { .. }))
            .expect("real non-tail external call");
        let source = packet
            .sites()
            .iter()
            .find(|site| site.source().offset.index() == start + call)
            .expect("actual external source is sealed")
            .source();
        let action = packet
            .external_call(source)
            .expect("actual external action is sealed");
        if matches!(head, "hold_zero" | "hold_zero_pause") {
            assert!(matches!(&action.kind,
                dreamvm_ir::ControlFlowEdgeKind::CallReturn {
                    target: dreamvm_ir::CallTarget::External { target }
                } if target.arity == 0));
        }
    }
}
