#![allow(dead_code)]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{
    ActivatedExecutionModule, CodeServer, LoadResult, LoadedFilename, StageModuleError,
};
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
};
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;

pub fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("test atom is valid UTF-8")
}

pub fn code_server() -> CodeServer {
    CodeServer::new(VmIdentityDomain::new(), Arc::new(AtomTable::default()))
}

pub fn synthetic_module(name: &str, arity: u32) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let module = atom(name);
    let function = atom("run");
    let atom_image = PortableModuleAtomImage::new(vec![module.clone(), function.clone()])
        .expect("synthetic module atoms are unique");
    let module_locus = atom_image
        .locus_of(&module)
        .expect("module atom belongs to its image");
    let function_locus = atom_image
        .locus_of(&function)
        .expect("function atom belongs to its image");
    let entry = Label(1);
    let mut labels = LabelOffsets::new();
    labels.insert(entry, 0);
    let dream_module = Arc::new(DreamModule::with_defaults(
        atom_image,
        module_locus,
        vec![FunctionIr {
            name: function_locus,
            arity,
            entry,
        }],
        vec![Instruction::Label { n: 1 }, Instruction::Return],
        labels,
    ));
    let info = dream_module.loaded_info();
    (dream_module, info)
}

pub fn stage_module(
    server: &mut CodeServer,
    module: Arc<DreamModule>,
    info: LoadedModuleInfo,
    source: Option<LoadedFilename>,
) -> Result<dreamvm_code_server::StagedModuleToken, StageModuleError> {
    server.stage_module(module, info, source)
}

pub fn publish_module(
    server: &mut CodeServer,
    module: Arc<DreamModule>,
    info: LoadedModuleInfo,
) -> LoadResult {
    let token = stage_module(server, module, info, None).expect("test module stages");
    server
        .commit_staged_module(token)
        .expect("test module publishes")
}

pub fn current_module<'a>(server: &'a CodeServer, name: &Atom) -> &'a ActivatedExecutionModule {
    server.current_module(name).expect("test module is current")
}
