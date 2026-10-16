//! The supervised auth endpoint uses the transport's original cookie store.

use std::sync::{Arc, RwLock};

use dreamvm_bif_erlang::vm_registries::CookieStore;
use dreamvm_nif::{Decode, Encode, OwnedTerm};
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
        drop(arguments);
        let cookies = Arc::clone(&self.cookies);
        let identity = self.identity.clone();
        Ok(
            ServiceSpec::typed_async(move |context| {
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
                            .map_err(|_| Atom::known("nodistribution"))?;
                        let (source, (cookie, peers)) =
                            crate::typed_gen_server::decode_selected_owned::<(
                                Atom,
                                Vec<(Atom, Atom)>,
                            )>(result)
                            .map_err(|_| Atom::known("system_limit"))?;
                        drop(source);
                        let mut store = cookies.write().expect("cookie store poisoned");
                        if store.default_cookie.is_none() {
                            store.default_cookie = Some(cookie.as_str().to_owned());
                            for (node, cookie) in peers {
                                store
                                    .per_node
                                    .insert(node.as_str().to_owned(), cookie.as_str().to_owned());
                            }
                        }
                    }
                    Ok::<_, Atom>(Auth { cookies, identity })
                })
            })
            .registered(name)
            .start(runtime),
        )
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

#[derive(Decode)]
enum AuthCast {
    Print(OwnedTerm, OwnedTerm),
}

impl TypedGenServer for Auth {
    type Calls = AuthRequest;
    type Cast = AuthCast;
    type Info = OwnedTerm;

    fn handle_cast(&mut self, message: AuthCast, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        let AuthCast::Print(format, arguments) = message;
        TypedAction::apply(
            Atom::known("error_logger"),
            Atom::known("error_msg"),
            vec![format, arguments],
            |_, _, _| TypedAction::Continue,
        )
    }

    fn handle_foreign_cast(
        &mut self,
        _: OwnedTerm,
        _: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        TypedAction::stop(OwnedTerm::portable_atom(Atom::known("badarg")))
    }

    fn handle_info(&mut self, message: OwnedTerm, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        // Auth ignores ordinary info and EXIT messages. Legacy badcookie
        // envelopes are distinct from verified distribution ingress; do not
        // silently pretend to have executed their callback protocol.
        if let Ok((source, (_, tag, _, _))) = crate::typed_gen_server::decode_selected_owned::<(
            OwnedTerm,
            Atom,
            OwnedTerm,
            OwnedTerm,
        )>(message)
        {
            drop(source);
            if tag.as_str() == "badcookie" {
                return TypedAction::stop(OwnedTerm::portable_atom(Atom::known("not_supported")));
            }
        }
        TypedAction::Continue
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
                Err(_) => {
                    TypedCallReply::stop(OwnedTerm::portable_atom(Atom::known("system_limit")))
                }
            },
            None => TypedCallReply::Reply(Atom::known("nocookie")),
        }
    }
}
