//! Portable atom-image closure checks for relocatable schema 10.

use dreamvm_ir::{BifResolver, lower};
use dreamvm_loader::{BeamSourceIdentity, ModuleRepr, PortableModuleLiteralImage};
use dreamvm_term::BifRef;
use erly_beam_disasm::{Function, Instruction, Opcode, Operand};
use erly_symbols::Atom;

struct NoBifs;

impl BifResolver for NoBifs {
    fn resolve_bif(&self, _module: &Atom, _function: &Atom, _arity: u32) -> Option<BifRef> {
        None
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

#[test]
fn lowering_adds_an_atom_hidden_in_nested_etf_to_the_complete_image() {
    let module_name = atom("closure_probe");
    let function_name = atom("run");
    let hidden = atom("hidden");
    let instruction = |name, num, args: Vec<Operand>| Instruction {
        op: Opcode {
            num,
            name,
            arity: u8::try_from(args.len()).unwrap(),
            deprecated: false,
        },
        args,
        location: None,
    };
    let repr = ModuleRepr {
        source_identity: BeamSourceIdentity::Synthetic,
        name: module_name.clone(),
        atoms: vec![module_name.clone(), function_name.clone()],
        exports: Vec::new(),
        imports: Vec::new(),
        locals: Vec::new(),
        functions: vec![Function {
            name: function_name.clone(),
            arity: 0,
            entry: 1,
            instructions: vec![
                instruction("label", 1, vec![Operand::U(1)]),
                instruction("return", 19, Vec::new()),
            ],
        }],
        lambdas: Vec::new(),
        type_chunk_version: None,
        literal_image: PortableModuleLiteralImage::new(vec![erly_etf::Term::Tuple(vec![
            erly_etf::Term::List {
                elements: vec![erly_etf::Term::Map(vec![(
                    erly_etf::Term::SmallInteger(1),
                    erly_etf::Term::Atom(hidden.clone()),
                )])],
                tail: Box::new(erly_etf::Term::Nil),
            },
        ])]),
        line_table: None,
        attributes: None,
        compile_info: None,
        md5: [0; 16],
        records: Vec::new(),
    };

    let module = lower(&repr, &NoBifs).unwrap();

    assert!(
        module.atom_image.locus_of(&hidden).is_some(),
        "lowering must close the portable image over atoms nested in ETF roots"
    );
}
