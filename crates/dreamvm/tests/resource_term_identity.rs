//! A `Resource<T>` keeps one BEAM identity however many times Rust encodes it.
//!
//! erl_nif `enif_make_resource`: two resource terms compare equal if and only
//! if they name the same resource object, and `binary_to_term` of a serialized
//! resource term recreates it while the object lives, including while only
//! native code holds it. The stock `gen_server:call/2` caller in
//! `resource_identity_probe` receives one resource twice and a second resource
//! once, revives a third from bytes after every BEAM copy of it was collected,
//! sees a fourth go stale after the service releases it, and a fifth keep its
//! identity after the service closes it. Each property comes back as a boolean.

#![cfg(all(feature = "actors", feature = "beam-core"))]
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm::prelude::*;
use dreamvm::resources::{Resource, ResourceError, resource};

const TIMEOUT: Duration = Duration::from_secs(10);

#[resource(name = "resource_identity_catalog")]
struct Catalog(u32);

#[derive(Clone, Debug, Decode, Encode, Request)]
#[reply(Resource<Catalog>)]
enum Fetch {
    First,
    Second,
    Third,
    Fourth,
    Fifth,
}

/// `{read, Term}`: what the service finds when it decodes `Term` as a catalog.
#[derive(Clone, Decode, Encode, Request)]
#[term(tag = "read")]
#[reply(Read)]
struct ReadCatalog(OwnedTerm);

#[derive(Debug, Decode, Encode)]
enum Read {
    Value(u32),
    Closed,
    Stale,
}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[reply(bool)]
enum Lifecycle {
    ReleaseFourth,
    CloseFifth,
}

struct CatalogServer {
    first: Resource<Catalog>,
    second: Resource<Catalog>,
    third: Resource<Catalog>,
    fourth: Option<Resource<Catalog>>,
    fifth: Resource<Catalog>,
}

impl TypedGenServer for CatalogServer {
    type Calls = calls![Fetch, ReadCatalog, Lifecycle];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Fetch> for CatalogServer {
    fn handle_call(
        &mut self,
        request: Fetch,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Resource<Catalog>, Self> {
        TypedCallReply::Reply(match request {
            Fetch::First => self.first.clone(),
            Fetch::Second => self.second.clone(),
            Fetch::Third => self.third.clone(),
            Fetch::Fourth => self.fourth.clone().expect("fetched before release"),
            Fetch::Fifth => self.fifth.clone(),
        })
    }
}

impl HandleCall<ReadCatalog> for CatalogServer {
    fn handle_call(
        &mut self,
        ReadCatalog(term): ReadCatalog,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Read, Self> {
        let read = match term.decode::<Resource<Catalog>>() {
            Ok(catalog) => match catalog.with_value(|c| c.0) {
                Ok(value) => Read::Value(value),
                Err(ResourceError::AlreadyClosed) => Read::Closed,
                Err(error) => panic!("unexpected resource error: {error:?}"),
            },
            Err(_) => Read::Stale,
        };
        TypedCallReply::Reply(read)
    }
}

impl HandleCall<Lifecycle> for CatalogServer {
    fn handle_call(
        &mut self,
        request: Lifecycle,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<bool, Self> {
        match request {
            Lifecycle::ReleaseFourth => self.fourth = None,
            Lifecycle::CloseFifth => self.fifth.close(),
        }
        TypedCallReply::Reply(true)
    }
}

#[test]
fn one_resource_is_one_term_while_it_lives_and_stale_after_release() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(
                dreamvm_test_support::fixtures::fixture_bytes("resource_identity_probe").to_vec(),
            ),
    )
    .expect("VM boots");
    let node = vm.node();
    node.spawn_service_blocking(
        ServiceSpec::typed(|| CatalogServer {
            first: Resource::new(Catalog(1)),
            second: Resource::new(Catalog(2)),
            third: Resource::new(Catalog(3)),
            fourth: Some(Resource::new(Catalog(4))),
            fifth: Resource::new(Catalog(5)),
        })
        .named("resource_identity_catalog"),
    )
    .expect("spawn CatalogServer");
    let server = atom("resource_identity_catalog");
    let eval = |function: &str, args: &[Atom]| -> Vec<(Atom, bool)> {
        node.eval_blocking("resource_identity_probe", function, args, TIMEOUT)
            .unwrap_or_else(|error| panic!("resource_identity_probe:{function}: {error:?}"))
    };

    let mut checks = eval("check", &[server.clone(), atom("first"), atom("second")]);
    checks.extend(eval("check_revival", &[server.clone(), atom("third")]));
    checks.extend(eval("check_release", std::slice::from_ref(&server)));
    checks.extend(eval("check_close", &[server]));
    let failed: Vec<&str> = checks
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(checks.len(), 20, "every property reported: {checks:?}");
    assert!(
        failed.is_empty(),
        "resource identity properties failed: {failed:?}"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

struct CountsDrops(Arc<AtomicUsize>);

impl Drop for CountsDrops {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A resource that BEAM has seen keeps its slot while Rust holds it. Dropping
/// the last handle after the VM stopped still runs the value's destructor,
/// once, on the dropping thread, even while a term from that VM keeps the
/// VM's tables alive.
#[test]
fn the_last_handle_dropped_after_vm_stop_runs_the_destructor_once() {
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = Resource::new_unregistered(CountsDrops(Arc::clone(&drops)));
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let is_reference: bool = vm
        .node()
        .eval_blocking(
            "erlang",
            "is_reference",
            std::slice::from_ref(&resource),
            TIMEOUT,
        )
        .expect("erlang:is_reference/1");
    assert!(is_reference);
    let term_from_vm: OwnedTerm = vm
        .node()
        .eval_blocking("erlang", "make_ref", &[] as &[Atom], TIMEOUT)
        .expect("erlang:make_ref/0");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(drops.load(Ordering::SeqCst), 0, "Rust still holds it");
    drop(resource);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(term_from_vm);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

/// Stopping the VM releases the terms it still holds, such as a persistent
/// term naming the resource, so the last Rust handle then ends the resource.
#[test]
fn a_stopped_vm_releases_the_resource_terms_it_held() {
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = Resource::new_unregistered(CountsDrops(Arc::clone(&drops)));
    let vm = Vm::start_blocking(VmConfig::new().with_beam_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("resource_identity_probe").to_vec(),
    ))
    .expect("VM boots");
    let kept: bool = vm
        .node()
        .eval_blocking(
            "resource_identity_probe",
            "keep",
            std::slice::from_ref(&resource),
            TIMEOUT,
        )
        .expect("resource_identity_probe:keep/1");
    assert!(kept);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    drop(resource);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}
