//! Runs tenant-written Erlang rules inside a `ScriptSandbox`.
//!
//! The sandbox loads the compiled rules once and then evaluates one function
//! call at a time on the calling thread. Every call gets a reduction budget
//! (a count of BEAM work steps), and the sandbox as a whole has a memory
//! quota. Only pure data and math functions are visible to the rules.

use std::fmt;
use std::sync::Arc;

use dreamvm::codec::Decode;
use dreamvm::prelude::{Atom, atom};
use dreamvm::sandbox::{
    AuditEvent, CborVecAuditSink, ExhaustionPolicy, IsolateMemoryQuota, SandboxSurface,
    ScriptCallArgs, ScriptEvalError, ScriptSandbox, ScriptSandboxError,
};

/// The rules in `rules/`, compiled and packed by `build.rs`.
const TENANT_RULES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tenant_rules.zip"));

/// Work allowed for one promotion. A normal rule needs far less.
pub const PROMO_BUDGET_REDS: u64 = 20_000;

/// The reply of `tenant_promo:apply_promo/3`: `{promo, Discount, Total, Rule}`.
#[derive(Debug, Decode, PartialEq, Eq)]
#[term(tag = "promo")]
pub struct PromoQuote {
    pub discount_cents: i64,
    pub total_cents: i64,
    pub rule: Atom,
}

impl fmt::Display for PromoQuote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "discount {}, total {} (rule {})",
            self.discount_cents, self.total_cents, self.rule
        )
    }
}

/// A sandbox holding one tenant's rules, plus the log of what it refused.
pub struct TenantSandbox {
    sandbox: ScriptSandbox,
    audit: Arc<CborVecAuditSink>,
}

impl TenantSandbox {
    pub fn new() -> Result<Self, ScriptSandboxError> {
        let audit = CborVecAuditSink::new();
        let sandbox = ScriptSandbox::builder()
            // Only pure functions (lists, maps, binaries, math) are visible.
            .with_surface(SandboxSurface::PureScript)
            // 2 MiB in total and 256 KiB of binaries; going over fails the call.
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: 2 * 1024 * 1024,
                max_binary_bytes: 256 * 1024,
                on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                ..IsolateMemoryQuota::default()
            })
            // Every refused allocation is written to this log as a CBOR record.
            .with_audit_sink(audit.clone())
            .with_app_zip_bytes(TENANT_RULES)
            .build()?;
        Ok(Self { sandbox, audit })
    }

    /// Price a cart with the tenant's promotion rule.
    pub fn apply_promo(
        &mut self,
        cart_cents: i64,
        items: i64,
        tier: &'static str,
    ) -> Result<PromoQuote, ScriptEvalError> {
        let args = (cart_cents, items, atom(tier));
        self.sandbox
            .eval_call("tenant_promo", "apply_promo", args, PROMO_BUDGET_REDS)
    }

    /// Call any loaded function with a chosen budget, decoding the result as `Out`.
    pub fn call<Args, Out>(
        &mut self,
        module: &str,
        function: &str,
        args: Args,
        budget_reds: u64,
    ) -> Result<Out, ScriptEvalError>
    where
        Args: ScriptCallArgs,
        Out: for<'a> Decode<'a>,
    {
        self.sandbox.eval_call(module, function, args, budget_reds)
    }

    /// The events the sandbox recorded so far, oldest first.
    pub fn audit_events(&self) -> Vec<AuditEvent> {
        let records = self
            .audit
            .decode_records()
            .expect("the sandbox writes well-formed records");
        records.into_iter().map(|record| record.event).collect()
    }
}
