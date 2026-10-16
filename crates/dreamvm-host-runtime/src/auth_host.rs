//! The supervised auth endpoint uses the transport's original cookie store.

use std::sync::{Arc, RwLock};

use dreamvm_bif_erlang::vm_registries::CookieStore;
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
}

impl AuthChildFactory {
    pub(crate) fn new(scheduler: &Scheduler) -> Self {
        Self {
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
        Ok(ServiceSpec::typed_async(move |context| {
            let cookies = Arc::clone(&cookies);
            let identity = identity.clone();
            Box::pin(async move {
                let seeded = cookies
                    .read()
                    .expect("cookie store poisoned")
                    .default_cookie
                    .is_some();
                if !seeded {
                    // Run the pinned initializer only before the canonical
                    // store exists. Its temporary table retires in BEAM before
                    // this result can become ready or enter the store.
                    let result = context
                        .apply(
                            Atom::known("dreamvm_boot_driver"),
                            Atom::known("seed_auth_cookie"),
                            vec![],
                        )
                        .await
                        .map_err(|failure| match failure {
                            dreamvm_messaging::ProcessApplyError::Exception { reason, .. } => {
                                reason
                            }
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
                    let mut store = cookies.write().expect("cookie store poisoned");
                    if store.default_cookie.is_none() {
                        store.default_cookie = Some(cookie.as_str().to_owned());
                        for (node, cookie) in peers {
                            store
                                .per_node
                                .entry(node.as_str().to_owned())
                                .or_insert_with(|| cookie.as_str().to_owned());
                        }
                    }
                }
                Ok::<_, OwnedTerm>(Auth { cookies, identity })
            })
        })
        .registered(name)
        .start(runtime))
    }
}

struct Auth {
    cookies: Arc<RwLock<CookieStore>>,
    identity: VmIdentityDomain,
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
