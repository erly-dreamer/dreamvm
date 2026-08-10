//! Compile-pass: `#[bif(wants_process = true)]` generates a valid process-
//! aware registry shim.
//!
//! Exercises three cases:
//!   1. arity = 0: caller + table only (erlang:self/0 shape).
//!   2. arity = 1: caller + 1 Erlang arg + table.
//!   3. arity = 3: caller + 3 Erlang args + table (erlang:spawn/3 shape).
//!
//! The BIF bodies take a call-scoped `&mut ResidentOps`: the
//! `wants_process` expansion emits a `ProcessBifRegistration` whose `func` is
//! typed `fn(&Pid, &[Term], &mut ResidentOps) -> NativeOutcome`, so the shim's
//! capability type must be the concrete semantic resident surface for the
//! registration to typecheck. (Before the registration was emitted, a fake
//! unconstrained context stood in; that shortcut no longer matches the
//! registration's `func` signature.)
//!
//! The shims are invoked in `main` to confirm the full generated signature
//! compiles end to end, not just at the item definition level.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_process::{ProcessTable, ResidentOps};
use dreamvm_term::{Pid, Term};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// BIF definitions
// ---------------------------------------------------------------------------

/// Case 1: arity = 0, no Erlang args between caller and table.
#[bif(
    module = "erlang",
    name = "self",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn bif_test_self(caller: &Pid, _residents: &mut ResidentOps<'_>) -> Result<Term, Exception> {
    Ok(Term::pid(caller.clone()))
}

/// Case 2: arity = 1, one Erlang arg.
#[bif(
    module = "erlang",
    name = "echo",
    arity = 1,
    cost = "len(arg1)",
    wants_process = true
)]
fn bif_test_echo(_caller: &Pid, val: u64, _residents: &mut ResidentOps<'_>) -> Result<u64, Exception> {
    Ok(val)
}

/// Case 3: arity = 3, three Erlang args (mirrors erlang:spawn/3 shape).
#[bif(
    module = "erlang",
    name = "spawn",
    arity = 3,
    cost = 5,
    wants_process = true
)]
fn bif_test_spawn(
    _caller: &Pid,
    _module: Term,
    _function: Term,
    _args: Term,
    _residents: &mut ResidentOps<'_>,
) -> Result<Term, Exception> {
    Err(Exception::error(Term::int(42)))
}

// ---------------------------------------------------------------------------
// Call-site exercise
// ---------------------------------------------------------------------------

fn main() {
    let _declaration: dreamvm_error::BifDeclaration = BIF_TEST_SELF_BIF;
    let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
    let caller = table
        .identity_domain()
        .mint_pid(1, 0)
        .expect("valid local caller");
    let mut residents = ResidentOps::bind(&mut table, None);

    // Case 1: self/0 -- no args from args slice.
    let _r = bif_test_self_shim(&caller, &[], &mut residents);

    // Case 2: echo/1 -- one Term arg.
    let arg = Term::int(99);
    let _r = bif_test_echo_shim(&caller, &[arg], &mut residents);

    // Case 3: spawn/3 -- three Term args.
    let nil = Term::nil();
    let _r = bif_test_spawn_shim(
        &caller,
        &[nil.clone(), nil.clone(), nil.clone()],
        &mut residents,
    );
}
