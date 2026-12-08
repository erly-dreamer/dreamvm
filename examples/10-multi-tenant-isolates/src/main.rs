#![forbid(unsafe_code)]

mod tenant_pool;

use dreamvm::prelude::{Atom, atom};
use dreamvm::sandbox::IsolateOutcome;

use tenant_pool::Tenant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run()?;
    Ok(())
}

fn run() -> Result<i64, Box<dyn std::error::Error>> {
    let scorer = Tenant::new(1, 4_000, 256 * 1024)?;
    let reviewer = Tenant::new(2, 1_000, 64 * 1024)?;

    let first = scorer.call::<(Atom, i64)>("score", (25_000_i64,))?;
    let IsolateOutcome::FuelExhausted { consumed_reds } = first else {
        return Err(format!("expected the scorer to yield, got {first:?}").into());
    };
    println!("Scorer yielded after {consumed_reds} reductions");

    let reservation = reviewer.call::<Atom>("reserve_bytes", (128 * 1024_i64,))?;
    if reservation != IsolateOutcome::Completed(atom("system_limit")) {
        return Err(format!("expected the reviewer to refuse 128 KiB, got {reservation:?}").into());
    }
    println!("Reviewer refused 128 KiB under its 64 KiB binary cap");

    // Give the parked call another bounded turn each time it runs out of fuel.
    let mut score = first;
    for _ in 0..16 {
        if !matches!(score, IsolateOutcome::FuelExhausted { .. }) {
            break;
        }
        score = scorer.resume()?;
    }
    let IsolateOutcome::Completed(score) = score else {
        return Err(format!("expected a completed score, got {score:?}").into());
    };
    println!("Scorer resumed and returned {score:?}");

    let (send, receive) = scorer.vm.connect_bridge(reviewer.vm.isolate_id(), 128);
    let bytes = send.send(&score)?;
    let score = reviewer
        .vm
        .bridge_recv::<(Atom, i64)>(&receive)?
        .ok_or("expected the reviewer to receive the score")?;
    let reviewed = reviewer.call("review_score", (score,))?;
    let IsolateOutcome::Completed(reviewed) = reviewed else {
        return Err(format!("expected a reviewed score, got {reviewed:?}").into());
    };
    println!("Reviewer received {bytes} ETF bytes and returned {reviewed:?}");
    Ok(reviewed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewer_adds_ten_to_the_resumed_scorers_total() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(run()?, 312_512_510);
        Ok(())
    }
}
