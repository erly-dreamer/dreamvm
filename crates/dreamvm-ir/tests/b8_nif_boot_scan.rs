//! B8 boot-scan: the `-nifs([...])` native-intercept the lower pass runs on
//! EVERY module load must not impose a per-module scan cost that grows with the
//! module (or with the number of registered NIFs). It is O(functions) with O(1)
//! per function: the boot dispatch table is built once (`BifTable::new` walks
//! the linker inventory a single time into a hashmap), and per function the
//! intercept does a bounded `first_body_instruction_index` probe from THAT
//! function's own start (`lower.rs`: `func_start`). Only when the first body
//! instruction is `NifStart` does it perform exactly one O(1)
//! `resolve_nif_intercept` hashmap
//! lookup.
//!
//! This test makes the "no per-module scan" property observable: a counting
//! `BifResolver` records every local-NIF consult while lowering a module
//! that has ONE `-nifs`-shaped function plus a growing tail of ordinary
//! (call-free) functions. The consult count stays fixed at one -- the single
//! NIF function -- no matter how many other functions precede or follow it. A
//! regression that reintroduced a per-function full-module or full-inventory
//! re-scan would make the count grow with the filler tail and trip this.

use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, Instruction, lower};
use dreamvm_loader::{Opcode, Operand as DisasmOperand};
use dreamvm_term::{AtomIndex, BifRef, BifResolver};
use erly_beam_disasm::{Function, Instruction as DisasmInstruction};
use erly_symbols::Atom;

// --- minimal lowering harness (mirrors lower_tests.rs) ---------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn opcode(name: &'static str, num: u8, arity: u8) -> Opcode {
    Opcode {
        num,
        name,
        arity,
        deprecated: false,
    }
}

fn instr(op: Opcode, args: Vec<DisasmOperand>) -> DisasmInstruction {
    DisasmInstruction {
        op,
        args,
        location: None,
    }
}

// --- counting resolver -----------------------------------------------------

/// Wraps the real boot `BifTable` and tallies every `resolve_bif` consult, so a
/// test can assert HOW MANY times the lower pass touched the resolver.
struct CountingResolver {
    inner: BifTable,
    consults: AtomicUsize,
}

impl CountingResolver {
    fn new() -> Self {
        Self {
            inner: BifTable::new(),
            consults: AtomicUsize::new(0),
        }
    }
    fn consults(&self) -> usize {
        self.consults.load(Ordering::Relaxed)
    }
}

impl BifResolver for CountingResolver {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.consults.fetch_add(1, Ordering::Relaxed);
        self.inner.resolve_bif(module, function, arity)
    }
    // resolve_static_bif / resolve_process_bif_index keep the trait defaults
    // (None); the call-free functions below never reach the call_ext caching
    // that would use them, so they stay out of the consult count.
}

/// Resolver that exposes one body only to local NIF-stub binding.
struct PrivateNifResolver;

impl BifResolver for PrivateNifResolver {
    fn resolve_bif(&self, _module: &Atom, _function: &Atom, _arity: u32) -> Option<BifRef> {
        None
    }

    fn resolve_nif_intercept(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        (module.as_str() == "erlang" && function.as_str() == "length" && arity == 1)
            .then(|| BifRef::new(42))
    }
}

// --- module builders -------------------------------------------------------

/// One `-nifs`-shaped function whose first body instruction is `nif_start`,
/// resolving to a real registered BIF (`erlang:length/1`) so the intercept
/// rewrites it, followed by `n_fillers` ordinary call-free functions. Labels are
/// module-global, so each function gets its own pair.
fn nif_plus_fillers(n_fillers: usize) -> dreamvm_loader::ModuleRepr {
    let module = Atom::from_str("erlang").unwrap();

    // NIF function: labels 1,2; entry 2. `erlang:length/1` is a resolvable MFA
    // used purely to drive the intercept's `resolve_bif` -> rewrite path.
    let mut functions = vec![Function {
        name: Atom::from_str("length").unwrap(),
        arity: 1,
        entry: 2,
        instructions: vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(module.clone())),
                    DisasmOperand::Atom(Some(Atom::from_str("length").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(opcode("nif_start", 153, 0), vec![]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    }];

    for i in 0..n_fillers {
        let l1 = 3 + 2 * i as u32;
        let l2 = l1 + 1;
        let name = Atom::from_str(&format!("filler_{i}")).unwrap();
        functions.push(Function {
            name: name.clone(),
            arity: 0,
            entry: l2,
            instructions: vec![
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(l1 as u64)]),
                instr(
                    opcode("func_info", 2, 3),
                    vec![
                        DisasmOperand::Atom(Some(module.clone())),
                        DisasmOperand::Atom(Some(name)),
                        DisasmOperand::U(0),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(l2 as u64)]),
                instr(opcode("return", 19, 0), vec![]),
            ],
        });
    }

    dreamvm_loader::ModuleRepr {
        source_identity: dreamvm_loader::BeamSourceIdentity::Synthetic,
        name: module,
        atoms: vec![],
        exports: vec![],
        imports: vec![],
        locals: vec![],
        functions,
        lambdas: vec![],
        type_chunk_version: None,
        literals: vec![],
        line_table: None,
        attributes: None,
        compile_info: None,
        md5: [0u8; 16],
        records: vec![],
    }
}

#[test]
fn nif_intercept_consult_count_is_independent_of_module_size() {
    let table = AtomTable::default();
    let lowerer = TableLowerer(&table);

    let mut counts = Vec::new();
    for n_fillers in [1usize, 8, 64, 512] {
        let resolver = CountingResolver::new();
        let module = nif_plus_fillers(n_fillers);
        let dm = lower(&module, &lowerer, &resolver).expect("lower must succeed");

        // Functional: the single NIF function was intercepted (proves the
        // resolve_bif consult actually happened and fired the rewrite).
        let intercepts = dm
            .instructions
            .iter()
            .filter(|i| matches!(i, Instruction::NifStartBifIntercept { .. }))
            .count();
        assert_eq!(intercepts, 1, "the one NIF function must be intercepted");

        counts.push(resolver.consults());
    }

    // Structural: the resolver was consulted exactly once (the single NIF
    // function) at EVERY module size. If any per-function full-module or
    // full-inventory re-scan crept in, the consult count would grow with the
    // filler tail.
    assert!(
        counts.iter().all(|&c| c == 1),
        "resolve_bif consults must stay fixed at 1 across module sizes, got {counts:?}"
    );
}

#[test]
fn local_nif_binding_does_not_require_external_mfa_visibility() {
    let table = AtomTable::default();
    let module = nif_plus_fillers(0);
    let dm = lower(&module, &TableLowerer(&table), &PrivateNifResolver)
        .expect("private local NIF must lower");

    assert!(matches!(
        dm.instructions.get(3),
        Some(Instruction::NifStartBifIntercept { bif, arity: 1 })
            if *bif == BifRef::new(42)
    ));
    assert_eq!(
        PrivateNifResolver.resolve_bif(
            &Atom::from_str("erlang").unwrap(),
            &Atom::from_str("length").unwrap(),
            1,
        ),
        None,
        "external MFA lookup remains unavailable"
    );
}
