#![allow(dead_code)]

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{
    ActivatedExecutionModule, CodeServer, LoadResult, LoadedFilename, StageModuleError,
};
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
};
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_term::{SchedulerTermLease, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner};
use erly_symbols::Atom;

pub fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("test atom is valid UTF-8")
}

pub struct TestCodeServer {
    server: CodeServer,
    lease: SchedulerTermLease,
    _term_owner: TermDomainOwner,
    _runtime_owner: VmIdentityRuntimeOwner,
}

impl Deref for TestCodeServer {
    type Target = CodeServer;

    fn deref(&self) -> &Self::Target {
        &self.server
    }
}

impl DerefMut for TestCodeServer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.server
    }
}

impl TestCodeServer {
    pub fn activate_direct(
        &mut self,
        module: Arc<DreamModule>,
    ) -> Result<Arc<ActivatedExecutionModule>, StageModuleError> {
        let info = module.loaded_info();
        let mut claim = self.server.reserve_module_activation(module, info, None)?;
        claim
            .prepare_activation(&self.lease)
            .expect("direct test module activates under its exact VM lease");
        let candidate = claim
            .into_prepared()
            .expect("direct activation is complete");
        Ok(self
            .server
            .complete_activated_direct(candidate)
            .expect("direct candidate retains its exact reservation"))
    }

    pub fn stage_module(
        &mut self,
        module: Arc<DreamModule>,
        info: LoadedModuleInfo,
        source: Option<LoadedFilename>,
    ) -> Result<dreamvm_code_server::StagedModuleToken, StageModuleError> {
        let mut claim = self
            .server
            .reserve_module_activation(module, info, source)?;
        claim
            .prepare_activation(&self.lease)
            .expect("test module activates under its exact VM lease");
        let candidate = claim.into_prepared().expect("test activation is complete");
        Ok(self
            .server
            .stage_activated(candidate)
            .expect("prepared candidate retains its exact reservation"))
    }
}

pub fn code_server() -> TestCodeServer {
    let vm = VmIdentityDomain::new();
    let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
    let (term_owner, lease) = runtime_owner
        .claim_term_domain_owner()
        .expect("one test VM claims its term domain");
    TestCodeServer {
        server: CodeServer::new(vm, Arc::new(AtomTable::default())),
        lease,
        _term_owner: term_owner,
        _runtime_owner: runtime_owner,
    }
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
    server: &mut TestCodeServer,
    module: Arc<DreamModule>,
    info: LoadedModuleInfo,
    source: Option<LoadedFilename>,
) -> Result<dreamvm_code_server::StagedModuleToken, StageModuleError> {
    server.stage_module(module, info, source)
}

pub fn publish_module(
    server: &mut TestCodeServer,
    module: Arc<DreamModule>,
    info: LoadedModuleInfo,
) -> LoadResult {
    let token = stage_module(server, module, info, None).expect("test module stages");
    commit_fixture_module(server, token).expect("test module publishes")
}

pub fn current_module<'a>(server: &'a CodeServer, name: &Atom) -> &'a ActivatedExecutionModule {
    server.current_module(name).expect("test module is current")
}

pub fn commit_fixture_module(
    server: &mut dreamvm_code_server::CodeServer,
    token: dreamvm_code_server::StagedModuleToken,
) -> Result<dreamvm_code_server::LoadResult, dreamvm_code_server::PendingModuleError> {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated fixture mutation is uncontended")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("fixture code server remains open")
            }
        };
    let result = server.commit_staged_module(&permission, &mut Some(token));
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture code permission cleanup must not panic"));
    match result {
        Ok(result) => Ok(result),
        Err(dreamvm_code_server::GenerationCommitError::Pending(error)) => Err(error),
        Err(error) => panic!("exact fixture publication permission failed: {error}"),
    }
}

pub fn rollback_fixture_module(
    server: &mut CodeServer,
    name: &Atom,
) -> dreamvm_code_server::RollbackResult {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated fixture rollback is uncontended")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("fixture code server remains open")
            }
        };
    let result = server.rollback_to_old(&permission, name);
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture rollback permission cleanup must not panic"));
    result.expect("exact mutation permission admits rollback")
}

pub fn delete_fixture_module(
    server: &mut CodeServer,
    name: &Atom,
) -> dreamvm_code_server::DeleteResult {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated fixture deletion is uncontended")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("fixture code server remains open")
            }
        };
    let result = server.delete_current(&permission, name);
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture delete permission cleanup must not panic"));
    result.expect("exact mutation permission admits deletion")
}

pub fn prepare_fixture_purge(
    server: &mut dreamvm_code_server::CodeServer,
    name: &Atom,
) -> dreamvm_code_server::PrepareCallablePurge {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated fixture purge is uncontended")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("fixture code server remains open")
            }
        };
    let result = server
        .prepare_old_callable_purge(&permission, name)
        .expect("exact fixture permission admits purge preparation");
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture purge permission cleanup must not panic"));
    result
}

pub fn prepare_fixture_failed_purge(
    server: &mut dreamvm_code_server::CodeServer,
    name: &Atom,
) -> Result<
    dreamvm_code_server::CallablePurgeToken,
    dreamvm_code_server::PrepareFailedOnLoadPurgeError,
> {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated fixture purge is uncontended")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("fixture code server remains open")
            }
        };
    let result = server.prepare_failed_on_load_purge(&permission, name);
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture purge permission cleanup must not panic"));
    result
}

pub fn abort_fixture_purge(
    server: &mut dreamvm_code_server::CodeServer,
    token: dreamvm_code_server::CallablePurgeToken,
) -> Result<(), dreamvm_code_server::CallablePurgeTokenError> {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated fixture purge is uncontended")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("fixture code server remains open")
            }
        };
    let result = server.abort_old_callable_purge(&permission, &mut Some(token));
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture purge permission cleanup must not panic"));
    result
}

pub fn complete_fixture_purge(
    server: &mut dreamvm_code_server::CodeServer,
    token: dreamvm_code_server::CallablePurgeToken,
) -> Result<(), dreamvm_code_server::CallablePurgeTokenError> {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated fixture purge is uncontended")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("fixture code server remains open")
            }
        };
    let result = server.complete_old_callable_purge(&permission, &mut Some(token));
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture purge permission cleanup must not panic"));
    result
}
