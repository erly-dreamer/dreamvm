//! Walkthrough: evaluating tenant promotion rules in a sandbox.
//!
//! `main` builds one `TenantSandbox` and runs Steps 1 to 4 on the calling
//! thread. Each step prints what happened. The tests at the bottom check the
//! same results.

#![forbid(unsafe_code)]

mod sandbox_runner;

use dreamvm::codec::{Bytes, OwnedTerm};
use dreamvm::sandbox::{AuditEvent, ScriptEvalError};

use sandbox_runner::{PromoQuote, TenantSandbox};

/// Work allowed for one call to a rogue rule.
const PROBE_BUDGET_REDS: u64 = 2_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut rules = TenantSandbox::new()?;
    step_1_apply_promo(&mut rules)?;
    step_2_block_host_access(&mut rules);
    step_3_stop_runaway_rules(&mut rules)?;
    step_4_read_audit_log(&rules);
    Ok(())
}

// Step 1: price a 120.00 cart of 3 items for a gold member. The call runs
// on this thread and the reply decodes straight into `PromoQuote`.
fn step_1_apply_promo(rules: &mut TenantSandbox) -> Result<PromoQuote, ScriptEvalError> {
    let quote = rules.apply_promo(12_000, 3, "gold")?;
    println!("Step 1: gold member, 3 items, cart 12000: {quote}");
    Ok(quote)
}

// Step 2: a rule that calls `os:cmd/1` fails with `error:undef`, because the
// pure surface hides that function. Calling `erlang:self/0` directly from
// Rust is refused before any code runs.
fn step_2_block_host_access(rules: &mut TenantSandbox) -> (ScriptEvalError, ScriptEvalError) {
    let shell = rules
        .call::<_, OwnedTerm>("rogue_tenant", "try_shell", (), PROBE_BUDGET_REDS)
        .expect_err("the pure surface hides os:cmd/1");
    let self_pid = rules
        .call::<_, OwnedTerm>("erlang", "self", (), PROBE_BUDGET_REDS)
        .expect_err("the pure surface hides erlang:self/0");
    let raised = match &shell {
        ScriptEvalError::Exception { class, reason } => match reason.as_atom() {
            Some(reason) => format!("raised {class}:{reason}"),
            None => format!("raised {class}"),
        },
        other => other.to_string(),
    };
    println!("Step 2: try_shell() {raised}; erlang:self() refused: {self_pid}");
    (shell, self_pid)
}

// Step 3: an endless loop stops when its budget runs out, and a 1 MiB binary
// is refused by the 256 KiB binary quota. The sandbox keeps working after both.
fn step_3_stop_runaway_rules(
    rules: &mut TenantSandbox,
) -> Result<(ScriptEvalError, ScriptEvalError, PromoQuote), ScriptEvalError> {
    let spin = rules
        .call::<_, i64>("rogue_tenant", "spin_forever", (0_i64,), PROBE_BUDGET_REDS)
        .expect_err("an endless loop runs out of budget");
    let bomb = rules
        .call::<_, Bytes>(
            "rogue_tenant",
            "binary_bomb",
            (1024 * 1024_i64,),
            PROBE_BUDGET_REDS,
        )
        .expect_err("a 1 MiB binary exceeds the 256 KiB quota");
    let quote = rules.apply_promo(15_000, 12, "standard")?;
    println!("Step 3: spin_forever(0): {spin}; binary_bomb(1 MiB): {bomb}");
    println!("Step 3: the sandbox still works: standard member, 12 items, cart 15000: {quote}");
    Ok((spin, bomb, quote))
}

// Step 4: the audit log attached in `TenantSandbox::new` recorded the refused
// allocation, so an operator can see which tenant hit which limit.
fn step_4_read_audit_log(rules: &TenantSandbox) -> Vec<AuditEvent> {
    let events = rules.audit_events();
    for event in &events {
        println!("Step 4: audit event {event:?}");
    }
    events
}

#[cfg(test)]
mod tests {
    use dreamvm::prelude::atom;

    use super::*;

    #[test]
    fn promotion_rules_return_typed_quotes() -> Result<(), Box<dyn std::error::Error>> {
        let mut rules = TenantSandbox::new()?;
        let gold = PromoQuote {
            discount_cents: 1_800,
            total_cents: 10_200,
            rule: atom("gold_member"),
        };
        assert_eq!(step_1_apply_promo(&mut rules)?, gold);
        assert_eq!(
            rules.apply_promo(12_000, 3, "standard")?.rule,
            atom("big_cart")
        );
        assert_eq!(rules.apply_promo(900, 1, "standard")?.discount_cents, 0);
        Ok(())
    }

    #[test]
    fn host_functions_are_hidden_from_tenant_code() -> Result<(), Box<dyn std::error::Error>> {
        let mut rules = TenantSandbox::new()?;
        let (shell, self_pid) = step_2_block_host_access(&mut rules);
        assert!(
            matches!(&shell, ScriptEvalError::Exception { class, reason }
                if class == "error" && reason.as_atom().is_some_and(|a| a.as_str() == "undef")),
            "try_shell: {shell:?}"
        );
        assert!(
            matches!(&self_pid, ScriptEvalError::Undef { module, function, arity: 0 }
                if module == "erlang" && function == "self"),
            "erlang:self: {self_pid:?}"
        );
        Ok(())
    }

    #[test]
    fn budgets_and_quotas_stop_runaway_rules_and_are_audited()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut rules = TenantSandbox::new()?;
        let (spin, bomb, quote) = step_3_stop_runaway_rules(&mut rules)?;
        assert_eq!(
            spin,
            ScriptEvalError::FuelExhausted {
                budget_reds: PROBE_BUDGET_REDS
            }
        );
        assert_eq!(bomb, ScriptEvalError::MemoryQuotaExceeded);
        assert_eq!(quote.rule, atom("bulk_order"));

        let refusals: Vec<_> = step_4_read_audit_log(&rules)
            .into_iter()
            .filter_map(|event| match event {
                AuditEvent::MemoryHardRefusal {
                    category,
                    requested,
                    limit,
                    ..
                } => Some((category, requested, limit)),
                _ => None,
            })
            .collect();
        assert_eq!(
            refusals,
            [("binary_bytes".to_owned(), 1024 * 1024, 256 * 1024)]
        );
        Ok(())
    }
}
