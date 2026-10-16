//! Builders and fixture loaders shared by the lowering and analysis test binaries.

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, Instruction, Label, ModuleAtomIndex, ModuleValue, PortableModuleAtomImage,
    PortableModuleTermRef, lower,
};
use dreamvm_loader::parse_beam;
use erly_beam_disasm::Instruction as DisasmInstruction;
use erly_symbols::Atom;

pub fn portable_etf<'a>(
    module: &'a DreamModule,
    value: &ModuleValue,
) -> Option<&'a erly_etf::Term> {
    let ModuleValue::Image(index) = value else {
        return None;
    };
    match module.literal_image.get(*index)? {
        PortableModuleTermRef::Etf(term) => Some(term),
        PortableModuleTermRef::LocalFun(_) => None,
    }
}

pub fn make_bif_table() -> BifTable {
    BifTable::new()
}

pub fn test_atom_image(names: &[&str]) -> (PortableModuleAtomImage, Vec<ModuleAtomIndex>) {
    let atoms = names
        .iter()
        .map(|name| Atom::from_utf8(name.as_bytes()).expect("valid test atom"))
        .collect::<Vec<_>>();
    let image = PortableModuleAtomImage::new(atoms.clone()).expect("unique test atom image");
    let loci = atoms
        .iter()
        .map(|atom| image.locus_of(atom).expect("test atom locus"))
        .collect();
    (image, loci)
}

// ---------------------------------------------------------------------------
// Helper: build a minimal ModuleRepr shell for constructed-input tests.
//
// The lowering pass only uses `module.functions`; we build a shell whose
// `functions` field contains the one function we want to test.
// ---------------------------------------------------------------------------

pub fn one_function_module(
    module_name: &str,
    func_name: &str,
    arity: u32,
    entry: u32,
    instructions: Vec<DisasmInstruction>,
) -> dreamvm_loader::ModuleRepr {
    use erly_beam_disasm::Function;
    use std::str::FromStr;

    dreamvm_loader::ModuleRepr {
        atoms: vec![
            Atom::from_str(module_name).unwrap(),
            Atom::from_str(func_name).unwrap(),
        ],
        functions: vec![Function {
            name: Atom::from_str(func_name).unwrap(),
            arity,
            entry,
            instructions,
        }],
        ..super::empty_module_repr(Atom::from_str(module_name).unwrap())
    }
}

pub fn lower_fixture(name: &str) -> DreamModule {
    let module = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .unwrap_or_else(|error| panic!("{name}.beam must parse: {error}"));
    lower(&module, &make_bif_table())
        .unwrap_or_else(|error| panic!("{name}.beam must lower: {error}"))
}

/// A module with one function `run/arity` entered at label 1, whose atoms
/// are `module_name` and `run`. `labels` maps label number to instruction index.
pub fn single_function_module(
    module_name: &str,
    arity: u32,
    instructions: Vec<Instruction>,
    labels: &[(u32, usize)],
) -> DreamModule {
    let (atom_image, loci) = test_atom_image(&[module_name, "run"]);
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    for &(label, offset) in labels {
        label_offsets.insert(Label(label), offset);
    }
    DreamModule::with_defaults(
        atom_image,
        loci[0],
        vec![dreamvm_ir::FunctionIr {
            name: loci[1],
            arity,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    )
}
