//! The VM cookie store as a per-handshake cookie source.
//!
//! `erlang:set_cookie/{1,2}` writes into the per-VM
//! [`CookieStore`](dreamvm_bif_erlang::vm_registries::CookieStore); the
//! distribution dialer reads its cookie through a
//! [`DistCookieResolver`]. [`VmCookieResolver`] is the join between the two, so
//! a cookie changed at runtime authenticates the next incoming or outgoing handshake,
//! OTP's behaviour, where the handshake calls `auth:get_cookie(Node)` right
//! before each handshake rather than caching the boot cookie.
//!
//! Lookup order matches `auth`'s `handle_call({get_cookie, Node}, ...)`: the
//! per-node override written by `erlang:set_cookie(Node, C)` if there is one,
//! otherwise the VM-wide default. When neither is set the resolver answers
//! `None`, which leaves a native-only dialer on its construction cookie. A
//! retired supervised auth owner instead selects the literal `nocookie`, as
//! OTP auth:get_cookie does while that original process is absent.

use std::sync::Arc;

use dreamvm_bif_erlang::vm_registries::{CookieOwner, VmRegistries};
use dreamvm_distribution::client::DistCookieResolver;
use erly_symbols::NodeName;

/// Resolves distribution authentication cookies from a VM's cookie store.
///
/// Install with [`DreamNode::with_cookie_resolver`](crate::DreamNode::with_cookie_resolver).
pub struct VmCookieResolver {
    /// The VM whose cookie store `erlang:set_cookie/{1,2}` writes to.
    registries: Arc<VmRegistries>,
}

impl VmCookieResolver {
    /// Resolve cookies from `registries`.
    #[must_use]
    pub fn new(registries: Arc<VmRegistries>) -> Self {
        Self { registries }
    }
}

impl std::fmt::Debug for VmCookieResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render the cookies themselves; a `Debug` of a node or dialer
        // must not leak the shared secret into a log line.
        f.debug_struct("VmCookieResolver").finish_non_exhaustive()
    }
}

impl DistCookieResolver for VmCookieResolver {
    fn cookie_for(
        &self,
        peer_node: &NodeName,
    ) -> Result<Option<String>, erly_erldist::CookieResolverError> {
        use dreamvm_bif_erlang::vm_registries::{CookieProjectionError, CookieStore};
        use erly_erldist::CookieResolverError;
        let store = self
            .registries
            .cookies
            .read()
            .map_err(|_| CookieResolverError::Unavailable)?;
        if matches!(store.owner, CookieOwner::Absent) {
            return Ok(Some("nocookie".to_owned()));
        }
        let key = peer_node.clone().into();
        let value = store
            .cookie_for(key)
            .map_err(|_| CookieResolverError::Unavailable)?;
        CookieStore::project(value.as_ref()).map_err(|error| match error {
            CookieProjectionError::InvalidCookie => CookieResolverError::InvalidCookie,
            CookieProjectionError::Unavailable => CookieResolverError::Unavailable,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registries() -> Arc<VmRegistries> {
        Arc::new(VmRegistries::new().expect("qualified test VM clock"))
    }

    fn peer() -> NodeName {
        NodeName::parse("peer@host").expect("valid node name")
    }

    #[test]
    fn empty_store_has_no_opinion() {
        let resolver = VmCookieResolver::new(registries());
        assert_eq!(resolver.cookie_for(&peer()), Ok(None));
    }

    #[test]
    fn explicit_empty_default_and_override_have_an_opinion() {
        let vm = registries();
        vm.cookies.write().unwrap().default_cookie = Some(dreamvm_term::OwnedTerm::portable_atom(
            erly_symbols::Atom::known(""),
        ));
        let resolver = VmCookieResolver::new(Arc::clone(&vm));
        assert_eq!(resolver.cookie_for(&peer()), Ok(Some(String::new())));
        let mut store = vm.cookies.write().unwrap();
        store.default_cookie = Some(dreamvm_term::OwnedTerm::portable_atom(
            erly_symbols::Atom::known("construction_override"),
        ));
        store.per_node = store
            .per_node
            .put(
                dreamvm_term::OwnedTerm::portable_atom(peer().into()),
                dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("")),
            )
            .unwrap()
            .into_version()
            .unwrap();
        drop(store);
        assert_eq!(resolver.cookie_for(&peer()), Ok(Some(String::new())));
    }

    #[test]
    fn default_cookie_applies_to_every_peer() {
        let vm = registries();
        vm.cookies.write().unwrap().default_cookie = Some(dreamvm_term::OwnedTerm::portable_atom(
            erly_symbols::Atom::known("shared"),
        ));
        let resolver = VmCookieResolver::new(vm);
        assert_eq!(resolver.cookie_for(&peer()), Ok(Some("shared".to_owned())));
    }

    #[test]
    fn per_node_override_wins_over_the_default() {
        let vm = registries();
        {
            let mut store = vm.cookies.write().unwrap();
            store.default_cookie = Some(dreamvm_term::OwnedTerm::portable_atom(
                erly_symbols::Atom::known("shared"),
            ));
            store.per_node = store
                .per_node
                .put(
                    dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("peer@host")),
                    dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("private")),
                )
                .unwrap()
                .into_version()
                .unwrap();
        }
        let resolver = VmCookieResolver::new(vm);
        assert_eq!(resolver.cookie_for(&peer()), Ok(Some("private".to_owned())));
        let other = NodeName::parse("other@host").expect("valid node name");
        assert_eq!(resolver.cookie_for(&other), Ok(Some("shared".to_owned())));
    }
    #[test]
    fn a_present_nonatom_cookie_never_uses_the_construction_fallback() {
        use dreamvm_term::OwnedTerm;
        use erly_erldist::CookieResolverError;
        let vm = registries();
        vm.cookies.write().unwrap().default_cookie = Some(OwnedTerm::portable_nil());
        let resolver = VmCookieResolver::new(Arc::clone(&vm));
        assert_eq!(
            resolver.cookie_for(&peer()),
            Err(CookieResolverError::InvalidCookie)
        );
        {
            let mut store = vm.cookies.write().unwrap();
            store.default_cookie = Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                "shared",
            )));
            store.per_node = store
                .per_node
                .put(
                    OwnedTerm::portable_atom(peer().into()),
                    OwnedTerm::portable_small(7).unwrap(),
                )
                .unwrap()
                .into_version()
                .unwrap();
        }
        assert_eq!(
            resolver.cookie_for(&peer()),
            Err(CookieResolverError::InvalidCookie)
        );
        vm.cookies.write().unwrap().owner = CookieOwner::Absent;
        assert_eq!(
            resolver.cookie_for(&peer()),
            Ok(Some("nocookie".to_owned()))
        );
    }
}
