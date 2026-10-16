//! The supervised auth endpoint uses the transport's original cookie store.

use std::sync::{Arc, RwLock};

use dreamvm_bif_erlang::vm_registries::{CookieOwner, CookieStore};
use dreamvm_nif::{
    ConvError, Decode, Encode, OwnedTerm, SelectedDecodeProgress, SelectedNodeId, SelectedNodeKind,
    SelectedTermDocument,
};
use dreamvm_sched::{Scheduler, SelectedNativeChildFactoryRefusal};
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;
use tokio::runtime::Handle;

use crate::{HandleCall, ServiceContext, ServiceSpec, TypedAction, TypedCallReply, TypedGenServer};

pub(crate) struct AuthChildFactory {
    cookies: Arc<RwLock<CookieStore>>,
    identity: VmIdentityDomain,
    initialization: AuthInitialization,
}

// Immutable original launch input, never consulted by cookie requests.
#[derive(Clone)]
enum AuthInitialization {
    Configured {
        cookie: String,
        peers: std::collections::HashMap<String, String>,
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
                    store.default_cookie = None;
                    store.per_node.clear();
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
                        (
                            cookie.as_str().to_owned(),
                            peers
                                .into_iter()
                                .map(|(node, cookie)| {
                                    (node.as_str().to_owned(), cookie.as_str().to_owned())
                                })
                                .collect(),
                        )
                    }
                };
                {
                    let mut store = cookies.write().expect("cookie store poisoned");
                    if otp_initialization && store.owner != CookieOwner::Auth(owner.clone()) {
                        return Err(OwnedTerm::portable_atom(Atom::known("noproc")));
                    }
                    store.owner = CookieOwner::Auth(owner);
                    store.default_cookie = Some(cookie);
                    store.per_node = peers;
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
        if let Ok(mut store) = self.cookies.write()
            && store.owner == CookieOwner::Auth(self.owner.clone())
        {
            store.default_cookie = None;
            store.per_node.clear();
            store.owner = CookieOwner::Absent;
        }
    }
}

#[derive(Encode, Decode, dreamvm_messaging::Request)]
#[reply(Atom)]
enum AuthRequest {
    GetOurCookie,
    GetCookie(Atom),
    SetOurCookie(Atom),
    SetCookie(Atom, Atom),
    SyncCookie,
    Echo,
}

// Only the legacy badcookie envelope needs discrimination. Arbitrary info
// remains owned by the original foreign callback and is otherwise ignored.
struct AuthInfo(bool);

impl Decode for AuthInfo {
    type State = Option<bool>;

    fn begin_decode(
        document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        let legacy = matches!(document.kind(node), Some(SelectedNodeKind::Tuple { arity: 4 }))
            && document.child_at(node, 1).is_some_and(|tag| {
                matches!(document.kind(tag), Some(SelectedNodeKind::Atom(atom)) if atom.as_str() == "badcookie")
            });
        Ok(Some(legacy))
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
            value: Self(state.take().unwrap_or(false)),
            work_charged: 1,
        }
    }
}

impl TypedGenServer for Auth {
    type Calls = AuthRequest;
    type Cast = crate::NoMessage;
    type Info = AuthInfo;

    fn trap_exit() -> bool {
        true
    }

    fn handle_foreign_cast(
        &mut self,
        message: OwnedTerm,
        _: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        // The pinned callback consumes the exact print envelope and ignores its
        // state argument. Keep arbitrary format and argument terms on this PID.
        TypedAction::apply(
            Atom::known("dreamvm_boot_driver"),
            Atom::known("auth_cast"),
            vec![message],
            |_, _, _| TypedAction::Continue,
        )
    }

    fn handle_info(&mut self, message: AuthInfo, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        if message.0 {
            // Verified distribution ingress does not use these historical
            // envelopes. Their separate callback protocol remains unqualified.
            TypedAction::stop(OwnedTerm::portable_atom(Atom::known("not_supported")))
        } else {
            TypedAction::Continue
        }
    }
}

impl HandleCall<AuthRequest> for Auth {
    fn handle_call(
        &mut self,
        request: AuthRequest,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        // Resolve the original current identity before borrowing the store.
        let local = self.identity.wire_identity();
        let value = {
            let mut store = self.cookies.write().expect("cookie store poisoned");
            if store.owner != CookieOwner::Auth(self.owner.clone()) {
                return TypedCallReply::stop_no_reply(OwnedTerm::portable_atom(Atom::known(
                    "noproc",
                )));
            }
            match request {
                AuthRequest::GetOurCookie => store.default_cookie.clone(),
                AuthRequest::GetCookie(node) => store
                    .per_node
                    .get(node.as_str())
                    .cloned()
                    .or_else(|| store.default_cookie.clone()),
                AuthRequest::SetOurCookie(cookie) => {
                    store.default_cookie = Some(cookie.as_str().to_owned());
                    Some("true".to_owned())
                }
                AuthRequest::SetCookie(node, cookie) => {
                    store
                        .per_node
                        .insert(node.as_str().to_owned(), cookie.as_str().to_owned());
                    Some("true".to_owned())
                }
                AuthRequest::SyncCookie => {
                    if let Some(cookie) = store.per_node.remove(local.node().as_str()) {
                        store.default_cookie = Some(cookie);
                    }
                    Some("true".to_owned())
                }
                AuthRequest::Echo => Some("hello".to_owned()),
            }
        };
        match value {
            Some(cookie) => match Atom::from_utf8(cookie.as_bytes()) {
                Ok(cookie) => TypedCallReply::Reply(cookie),
                Err(_) => TypedCallReply::stop_no_reply(OwnedTerm::portable_atom(Atom::known(
                    "system_limit",
                ))),
            },
            None => TypedCallReply::Reply(Atom::known("nocookie")),
        }
    }
}
