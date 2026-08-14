//! Relocatable IR checks over a real fixture built by the pinned BEAM toolchain.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    AtomLowerer, BsConstructSegment, BsFieldFlags, BsMatchCommand, DreamModule, ExtFunc, FReg,
    FactBound, FunctionIr, Instruction, Label, LabelOffsets, MakeFun3Args, Operand, OperandRole,
    OperandTypeFact, RecordDef, RecordFieldDef, RecordingAtomLowerer, Register,
    RelocatableDecodeLimits, TypeFactKind, decode_relocatable_module, encode_relocatable_module,
    lower, prepare_relocatable_module,
};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, BifRef, BifResolver, BifSymbolizer, OffHeapTerm, Term};
use erly_beam_disasm::{Function as DisasmFunction, Instruction as DisasmInstruction, Lambda};
use erly_symbols::{Atom, Mfa};

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("fixture atoms fit the test table")
    }
}

struct CorpusBifs;

impl BifResolver for CorpusBifs {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        ((module.as_str() == "erlang" && function.as_str() == "+" && arity == 2)
            || (module.as_str() == "sample" && function.as_str() == "run" && arity == 0))
            .then(|| BifRef::new(7))
    }
}

impl BifSymbolizer for CorpusBifs {
    fn symbolize_bif(&self, bif: BifRef) -> Option<Mfa> {
        (bif == BifRef::new(7)).then(|| Mfa::new(atom("erlang"), atom("+"), 2))
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid corpus atom")
}

fn indexed(name: &str, index: u32) -> AtomIndex {
    AtomIndex::pack(atom(name), index, 0)
}

fn off(term: Term) -> OffHeapTerm {
    OffHeapTerm::detach(&term)
}

fn schema_local_fun_declarations() -> dreamvm_ir::LocalFunDeclarations {
    let module = atom("sample");
    let function = atom("run");
    let label = DisasmInstruction {
        op: erly_beam_disasm::Opcode {
            num: 1,
            name: "label",
            arity: 1,
            deprecated: false,
        },
        args: vec![erly_beam_disasm::Operand::U(1)],
        location: None,
    };
    let repr = dreamvm_loader::ModuleRepr {
        source_identity: dreamvm_loader::BeamSourceIdentity::Synthetic,
        name: module.clone(),
        atoms: vec![module.clone(), function.clone()],
        exports: Vec::new(),
        imports: Vec::new(),
        locals: Vec::new(),
        functions: vec![DisasmFunction {
            name: function.clone(),
            arity: 0,
            entry: 1,
            instructions: vec![label],
        }],
        lambdas: vec![Lambda {
            module,
            function,
            arity: 1,
            label: 1,
            index: 2,
            old_index: 0,
            num_free: 1,
            old_uniq: 3,
        }],
        type_chunk_version: None,
        literals: Vec::new(),
        line_table: None,
        attributes: None,
        compile_info: None,
        md5: [0; 16],
        records: Vec::new(),
    };
    let atoms = AtomTable::default();
    lower(&repr, &TableLowerer(&atoms), &BifTable::new())
        .expect("lower the private schema declaration fixture")
        .metadata
        .local_funs
}

/// One deliberately audited instance of every schema-bearing wire shape.
///
/// The encoder's exhaustive match makes a new enum variant fail compilation;
/// this corpus then has to be extended before its exact count can pass again.
/// `NifStart` and `NifStartBifIntercept` deliberately share one persistent
/// marker and have focused live-rebinding coverage in `relocatable.rs`.
#[allow(clippy::too_many_lines)]
fn every_instruction_variant() -> Vec<Instruction> {
    let module = indexed("sample", 0);
    let function = indexed("run", 1);
    let tag = indexed("tag", 6);
    let bif = BifRef::new(7);
    let fail = Label(1);
    let x0 = Register::X(0);
    let x1 = Register::X(1);
    let y0 = Register::Y(0);
    let reg = || Operand::Register(x0);
    let lit = || Operand::Literal(off(Term::from(17_i64)));
    let ext = || ExtFunc::new(indexed("extmod", 2), indexed("extfun", 3), 1);
    let flags = BsFieldFlags {
        little: true,
        signed: true,
        native: false,
    };
    let commands = vec![
        BsMatchCommand::NeverMatches,
        BsMatchCommand::EnsureAtLeast { size: 8, unit: 1 },
        BsMatchCommand::EnsureExactly { stride: 16 },
        BsMatchCommand::Integer {
            live: 1,
            flags,
            size: 8,
            unit: 1,
            dst: x0,
        },
        BsMatchCommand::Binary {
            live: 1,
            flags,
            size: Some(8),
            unit: 1,
            dst: x1,
        },
        BsMatchCommand::Eq { bits: 8, value: -1 },
        BsMatchCommand::Skip { stride: 8 },
        BsMatchCommand::GetTail {
            live: 1,
            unit: 8,
            dst: x0,
        },
        BsMatchCommand::Utf8 {
            live: 1,
            flags,
            dst: x0,
        },
        BsMatchCommand::Utf16 {
            live: 1,
            flags,
            dst: x0,
        },
        BsMatchCommand::Utf32 {
            live: 1,
            flags,
            dst: x0,
        },
    ];
    let segments = vec![
        BsConstructSegment::Integer {
            seg: 1,
            flags,
            size: lit(),
            unit: 1,
            value: reg(),
        },
        BsConstructSegment::Binary {
            seg: 2,
            size: Some(lit()),
            unit: 8,
            value: reg(),
        },
        BsConstructSegment::Utf8 {
            seg: 3,
            value: reg(),
        },
        BsConstructSegment::Utf16 {
            seg: 4,
            flags,
            value: reg(),
        },
        BsConstructSegment::Utf32 {
            seg: 5,
            flags,
            value: reg(),
        },
        BsConstructSegment::Float {
            seg: 6,
            flags,
            size: lit(),
            unit: 1,
            value: reg(),
        },
        BsConstructSegment::String {
            seg: 7,
            bytes: vec![1, 2, 3],
        },
        BsConstructSegment::Append {
            seg: 8,
            value: reg(),
            unit: 8,
            private: true,
        },
    ];

    vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module.clone(),
            function: function.clone(),
            arity: 0,
        },
        Instruction::Line { index: 1 },
        Instruction::NifStart,
        Instruction::OnLoad,
        Instruction::Move {
            src: lit(),
            dst: x0,
        },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        Instruction::AllocateHeap {
            stack_need: 1,
            heap_need: 2,
            live: 1,
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
        Instruction::Call {
            arity: 0,
            label: fail,
        },
        Instruction::CallOnly {
            arity: 0,
            label: fail,
        },
        Instruction::CallExt {
            arity: 1,
            dest: ext(),
        },
        Instruction::CallExtOnly {
            arity: 1,
            dest: ext(),
        },
        Instruction::IsEqExact {
            fail,
            a: reg(),
            b: lit(),
        },
        Instruction::IsGe {
            fail,
            a: reg(),
            b: lit(),
        },
        Instruction::IsLt {
            fail,
            a: reg(),
            b: lit(),
        },
        Instruction::IsInteger { fail, src: reg() },
        Instruction::IsAtom { fail, src: reg() },
        Instruction::GcBif2 {
            fail,
            live: 1,
            bif,
            a: reg(),
            b: lit(),
            dst: x0,
        },
        Instruction::GcBif1 {
            fail,
            live: 1,
            bif,
            a: reg(),
            dst: x0,
        },
        Instruction::GcBif3 {
            fail,
            live: 1,
            bif,
            a: reg(),
            b: lit(),
            c: reg(),
            dst: x0,
        },
        Instruction::Bif2 {
            fail,
            bif,
            a: reg(),
            b: lit(),
            dst: x0,
        },
        Instruction::Bif1 {
            fail,
            bif,
            a: reg(),
            dst: x0,
        },
        Instruction::Bif3 {
            fail,
            bif,
            a: reg(),
            b: lit(),
            c: reg(),
            dst: x0,
        },
        Instruction::Bif0 {
            dest: ext(),
            dst: x0,
        },
        Instruction::SelectVal {
            src: reg(),
            fail,
            cases: vec![(off(Term::from(1_i64)), fail)],
        },
        Instruction::PutList {
            head: lit(),
            tail: reg(),
            dst: x0,
        },
        Instruction::PutTuple {
            dst: x0,
            elements: vec![lit(), reg()],
        },
        Instruction::GetTupleElement {
            src: reg(),
            index: 1,
            dst: x0,
        },
        Instruction::IsTaggedTuple {
            fail,
            src: reg(),
            arity: 2,
            tag,
        },
        Instruction::IsPid { fail, src: reg() },
        Instruction::IsList { fail, src: reg() },
        Instruction::IsNil { fail, src: reg() },
        Instruction::IsAnyNativeRecord { fail, src: reg() },
        Instruction::IsNativeRecord {
            fail,
            rec: reg(),
            module: lit(),
            name: reg(),
        },
        Instruction::GetRecordElements {
            fail,
            rec: reg(),
            elements: vec![(lit(), x0)],
        },
        Instruction::IsRecordAccessible {
            fail,
            rec: reg(),
            scope: lit(),
        },
        Instruction::GetRecordField {
            fail,
            rec: reg(),
            id: lit(),
            field: reg(),
            dst: x0,
        },
        Instruction::PutRecord {
            fail,
            id: lit(),
            src: reg(),
            dst: x0,
            live: 1,
            updates: vec![(lit(), reg())],
        },
        Instruction::Swap { a: x0, b: y0 },
        Instruction::TestHeap {
            heap_need: 3,
            live: 1,
        },
        Instruction::InitYregs { regs: vec![0, 2] },
        Instruction::Send,
        Instruction::LoopRec { fail, dst: x0 },
        Instruction::LoopRecEnd { start: fail },
        Instruction::RemoveMessage,
        Instruction::Wait { start: fail },
        Instruction::Jump { label: fail },
        Instruction::CaseEnd { src: reg() },
        Instruction::GetHd {
            src: reg(),
            dst: x0,
        },
        Instruction::GetTl {
            src: reg(),
            dst: x0,
        },
        Instruction::GetList {
            src: reg(),
            hd: x0,
            tl: x1,
        },
        Instruction::GetMapElements {
            fail,
            src: reg(),
            pairs: vec![(lit(), x0)],
        },
        Instruction::HasMapFields {
            fail,
            src: reg(),
            keys: vec![lit()],
        },
        Instruction::PutMapAssoc {
            fail,
            src: reg(),
            dst: x0,
            live: 1,
            pairs: vec![(lit(), reg())],
        },
        Instruction::PutMapExact {
            fail,
            src: reg(),
            dst: x0,
            live: 1,
            pairs: vec![(lit(), reg())],
        },
        Instruction::IsMap { fail, src: reg() },
        Instruction::IsTuple { fail, src: reg() },
        Instruction::SelectTupleArity {
            src: reg(),
            fail,
            cases: vec![(2, fail)],
        },
        Instruction::Trim {
            words: 1,
            remaining: 2,
        },
        Instruction::UpdateRecord {
            size: 3,
            src: reg(),
            dst: x0,
            updates: vec![(1, lit())],
        },
        Instruction::WaitTimeout {
            start: fail,
            timeout: lit(),
        },
        Instruction::Timeout,
        Instruction::IsNonemptyList { fail, src: reg() },
        Instruction::BadRecord { src: reg() },
        Instruction::Catch { y: 0, fail },
        Instruction::CatchEnd { y: 0 },
        Instruction::Try { y: 0, fail },
        Instruction::TryCase { y: 0 },
        Instruction::TryEnd { y: 0 },
        Instruction::Raise {
            trace: reg(),
            reason: lit(),
        },
        Instruction::MakeFun3(Box::new(MakeFun3Args {
            module: module.clone(),
            function: function.clone(),
            arity: 0,
            fun_label: 1,
            num_free: 1,
            dst: x0,
            env: vec![reg()],
            index: 2,
            old_index: 0,
            old_uniq: 3,
        })),
        Instruction::CallFun { arity: 1 },
        Instruction::CallFun2 {
            arity: 1,
            fun_reg: x0,
        },
        Instruction::CallFunLast {
            arity: 1,
            dealloc: 1,
        },
        Instruction::CallFun2Last {
            arity: 1,
            fun_reg: x0,
            dealloc: 1,
        },
        Instruction::Apply { arity: 1 },
        Instruction::ApplyLast {
            arity: 1,
            dealloc: 1,
        },
        Instruction::TestArity {
            fail,
            src: reg(),
            arity: 2,
        },
        Instruction::RecvMarkerReserve { dst: x0 },
        Instruction::RecvMarkerBind {
            marker: x0,
            reference: x1,
        },
        Instruction::RecvMarkerClear { reference: x0 },
        Instruction::RecvMarkerUse { reference: x0 },
        Instruction::BsStartMatch4 {
            mode: dreamvm_ir::BsStartMode::NoFail,
            live: 1,
            src: reg(),
            dst: x0,
        },
        Instruction::BsGetTail {
            src: reg(),
            dst: x0,
            live: 1,
        },
        Instruction::BsMatch {
            fail,
            ctx: reg(),
            commands,
        },
        Instruction::BsSkipBits2 {
            fail,
            ms: reg(),
            size: lit(),
            unit: 1,
        },
        Instruction::BsTestTail2 {
            fail,
            ms: reg(),
            bits: 8,
        },
        Instruction::BsMatchString {
            fail,
            ms: reg(),
            bits: 16,
            string: vec![1, 2],
        },
        Instruction::BsGetInteger2 {
            fail,
            ms: reg(),
            live: 1,
            size: lit(),
            unit: 1,
            flags,
            dst: x0,
        },
        Instruction::BsGetFloat2 {
            fail,
            ms: reg(),
            live: 1,
            size: lit(),
            unit: 1,
            flags,
            dst: x0,
        },
        Instruction::BsGetBinary2 {
            fail,
            ms: reg(),
            live: 1,
            size: lit(),
            size_all: true,
            unit: 8,
            flags,
            dst: x0,
        },
        Instruction::BsStartMatch3 {
            mode: dreamvm_ir::BsStartMode::Resume,
            src: reg(),
            live: 1,
            dst: x0,
        },
        Instruction::BsGetPosition {
            ctx: reg(),
            dst: x0,
            live: 1,
        },
        Instruction::BsSetPosition {
            ctx: reg(),
            pos: lit(),
        },
        Instruction::BsCreateBin {
            fail,
            alloc: 1,
            live: 1,
            unit: 8,
            dst: x0,
            segments,
        },
        Instruction::BsGetUtf8 {
            fail,
            ms: reg(),
            dst: x0,
        },
        Instruction::BsGetUtf16 {
            fail,
            ms: reg(),
            flags,
            dst: x0,
        },
        Instruction::BsGetUtf32 {
            fail,
            ms: reg(),
            flags,
            dst: x0,
        },
        Instruction::BsSkipUtf8 { fail, ms: reg() },
        Instruction::BsSkipUtf16 {
            fail,
            ms: reg(),
            flags,
        },
        Instruction::BsSkipUtf32 {
            fail,
            ms: reg(),
            flags,
        },
        Instruction::BsInitWritable,
        Instruction::Fconv {
            src: reg(),
            dst: FReg(0),
        },
        Instruction::FmoveToFReg {
            src: reg(),
            dst: FReg(1),
        },
        Instruction::FmoveFromFReg {
            src: FReg(0),
            dst: x0,
        },
        Instruction::Fadd {
            fail,
            a: FReg(0),
            b: FReg(1),
            dst: FReg(2),
        },
        Instruction::Fsub {
            fail,
            a: FReg(0),
            b: FReg(1),
            dst: FReg(2),
        },
        Instruction::Fmul {
            fail,
            a: FReg(0),
            b: FReg(1),
            dst: FReg(2),
        },
        Instruction::Fdiv {
            fail,
            a: FReg(0),
            b: FReg(1),
            dst: FReg(2),
        },
        Instruction::Fnegate {
            fail,
            src: FReg(0),
            dst: FReg(1),
        },
        Instruction::IsNeExact {
            fail,
            a: reg(),
            b: lit(),
        },
        Instruction::IsEq {
            fail,
            a: reg(),
            b: lit(),
        },
        Instruction::IsNe {
            fail,
            a: reg(),
            b: lit(),
        },
        Instruction::IsFloat { fail, src: reg() },
        Instruction::IsNumber { fail, src: reg() },
        Instruction::IsReference { fail, src: reg() },
        Instruction::IsPort { fail, src: reg() },
        Instruction::IsBinary { fail, src: reg() },
        Instruction::IsFunction { fail, src: reg() },
        Instruction::IsFunction2 {
            fail,
            src: reg(),
            arity: lit(),
        },
        Instruction::IsBoolean { fail, src: reg() },
        Instruction::Badmatch { src: reg() },
        Instruction::RawRaise,
        Instruction::BuildStacktrace,
        Instruction::IsBitstring { fail, src: reg() },
        Instruction::TryCaseEnd { src: reg() },
        Instruction::IfEnd,
    ]
}

#[test]
fn pinned_beam_roundtrips_deterministically_across_atom_tables() {
    let source = dreamvm_test_fixtures::fixture_bytes("factorial");
    let repr = parse_beam(source).expect("parse pinned factorial fixture");
    let source_identity = repr.source_identity;
    let source_atoms = AtomTable::default();
    let source_lowerer = TableLowerer(&source_atoms);
    let recording = RecordingAtomLowerer::new(&source_lowerer);
    let bifs = BifTable::new();
    let module = lower(&repr, &recording, &bifs).expect("lower pinned factorial fixture");
    let source_execution = module
        .analyze_functions()
        .expect("source functions analyze")
        .iter()
        .map(|facts| facts.compiler_execution_ir())
        .collect::<Vec<_>>();
    let plan = recording.plan();

    let first = encode_relocatable_module(&module, &plan, &bifs).expect("encode lowered fixture");
    let second = encode_relocatable_module(&module, &plan, &bifs).expect("repeat encoding");
    assert_eq!(
        first, second,
        "encoding must be byte-for-byte deterministic"
    );

    let target_atoms = AtomTable::default();
    // Shift the target table's admission order to prove the bytes carry names,
    // not one VM table's admission state. The process-wide registry may reuse
    // an already assigned packed index for the same canonical atom.
    target_atoms.intern("unrelated_before_replay").unwrap();
    let target_lowerer = TableLowerer(&target_atoms);
    let atoms_before_prepare = target_atoms.len();
    let prepared = prepare_relocatable_module(
        &first,
        &bifs,
        source_identity,
        true,
        RelocatableDecodeLimits::default(),
    )
    .expect("symbolically prepare fixture");
    assert_eq!(
        target_atoms.len(),
        atoms_before_prepare,
        "symbolic preparation must not touch the live atom table"
    );
    assert_eq!(prepared.atom_plan(), &plan);
    assert_eq!(prepared.loaded_info(), &repr.loaded_info());
    let decoded = prepared
        .bind(&target_lowerer, &bifs)
        .expect("bind fixture into a different atom table");

    assert_eq!(decoded.module.name.atom(), module.name.atom());
    assert_eq!(decoded.module.functions, module.functions);
    assert_eq!(decoded.module.instructions, module.instructions);
    assert_eq!(decoded.module.metadata.source_identity, source_identity);
    assert_eq!(decoded.module.metadata.md5, module.metadata.md5);

    let decoded_execution = decoded
        .module
        .analyze_functions()
        .expect("rebound functions analyze")
        .iter()
        .map(|facts| facts.compiler_execution_ir())
        .collect::<Vec<_>>();
    assert_eq!(decoded_execution, source_execution);
    for execution in &source_execution {
        execution
            .bind(&decoded.module)
            .expect("source-stable compiler view binds to rebound module material");
    }

    let rebound = encode_relocatable_module(&decoded.module, &decoded.atom_plan, &bifs)
        .expect("re-encode rebound fixture");
    assert_eq!(
        rebound, first,
        "packed atom indices and rebuilt caches are omitted"
    );
}

#[test]
fn relocatable_roundtrip_retains_atomic_tail_call_lowering_provenance() {
    let source = dreamvm_test_fixtures::fixture_bytes("otp/application_controller");
    let repr = parse_beam(source).expect("parse pinned application_controller fixture");
    let source_atoms = AtomTable::default();
    let source_lowerer = TableLowerer(&source_atoms);
    let recording = RecordingAtomLowerer::new(&source_lowerer);
    let bifs = BifTable::new();
    let module = lower(&repr, &recording, &bifs).expect("lower application_controller fixture");
    let function = module
        .functions
        .iter()
        .find(|function| function.name.atom().as_str() == "-load/2-fun-0-" && function.arity == 2)
        .expect("fixture contains the no-return tail-call function");
    let source_facts = module
        .analyze_function(function)
        .expect("source facts analyze");
    assert_eq!(source_facts.unresolved_outcomes().len(), 1);

    let payload = encode_relocatable_module(&module, &recording.plan(), &bifs)
        .expect("encode application_controller fixture");
    let target_atoms = AtomTable::default();
    let decoded = decode_relocatable_module(
        &payload,
        &TableLowerer(&target_atoms),
        &bifs,
        repr.source_identity,
        true,
        RelocatableDecodeLimits::default(),
    )
    .expect("decode application_controller fixture");
    let rebound_function = decoded
        .module
        .functions
        .iter()
        .find(|function| function.name.atom().as_str() == "-load/2-fun-0-" && function.arity == 2)
        .expect("rebound function exists");
    let rebound_facts = decoded
        .module
        .analyze_function(rebound_function)
        .expect("rebound facts analyze");
    assert_eq!(
        rebound_facts.unresolved_outcomes(),
        source_facts.unresolved_outcomes()
    );
}

#[test]
fn prepared_payload_reports_compiler_emitted_on_load_without_live_admission() {
    let source = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    let repr = parse_beam(source).expect("parse pinned on_load fixture");
    let atoms = AtomTable::default();
    let lowerer = TableLowerer(&atoms);
    let recording = RecordingAtomLowerer::new(&lowerer);
    let bifs = BifTable::new();
    let module = lower(&repr, &recording, &bifs).expect("lower pinned on_load fixture");
    let payload = encode_relocatable_module(&module, &recording.plan(), &bifs)
        .expect("encode pinned on_load fixture");

    let target_atoms = AtomTable::default();
    let before = target_atoms.len();
    let prepared = prepare_relocatable_module(
        &payload,
        &bifs,
        repr.source_identity,
        true,
        RelocatableDecodeLimits::default(),
    )
    .expect("symbolically prepare on_load fixture");

    assert_eq!(prepared.loaded_info(), &repr.loaded_info());
    assert_eq!(target_atoms.len(), before);
}

#[test]
fn every_schema_variant_roundtrips_with_metadata_and_facts() {
    let instructions = every_instruction_variant();
    assert_eq!(
        instructions.len(),
        129,
        "audit every current persistent Instruction shape"
    );
    assert_eq!(
        instructions
            .iter()
            .filter(|instruction| matches!(instruction, Instruction::MakeFun3(_)))
            .count(),
        1,
        "schema tag 74 stays represented exactly once"
    );
    let mut labels = LabelOffsets::new();
    labels.insert(Label(1), 0);
    let mut module = DreamModule::with_defaults(
        indexed("sample", 0),
        vec![FunctionIr {
            name: indexed("run", 1),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let literal_atom = indexed("literal_atom", 7);
    module.imports = vec![(indexed("import_mod", 10), indexed("import_fun", 11), 3)];
    module.metadata.exports = vec![(indexed("run", 1), 0)];
    module.metadata.attributes = Some(off(Term::atom_indexed(literal_atom.clone())));
    module.metadata.compile = Some(off(Term::from(29_i64)));
    module.metadata.md5 = [0x5a; 16];
    module.metadata.local_funs = schema_local_fun_declarations();
    module.line_map.push(2, "sample.erl", 11);
    let facts = [
        (
            OperandRole::A,
            TypeFactKind::SmallInteger,
            FactBound::Finite(-1),
            FactBound::Finite(1),
        ),
        (
            OperandRole::B,
            TypeFactKind::Integer,
            FactBound::Open,
            FactBound::Finite(9),
        ),
        (
            OperandRole::C,
            TypeFactKind::Float,
            FactBound::Open,
            FactBound::Open,
        ),
        (
            OperandRole::Src,
            TypeFactKind::Integer,
            FactBound::Finite(0),
            FactBound::Open,
        ),
        (
            OperandRole::Dst,
            TypeFactKind::SmallInteger,
            FactBound::Open,
            FactBound::Open,
        ),
    ];
    for (ip, (role, kind, low, high)) in facts.into_iter().enumerate() {
        module
            .operand_type_facts
            .record(ip, role, OperandTypeFact { kind, low, high });
    }
    module.records.push(RecordDef {
        name: indexed("record_name", 8),
        is_exported: true,
        fields: vec![RecordFieldDef {
            name: indexed("field_name", 9),
            default: Some(off(Term::atom_indexed(literal_atom))),
        }],
    });
    let plan = dreamvm_ir::AtomAdmissionPlan::new(vec![
        atom("sample"),
        atom("run"),
        atom("extmod"),
        atom("extfun"),
        atom("erlang"),
        atom("+"),
        atom("tag"),
        atom("literal_atom"),
        atom("record_name"),
        atom("field_name"),
        atom("import_mod"),
        atom("import_fun"),
    ])
    .unwrap();

    let mut inconsistent = module.clone();
    inconsistent.metadata.local_funs = dreamvm_ir::LocalFunDeclarations::default();
    assert!(matches!(
        encode_relocatable_module(&inconsistent, &plan, &CorpusBifs),
        Err(dreamvm_ir::RelocatableCodecError::InvalidModule(message))
            if message == "make_fun3 key is absent from local-fun declarations"
    ));

    let bytes = encode_relocatable_module(&module, &plan, &CorpusBifs).unwrap();
    let target = AtomTable::default();
    target.intern("shift_indices").unwrap();
    let decoded = decode_relocatable_module(
        &bytes,
        &TableLowerer(&target),
        &CorpusBifs,
        dreamvm_loader::BeamSourceIdentity::Synthetic,
        true,
        RelocatableDecodeLimits::default(),
    )
    .unwrap();

    let mut rebound_instructions = module.instructions.clone();
    rebound_instructions[3] = Instruction::NifStartBifIntercept {
        bif: BifRef::new(7),
        arity: 0,
    };
    assert_eq!(decoded.module.instructions, rebound_instructions);
    assert_eq!(decoded.module.functions, module.functions);
    assert_eq!(decoded.module.line_map, module.line_map);
    assert_eq!(decoded.module.metadata.exports, module.metadata.exports);
    assert_eq!(decoded.module.imports, module.imports);
    assert_eq!(
        decoded.module.metadata.attributes,
        module.metadata.attributes
    );
    assert_eq!(decoded.module.metadata.compile, module.metadata.compile);
    assert_eq!(decoded.module.metadata.md5, module.metadata.md5);
    for (ip, (role, kind, low, high)) in facts.into_iter().enumerate() {
        assert_eq!(
            decoded.module.operand_type_facts.get(ip, role),
            Some(OperandTypeFact { kind, low, high })
        );
    }
    assert_eq!(
        encode_relocatable_module(&decoded.module, &decoded.atom_plan, &CorpusBifs).unwrap(),
        bytes,
        "all schema fields must re-encode identically after rebinding",
    );
}
