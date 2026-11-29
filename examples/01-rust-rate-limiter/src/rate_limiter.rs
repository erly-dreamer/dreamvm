//! A token-bucket rate limiter for one workspace, written as a typed DREAM
//! service.
//!
//! Each workspace gets its own `RateLimiter` process. The process owns its
//! bucket outright and handles one message at a time, so the fields below are
//! plain integers rather than values behind a `Mutex`.

use std::time::{Duration, Instant};

use dreamvm::prelude::*;

/// Asks whether a request costing `cost` tokens may run now. This is a call:
/// the caller waits for a `QuotaDecision`.
#[derive(Clone, Debug, Encode, Decode, Request)]
#[term(tuple)]
#[reply(QuotaDecision)]
pub struct CheckQuota {
    pub cost: u32,
}

/// The rate limiter's answer to `CheckQuota`.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub enum QuotaDecision {
    /// The request may run; `remaining` tokens are left in the bucket.
    Allowed { remaining: u32 },
    /// The bucket is short; enough tokens will have refilled after this many
    /// milliseconds.
    RetryAfterMs(u64),
    /// The request costs more than a full bucket holds, so waiting cannot help.
    ExceedsCapacity { capacity: u32 },
}

/// Adds extra tokens, for example after a billing webhook reports that the
/// workspace bought a burst pack. This is a cast: the sender does not wait.
#[derive(Clone, Debug, Encode, Decode)]
#[term(tuple)]
pub struct GrantBurstCredits {
    pub credits: u32,
}

/// One workspace's bucket. It refills by one token every `refill_every`, up to
/// `capacity`. Burst credits may lift it above `capacity` until they are spent.
pub struct RateLimiter {
    capacity: u32,
    tokens: u32,
    refill_every: Duration,
    last_refill: Instant,
}

impl RateLimiter {
    /// A full bucket.
    pub fn new(capacity: u32, refill_every: Duration) -> Self {
        Self {
            capacity,
            tokens: capacity,
            refill_every,
            last_refill: Instant::now(),
        }
    }

    /// Adds the tokens that accumulated since the last refill.
    fn refill(&mut self) {
        let earned = self.last_refill.elapsed().as_millis() / self.refill_every.as_millis();
        let earned = u32::try_from(earned).unwrap_or(u32::MAX);
        if earned > 0 {
            self.last_refill += self.refill_every * earned;
            if self.tokens < self.capacity {
                self.tokens = self.tokens.saturating_add(earned).min(self.capacity);
            }
        }
    }

    /// How long until `missing` more tokens have refilled.
    fn wait_for(&self, missing: u32) -> Duration {
        (self.refill_every * missing).saturating_sub(self.last_refill.elapsed())
    }
}

impl TypedGenServer for RateLimiter {
    type Calls = CheckQuota;
    type Cast = GrantBurstCredits;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        grant: GrantBurstCredits,
        _: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        // Count the tokens earned so far first, so the grant adds to them.
        self.refill();
        self.tokens = self.tokens.saturating_add(grant.credits);
        TypedAction::Continue
    }
}

impl HandleCall<CheckQuota> for RateLimiter {
    fn handle_call(
        &mut self,
        request: CheckQuota,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<QuotaDecision, Self> {
        self.refill();
        let decision = if request.cost <= self.tokens {
            self.tokens -= request.cost;
            QuotaDecision::Allowed {
                remaining: self.tokens,
            }
        } else if request.cost > self.capacity {
            // Burst credits could have covered it, but refill stops at capacity.
            QuotaDecision::ExceedsCapacity {
                capacity: self.capacity,
            }
        } else {
            let wait = self.wait_for(request.cost - self.tokens);
            QuotaDecision::RetryAfterMs(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX))
        };
        TypedCallReply::Reply(decision)
    }
}
