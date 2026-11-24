//! Substrate-neutral spawn options.

/// Substrate-neutral options for spawning a local process.
///
/// `trap_exit` is the universal OTP concept (`process_flag(trap_exit, true)`):
/// when set, exit signals arrive as messages
/// ([`SubstrateEvent::Exit`](crate::substrate::SubstrateEvent::Exit)) instead of
/// terminating the process. A substrate maps this onto its native mailbox /
/// process options (`erly-node-blocking` maps it to `MailboxOptions::trap_exit`;
/// a foreign VM maps it to its own process-flag table).
#[derive(Debug, Clone, Default)]
pub struct SpawnOptions {
    /// Deliver exit signals as messages instead of terminating the process.
    pub trap_exit: bool,
}
