//! `TokenVault`, a Rust service that issues API tokens for Elixir code.
//!
//! The vault holds a signing key that must never appear in logs, crash dumps,
//! or debugging output. `#[derive(Inspect)]` lets operators look at the
//! vault's live state, and `#[inspect(redact)]` replaces the key with
//! `:"$redacted"` in everything those tools print.
//!
//! Elixir starts the vault with
//! `DreamVM.Native.spawn_link(:token_vault, %{signing_key: key}, :token_vault)`
//! and calls it with `GenServer.call(:token_vault, {:issue, tenant})`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use dreamvm::prelude::*;

/// Requests the vault accepts. In Elixir these are `{:issue, tenant}` and
/// `:stats`.
#[derive(Decode, Encode, Request)]
#[reply(VaultReply)]
enum VaultCall {
    Issue(String),
    Stats,
}

/// Replies the vault sends back: `{:token, token}` or `{:stats, issued}`.
#[derive(Decode, Encode)]
enum VaultReply {
    Token(String),
    Stats(u64),
}

#[derive(Inspect)]
struct TokenVault {
    /// The signing key. Shown as `:"$redacted"` by every inspection tool.
    #[inspect(redact)]
    signing_key: String,
    tokens_issued: u64,
    last_tenant: Option<String>,
}

impl TokenVault {
    /// Derives a token for `tenant` from the signing key and a counter. A
    /// production vault would use an HMAC; the point here is that the token
    /// depends on a secret the service keeps to itself.
    fn issue(&mut self, tenant: String) -> String {
        self.tokens_issued += 1;
        let mut hasher = DefaultHasher::new();
        (&self.signing_key, &tenant, self.tokens_issued).hash(&mut hasher);
        self.last_tenant = Some(tenant.clone());
        format!("{tenant}.{:016x}", hasher.finish())
    }
}

impl TypedGenServer for TokenVault {
    type Calls = VaultCall;
    type Cast = NoMessage;
    type Info = NoMessage;

    /// Lets `DreamVM.Native.inspect_state/1` and crash snapshots render the
    /// fields derived above.
    fn inspect(&self) -> Option<&dyn dreamvm::introspection::DynInspect> {
        Some(self)
    }
}

impl HandleCall<VaultCall> for TokenVault {
    fn handle_call(
        &mut self,
        request: VaultCall,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<VaultReply, Self> {
        let reply = match request {
            VaultCall::Issue(tenant) => VaultReply::Token(self.issue(tenant)),
            VaultCall::Stats => VaultReply::Stats(self.tokens_issued),
        };
        TypedCallReply::Reply(reply)
    }
}

/// The start argument, sent from Elixir as `%{signing_key: key}`.
#[derive(Decode)]
struct VaultConfig {
    signing_key: String,
}

/// Builds the vault from its start argument. The closure runs again for
/// every restart, so each instance gets its own copy of the key.
fn token_vault(config: &VaultConfig) -> ServiceSpec {
    let signing_key = config.signing_key.clone();
    ServiceSpec::typed(move || TokenVault {
        signing_key: signing_key.clone(),
        tokens_issued: 0,
        last_tenant: None,
    })
}

dreamvm::register_service!("token_vault", token_vault);

#[cfg(test)]
mod tests {
    use super::*;

    fn vault(key: &str) -> TokenVault {
        TokenVault {
            signing_key: key.to_owned(),
            tokens_issued: 0,
            last_tenant: None,
        }
    }

    #[test]
    fn tokens_depend_on_the_signing_key_and_the_counter() {
        let (mut a, mut b) = (vault("key-a"), vault("key-b"));
        let first = a.issue("acme".to_owned());
        assert!(first.starts_with("acme."));
        assert_ne!(first, b.issue("acme".to_owned()), "different keys");
        assert_ne!(first, a.issue("acme".to_owned()), "next token");
        assert_eq!(
            first,
            vault("key-a").issue("acme".to_owned()),
            "same inputs"
        );
        assert_eq!(a.tokens_issued, 2);
        assert_eq!(a.last_tenant.as_deref(), Some("acme"));
    }
}
