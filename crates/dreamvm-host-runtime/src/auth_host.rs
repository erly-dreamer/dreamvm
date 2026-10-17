//! The supervised auth endpoint uses the transport's original cookie store.

use std::sync::{Arc, RwLock};

use dreamvm_bif_erlang::vm_registries::{CookieOwner, CookieStore};
use dreamvm_nif::{
    ConvError, Decode, OwnedTerm, SelectedDecodeProgress, SelectedNodeId, SelectedNodeKind,
    SelectedTermDocument,
};
use dreamvm_sched::{Scheduler, SelectedNativeChildFactoryRefusal};
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;
use tokio::runtime::Handle;

use crate::{ServiceContext, ServiceSpec, TypedAction, TypedCallReply, TypedGenServer};
use dreamvm_term::{OwnedTermCohort, OwnedTermRolePath, ResidentPersistentTermStoreVersion};

pub(crate) struct AuthChildFactory {
    cookies: Arc<RwLock<CookieStore>>,
    identity: VmIdentityDomain,
    initialization: AuthInitialization,
}

// Immutable original launch input, never consulted by cookie requests.
#[derive(Clone)]
enum AuthInitialization {
    Configured {
        cookie: OwnedTerm,
        peers: ResidentPersistentTermStoreVersion,
    },
    Otp,
}

impl AuthChildFactory {
    pub(crate) fn new(scheduler: &Scheduler) -> Self {
        let initialization = {
            let registries = scheduler.vm_registries();
            let store = registries.cookies.read().expect("cookie store poisoned");
            match &store.default_cookie {
                Some(cookie) => AuthInitialization::Configured {
                    cookie: cookie.clone(),
                    peers: store.per_node.clone(),
                },
                None => AuthInitialization::Otp,
            }
        };
        // Freeze only canonical seed atoms for the loaded auth successor.
        // Current native requests continue to use their original owner until
        // the complete mailbox/transport cut replaces this implementation.
        let launch = (|| {
            use dreamvm_bif_erlang::vm_registries::{
                AuthLaunchInitialization, CookieProjectionError,
            };
            Ok(match &initialization {
                AuthInitialization::Otp => AuthLaunchInitialization::Otp,
                AuthInitialization::Configured { cookie, peers } => {
                    let source = peers
                        .snapshot()
                        .map_err(|_| CookieProjectionError::Unavailable)?;
                    let mut peers = Vec::new();
                    peers
                        .try_reserve_exact(source.len())
                        .map_err(|_| CookieProjectionError::Unavailable)?;
                    for (node, cookie) in source {
                        peers.push((
                            node.as_portable_atom()
                                .ok_or(CookieProjectionError::InvalidCookie)?
                                .clone(),
                            cookie
                                .as_portable_atom()
                                .ok_or(CookieProjectionError::InvalidCookie)?
                                .clone(),
                        ));
                    }
                    AuthLaunchInitialization::Configured {
                        cookie: cookie
                            .as_portable_atom()
                            .ok_or(CookieProjectionError::InvalidCookie)?
                            .clone(),
                        peers: peers.into(),
                    }
                }
            })
        })();
        assert!(
            scheduler
                .vm_registries()
                .cookies
                .write()
                .expect("cookie store poisoned")
                .auth_launch
                .set(launch)
                .is_ok(),
            "auth launch input is captured once"
        );
        Self {
            initialization,
            cookies: Arc::clone(&scheduler.vm_registries().cookies),
            identity: scheduler.vm_identity_domain().clone(),
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original argument graph"
    )]
    pub(crate) fn prepare(
        &self,
        arguments: OwnedTerm,
        name: Atom,
        runtime: &Handle,
    ) -> Result<crate::gen_supervisor_host::PlannedChild, SelectedNativeChildFactoryRefusal> {
        if name.as_str() != "auth" {
            return Err(SelectedNativeChildFactoryRefusal {
                arguments,
                kind: dreamvm_sched::SelectedNativeChildFactoryRefusalKind::Badarg,
            });
        }
        let (arguments, ()) = crate::typed_gen_server::decode_selected_owned::<()>(arguments)
            .map_err(|arguments| SelectedNativeChildFactoryRefusal {
                arguments,
                kind: dreamvm_sched::SelectedNativeChildFactoryRefusalKind::Badarg,
            })?;
        drop(arguments);
        let cookies = Arc::clone(&self.cookies);
        let identity = self.identity.clone();
        let initialization = self.initialization.clone();
        Ok(ServiceSpec::typed_async(move |context| {
            let cookies = Arc::clone(&cookies);
            let identity = identity.clone();
            let initialization = initialization.clone();
            Box::pin(async move {
                let owner = context
                    .self_pid()
                    .exact_local_identity_key()
                    .expect("a supervised auth child has its original local PID");
                let auth = Auth {
                    cookies: Arc::clone(&cookies),
                    identity,
                    owner: owner.clone(),
                };
                let otp_initialization = matches!(&initialization, AuthInitialization::Otp);
                if otp_initialization {
                    let mut store = cookies.write().expect("cookie store poisoned");
                    store.owner = CookieOwner::Auth(owner.clone());
                    let old = (
                        store.default_cookie.take(),
                        std::mem::replace(
                            &mut store.per_node,
                            ResidentPersistentTermStoreVersion::new(auth.identity.clone()),
                        ),
                    );
                    drop(store);
                    drop(old);
                }
                let (cookie, peers) = match initialization {
                    AuthInitialization::Configured { cookie, peers } => (cookie, peers),
                    AuthInitialization::Otp => {
                        // Each original auth birth repeats OTP's initialization.
                        // Its temporary table retires before the new generation
                        // replaces the canonical default and peer cohort.
                        let result = context
                            .apply(
                                Atom::known("dreamvm_boot_driver"),
                                Atom::known("seed_auth_cookie"),
                                vec![],
                            )
                            .await
                            .map_err(|failure| match failure {
                                dreamvm_messaging::ProcessApplyError::Exception {
                                    reason, ..
                                } => reason,
                                dreamvm_messaging::ProcessApplyError::Unavailable => {
                                    OwnedTerm::portable_atom(Atom::known("undef"))
                                }
                                dreamvm_messaging::ProcessApplyError::Closed => {
                                    OwnedTerm::portable_atom(Atom::known("noproc"))
                                }
                                _ => OwnedTerm::portable_atom(Atom::known("system_limit")),
                            })?;
                        let (source, (cookie, peers)) =
                            crate::typed_gen_server::decode_selected_owned::<(
                                Atom,
                                Vec<(Atom, Atom)>,
                            )>(result)
                            .map_err(|_| OwnedTerm::portable_atom(Atom::known("system_limit")))?;
                        drop(source);
                        let mut version =
                            ResidentPersistentTermStoreVersion::new(auth.identity.clone());
                        for (node, cookie) in peers {
                            version = version
                                .put(
                                    OwnedTerm::portable_atom(node),
                                    OwnedTerm::portable_atom(cookie),
                                )
                                .map_err(|_| OwnedTerm::portable_atom(Atom::known("system_limit")))?
                                .into_version()
                                .expect("a point cookie put prepares its replacement");
                        }
                        (OwnedTerm::portable_atom(cookie), version)
                    }
                };
                {
                    let mut store = cookies.write().expect("cookie store poisoned");
                    if otp_initialization && store.owner != CookieOwner::Auth(owner.clone()) {
                        return Err(OwnedTerm::portable_atom(Atom::known("noproc")));
                    }
                    store.owner = CookieOwner::Auth(owner);
                    let old = (
                        store.default_cookie.replace(cookie),
                        std::mem::replace(&mut store.per_node, peers),
                    );
                    drop(store);
                    drop(old);
                }
                Ok::<_, OwnedTerm>(auth)
            })
        })
        .registered(name)
        .start(runtime))
    }
}

struct Auth {
    cookies: Arc<RwLock<CookieStore>>,
    identity: VmIdentityDomain,
    owner: dreamvm_term::LocalPidIdentityKey,
}

impl Drop for Auth {
    fn drop(&mut self) {
        let retired = if let Ok(mut store) = self.cookies.write()
            && store.owner == CookieOwner::Auth(self.owner.clone())
        {
            store.owner = CookieOwner::Absent;
            Some((
                store.default_cookie.take(),
                std::mem::replace(
                    &mut store.per_node,
                    ResidentPersistentTermStoreVersion::new(self.identity.clone()),
                ),
            ))
        } else {
            None
        };
        drop(retired);
    }
}

#[derive(Clone, Copy)]
enum AuthRequest {
    GetOurCookie,
    GetCookie,
    SetOurCookie,
    SetCookie,
    SyncCookie,
    Echo,
}

impl Decode for AuthRequest {
    type State = Option<Self>;
    fn begin_decode(
        document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        let (tag, arity) = match document.kind(node) {
            Some(SelectedNodeKind::Atom(atom)) => (Some(atom.as_str()), 0),
            Some(SelectedNodeKind::Tuple { arity }) => (
                document
                    .child_at(node, 0)
                    .and_then(|tag| match document.kind(tag) {
                        Some(SelectedNodeKind::Atom(atom)) => Some(atom.as_str()),
                        _ => None,
                    }),
                *arity,
            ),
            _ => (None, 0),
        };
        let request = match (tag, arity) {
            (Some("get_our_cookie"), 0) => Self::GetOurCookie,
            (Some("get_cookie"), 2) => Self::GetCookie,
            (Some("set_our_cookie"), 2) => Self::SetOurCookie,
            (Some("set_cookie"), 3) => Self::SetCookie,
            (Some("sync_cookie"), 0) => Self::SyncCookie,
            (Some("echo"), 0) => Self::Echo,
            _ => {
                return Err(ConvError::wrong_type(
                    "auth request",
                    document.kind_name(node),
                ));
            }
        };
        Ok(Some(request))
    }
    fn resume_decode(
        state: &mut Self::State,
        _: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        if work_budget == 0 {
            return SelectedDecodeProgress::Pending { work_charged: 0 };
        }
        SelectedDecodeProgress::Ready {
            value: state.take().expect("one auth request shape"),
            work_charged: 1,
        }
    }
}

// The callback keeps any refused candidate owners until after the store loan.
enum CookieRequestFailure {
    Lookup(dreamvm_term::ResidentPersistentTermLookupFailure),
    Put(dreamvm_term::ResidentPersistentTermCohortMutationFailure),
    Erase(dreamvm_term::ResidentPersistentTermEraseFailure),
}

impl TypedGenServer for Auth {
    type Calls = crate::NoMessage;
    type Cast = crate::NoMessage;
    type Info = crate::NoMessage;

    fn trap_exit() -> bool {
        true
    }

    fn handle_foreign_call(
        &mut self,
        request: OwnedTerm,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm, Self> {
        let (request, shape) =
            match crate::typed_gen_server::decode_selected_owned::<AuthRequest>(request) {
                Ok(decoded) => decoded,
                Err(request) => return TypedCallReply::DefaultBadCall { request },
            };
        let fields: &[usize] = match shape {
            AuthRequest::GetCookie | AuthRequest::SetOurCookie => &[1],
            AuthRequest::SetCookie => &[1, 2],
            _ => &[],
        };
        let mut roles = if fields.is_empty() {
            Vec::new()
        } else {
            let paths = fields
                .iter()
                .map(|field| {
                    OwnedTermRolePath::root()
                        .tuple_field(*field)
                        .expect("fixed auth tuple field")
                })
                .collect::<Vec<_>>();
            match request
                .clone()
                .select_same_backing_roles(paths.into_boxed_slice())
            {
                Ok(roles) => roles.into_roles(),
                Err(_) => {
                    return TypedCallReply::stop_no_reply(OwnedTerm::portable_atom(Atom::known(
                        "system_limit",
                    )));
                }
            }
        };
        let cohort = if matches!(shape, AuthRequest::SetCookie) {
            match OwnedTermCohort::new(std::mem::take(&mut roles)) {
                Ok(cohort) => Some(cohort),
                Err(_) => {
                    return TypedCallReply::stop_no_reply(OwnedTerm::portable_atom(Atom::known(
                        "system_limit",
                    )));
                }
            }
        } else {
            None
        };
        let local = OwnedTerm::portable_atom(self.identity.wire_identity().node().clone().into());
        let result = {
            let mut store = self.cookies.write().expect("cookie store poisoned");
            if store.owner != CookieOwner::Auth(self.owner.clone()) {
                return TypedCallReply::stop_no_reply(OwnedTerm::portable_atom(Atom::known(
                    "noproc",
                )));
            }
            let mut old_default = None;
            let mut old_peers = None;
            let reply = (|| -> Result<OwnedTerm, CookieRequestFailure> {
                let default = |store: &CookieStore| {
                    store
                        .default_cookie
                        .clone()
                        .unwrap_or_else(|| OwnedTerm::portable_atom(Atom::known("nocookie")))
                };
                match shape {
                    AuthRequest::GetOurCookie => Ok(default(&store)),
                    AuthRequest::GetCookie => Ok(store
                        .per_node
                        .lookup(roles.pop().expect("auth key"))
                        .map_err(CookieRequestFailure::Lookup)?
                        .unwrap_or_else(|| default(&store))),
                    AuthRequest::SetOurCookie => {
                        old_default = store
                            .default_cookie
                            .replace(roles.pop().expect("auth cookie"));
                        Ok(OwnedTerm::portable_atom(Atom::known("true")))
                    }
                    AuthRequest::SetCookie => {
                        let next = store
                            .per_node
                            .put_cohort(cohort.expect("auth key/cookie cohort"))
                            .map_err(CookieRequestFailure::Put)?
                            .into_version()
                            .expect("cookie point update");
                        old_peers = Some(std::mem::replace(&mut store.per_node, next));
                        Ok(OwnedTerm::portable_atom(Atom::known("true")))
                    }
                    AuthRequest::SyncCookie => {
                        if let Some(cookie) = store
                            .per_node
                            .lookup(local.clone())
                            .map_err(CookieRequestFailure::Lookup)?
                        {
                            let next = store
                                .per_node
                                .erase(local)
                                .map_err(CookieRequestFailure::Erase)?
                                .into_version();
                            old_peers = Some(std::mem::replace(&mut store.per_node, next));
                            old_default = store.default_cookie.replace(cookie);
                        }
                        Ok(OwnedTerm::portable_atom(Atom::known("true")))
                    }
                    AuthRequest::Echo => Ok(OwnedTerm::portable_atom(Atom::known("hello"))),
                }
            })();
            (reply, old_default, old_peers)
        };
        let (reply, old_default, old_peers) = result;
        drop((old_default, old_peers, request));
        match reply {
            Ok(reply) => TypedCallReply::Reply(reply),
            Err(failure) => {
                // Each variant still owns its original refused source graph.
                match failure {
                    CookieRequestFailure::Lookup(source) => drop(source),
                    CookieRequestFailure::Put(source) => drop(source),
                    CookieRequestFailure::Erase(source) => drop(source),
                }
                TypedCallReply::stop_no_reply(OwnedTerm::portable_atom(Atom::known("system_limit")))
            }
        }
    }

    fn handle_foreign_cast(
        &mut self,
        message: OwnedTerm,
        _: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        TypedAction::apply(
            Atom::known("dreamvm_boot_driver"),
            Atom::known("auth_cast"),
            vec![message],
            |_, _, _| TypedAction::Continue,
        )
    }

    fn handle_foreign_info(
        &mut self,
        message: OwnedTerm,
        _: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        // The exact recognized state-independent legacy callbacks run on this
        // original auth PID. Unqualified state-dependent tails remain explicit.
        TypedAction::apply(
            Atom::known("dreamvm_boot_driver"),
            Atom::known("auth_info"),
            vec![message],
            |_, _, _| TypedAction::Continue,
        )
    }
}
