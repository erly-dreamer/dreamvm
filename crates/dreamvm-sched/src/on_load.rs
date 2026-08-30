//! VM-private ordinary-process coordinator for staged `-on_load` execution.
//!
//! The synthetic module is activated through the same direct CodeServer
//! transaction as other hidden runtime modules, then retained solely by the
//! Environment. It is absent from ModuleRegistry and every public code query.
//! Its bytecode catches the hook result only inside the coordinator process;
//! ordinary calls to `erlang:call_on_load_function/1` keep their native return
//! and exception behavior.

use std::sync::Arc;

use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, ModuleValue, Operand,
    PortableModuleAtomImage, Register,
};

use crate::Scheduler;

pub(crate) const COORDINATOR_MODULE: &str = "dreamvm_on_load_coordinator";
pub(crate) const COORDINATOR_RUN: &str = "run";
pub(crate) const COORDINATOR_RECOVER: &str = "recover_failed";
pub(crate) const COORDINATOR_FINISH: &str = "finish";

fn build_on_load_coordinator_module() -> DreamModule {
    let canonical = |name: &str| {
        name.parse::<erly_symbols::Atom>()
            .expect("the fixed on-load coordinator name is a canonical atom")
    };
    let module_name = canonical(COORDINATOR_MODULE);
    let run_name = canonical(COORDINATOR_RUN);
    let recover_name = canonical(COORDINATOR_RECOVER);
    let finish_name = canonical(COORDINATOR_FINISH);
    let erlang_name = canonical("erlang");
    let call_name = canonical("call_on_load_function");
    let failed_name = canonical("failed");
    let atom_image = PortableModuleAtomImage::new(vec![
        module_name.clone(),
        run_name.clone(),
        recover_name.clone(),
        finish_name.clone(),
        erlang_name.clone(),
        call_name.clone(),
        failed_name.clone(),
    ])
    .expect("the fixed coordinator atom image contains unique identities");
    let locus = |atom: &erly_symbols::Atom| {
        atom_image
            .locus_of(atom)
            .expect("the coordinator atom belongs to its image")
    };
    let module_locus = locus(&module_name);
    let run_locus = locus(&run_name);
    let recover_locus = locus(&recover_name);
    let finish_locus = locus(&finish_name);
    let erlang_locus = locus(&erlang_name);
    let call_locus = locus(&call_name);
    let failed_locus = locus(&failed_name);
    let finish = ExtFunc {
        module: module_locus,
        function: finish_locus,
        arity: 2,
        bif_slot: None,
    };
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 2,
            live: 1,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        Instruction::Catch {
            y: 1,
            fail: Label(2),
        },
        Instruction::CallExt {
            arity: 1,
            dest: ExtFunc {
                module: erlang_locus,
                function: call_locus,
                arity: 1,
                bif_slot: None,
            },
        },
        Instruction::CatchEnd { y: 1 },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(1),
        },
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 2 },
        Instruction::CallExt {
            arity: 2,
            dest: finish.clone(),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::CatchEnd { y: 1 },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(1),
        },
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 2 },
        Instruction::CallExt {
            arity: 2,
            dest: finish,
        },
        Instruction::Return,
        Instruction::Label { n: 3 },
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Atom(failed_locus))),
            dst: Register::X(1),
        },
        Instruction::CallExt {
            arity: 2,
            dest: ExtFunc {
                module: module_locus,
                function: finish_locus,
                arity: 2,
                bif_slot: None,
            },
        },
        Instruction::Return,
    ];
    let mut label_offsets = LabelOffsets::new();
    for (offset, instruction) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instruction {
            label_offsets.insert(Label(*n), offset);
        }
    }

    DreamModule::with_defaults(
        atom_image,
        module_locus,
        vec![
            FunctionIr {
                name: run_locus,
                arity: 1,
                entry: Label(1),
            },
            FunctionIr {
                name: recover_locus,
                arity: 1,
                entry: Label(3),
            },
        ],
        instructions,
        label_offsets,
    )
}

pub(crate) fn install_on_load_coordinator_module(sched: &mut Scheduler) {
    let module = Arc::new(build_on_load_coordinator_module());
    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    let activated = sched
        .env
        .code_server
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .activate_default_direct(module)
        .expect("the fixed on-load coordinator activates in its VM");

    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    let activated = {
        let info = module.loaded_info();
        let mut claim = {
            let mut server = sched
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            server
                .reserve_module_activation(module, info, None)
                .expect("the fresh VM reserves its hidden on-load coordinator")
        };
        claim
            .prepare_activation(sched.kernel.state().term_domain_lease())
            .expect("the fixed on-load coordinator activates in its VM");
        let candidate = claim
            .into_prepared()
            .expect("coordinator activation produces a prepared candidate");
        sched
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .complete_activated_direct(candidate)
            .unwrap_or_else(|rejection| {
                panic!(
                    "the exact coordinator candidate must complete: {}",
                    rejection.error()
                )
            })
    };
    sched
        .env
        .install_on_load_coordinator_module(activated)
        .unwrap_or_else(|_| panic!("the hidden on-load coordinator is installed exactly once"));
}

#[cfg(all(
    test,
    feature = "term-heap-kernel-migration",
    target_pointer_width = "64"
))]
mod tests {
    use super::*;

    #[test]
    fn failed_recovery_literal_is_a_portable_module_atom_coordinate() {
        let module = build_on_load_coordinator_module();
        let failed = module
            .instructions
            .iter()
            .filter_map(|instruction| match instruction {
                Instruction::Move {
                    src: Operand::Literal(value),
                    ..
                } => match value.as_ref() {
                    ModuleValue::Atom(index) => module.atom(*index),
                    _ => None,
                },
                _ => None,
            })
            .find(|atom| atom.as_str() == "failed")
            .expect("the recovery entry retains its failed atom in the module image");
        assert_eq!(failed.as_str(), "failed");
    }
}
