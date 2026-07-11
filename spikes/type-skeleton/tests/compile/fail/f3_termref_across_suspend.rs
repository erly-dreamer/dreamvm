// F3 -- a slot-sourced TermRef<'a> held across a suspend verb (sleep). Same law
// as F2, in the raw-view spelling: the view borrows &Env, sleep needs &mut Env.

use dreamvm_native::*;

fn use_term(_t: TermRef<'_>) {}

fn body(env: &mut Env<'_, CanSuspend>) -> Result<(), ExitReason> {
    let t: TermRef<'_> = env.term_ref(0)?; // borrows &Env (slot backing)
    env.sleep(10); // ERROR: t still borrows env
    use_term(t); // force t to outlive the suspend
    Ok(())
}

fn main() {}
