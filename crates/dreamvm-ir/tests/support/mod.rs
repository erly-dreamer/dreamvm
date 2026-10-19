//! Builders for the synthetic `ModuleRepr` inputs the integration tests lower.
//!
//! Each test binary compiles this module separately and uses a subset.
#![allow(dead_code)]

pub mod lowering;

use dreamvm_loader::{BeamSourceIdentity, ModuleRepr, Opcode, Operand, PortableModuleLiteralImage};
use erly_beam_disasm::Instruction;
use erly_symbols::Atom;

/// An empty module named `name`: no atoms, functions, imports, or literals.
/// Fill the fields a test cares about with struct-update syntax.
pub fn empty_module_repr(name: Atom) -> ModuleRepr {
    ModuleRepr {
        source_identity: BeamSourceIdentity::Synthetic,
        name,
        atoms: Vec::new(),
        exports: Vec::new(),
        imports: Vec::new(),
        locals: Vec::new(),
        label_count: 1_000_000,
        functions: Vec::new(),
        lambdas: Vec::new(),
        type_chunk_version: None,
        literal_image: PortableModuleLiteralImage::new(Vec::new()),
        line_table: None,
        attributes: None,
        compile_info: None,
        md5: [0; 16],
        records: Vec::new(),
        debug_info: None,
    }
}

pub fn opcode(name: &'static str, num: u8, arity: u8) -> Opcode {
    Opcode {
        num,
        name,
        arity,
        deprecated: false,
    }
}

pub fn instr(op: Opcode, args: Vec<Operand>) -> Instruction {
    Instruction {
        op,
        args,
        location: None,
    }
}
