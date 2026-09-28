# dreamvm-mailbox

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-mailbox` contains the process-independent `SweepAction<F>` decision:
keep a message in place, remove it, or forward it to a target. It owns no term,
inbox entry, queue cursor, or process identity. The process inbox owns those
values and preserves receive and signal order.

Selected mailbox receive, scan, and transfer operate through the process-owned
inbox and its complete root inventory. A forwarding caller must use ordinary
send publication so the destination owns the delivered value. The retired
`Term`-carrying receive result and sweep removal types are absent from this
crate; they cannot serve as a second mailbox ownership route.

The value crate imposes no mailbox capacity. DREAM's optional
`max_message_queue_len` is scheduler policy and defaults to off, preserving
OTP's unbounded message-count behavior. See
[mailbox OOM resilience](../design/otp-surface/mailbox-oom-resilience.md).
