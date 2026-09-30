//! Tagged unit structs use their unit constructor through the canonical codec.

use core::convert::Infallible;

use dreamvm_gc::ProcessHeap;
use dreamvm_nif::{
    Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession,
    SelectedEncodeRecipe,
};
use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry};

#[derive(Debug, PartialEq, Eq, Encode, Decode)]
#[term(tuple)]
struct Get;

#[test]
fn tagged_unit_struct_decodes_with_its_unit_constructor() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().expect("one test owner");
    let recipe =
        SelectedEncodeRecipe::try_from_owned(Get).unwrap_or_else(|_| panic!("unit struct encodes"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, incident) = ProcessHeap::build_off_vm_owned_plan(&lease, plan, |atom| {
        Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
    })
    .expect("canonical unit tuple builds");
    assert!(!incident);
    let mut session = OwnedDecodeSession::<Get>::new(source);
    loop {
        match session.resume(1) {
            OwnedDecodeProgress::Pending { session: next, .. } => session = next,
            OwnedDecodeProgress::NeedCapacity {
                session: next,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = next
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("unit cursor capacity"))
            }
            OwnedDecodeProgress::Ready { value, .. } => {
                assert_eq!(value, Get);
                break;
            }
            OwnedDecodeProgress::NeedCapacity { .. } => panic!("unit has no output capacity"),
            OwnedDecodeProgress::Failed { rejection, .. } => panic!("unit decode: {rejection:?}"),
        }
    }
}
