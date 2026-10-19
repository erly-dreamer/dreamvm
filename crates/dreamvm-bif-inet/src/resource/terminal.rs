//! The directional I/O terminal state machine.

use super::*;

// ---------------------------------------------------------------------------
// SocketState
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IoDirection {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TerminalReason {
    Closed,
    ConnectionReset,
    PacketTooLarge,
}

impl TerminalReason {
    fn into_error(self) -> std::io::Error {
        match self {
            Self::Closed => {
                std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "socket is closed")
            }
            Self::ConnectionReset => std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "connection reset by peer",
            ),
            Self::PacketTooLarge => packet_too_large_error(),
        }
    }
}

/// The inet driver's one-way terminal transition after a reset-like I/O error.
#[derive(Debug, Default)]
pub(super) struct IoTerminal {
    pub(super) read_closed: bool,
    pub(super) write_closed: bool,
    /// A peer EOF or read-side terminal error with `exit_on_close = false`
    /// remains observable as `closed` on every later receive while the write
    /// direction stays open. A shown reset is retained separately in
    /// `delayed_read` only until its first delivery.
    read_half_closed: bool,
    /// An oversized framed packet with `exit_on_close = false` disables the
    /// inet driver's read selection without declaring peer EOF. Later passive
    /// receives therefore remain pending until their own timeout, while the
    /// write direction stays live.
    packet_read_disabled: bool,
    pub(super) delayed_read: Option<TerminalReason>,
    pub(super) delayed_write: Option<TerminalReason>,
    pub(super) active_notice: Option<TerminalReason>,
    /// OTP's `TCP_ADDF_SHUTDOWN_WR_DONE` flag.
    ///
    /// The inet driver sets this only after a queued asynchronous write
    /// shutdown completes (and, unusually, on the immediate syscall-error
    /// arm), not when `TCP_REQ_SHUTDOWN` succeeds immediately. DREAM's current
    /// shutdown API performs only that immediate syscall and has no queued
    /// completion event, so production leaves this false.
    pub(super) shutdown_wr_done: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum NormalizedTerminal {
    Reset,
    ExplicitWriteShutdown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PeerEofDelivery {
    /// This passive receive observed EOF and returns `closed` now.
    PassiveCurrent,
    /// This passive raw receive already has data to return. Preserve `closed`
    /// for the next receive.
    PassiveAfterData,
    /// The background reader owns the read half. Its current active budget
    /// decides between an active notice and a delayed passive result.
    ActiveReader,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IoErrorDelivery {
    /// A synchronous BIF call returns this operation's terminal reason now.
    PassiveCurrent,
    /// The background reader owns the read operation. Its remaining active
    /// budget selects an active notice or a delayed passive receive result.
    ActiveReader,
}

pub(super) fn normalized_terminal(
    direction: IoDirection,
    kind: std::io::ErrorKind,
    shutdown_wr_done: bool,
    windows: bool,
) -> Option<NormalizedTerminal> {
    if kind == std::io::ErrorKind::ConnectionReset
        || (windows && kind == std::io::ErrorKind::ConnectionAborted)
        || (direction == IoDirection::Write
            && kind == std::io::ErrorKind::BrokenPipe
            && !shutdown_wr_done)
    {
        return Some(NormalizedTerminal::Reset);
    }
    if direction == IoDirection::Write && kind == std::io::ErrorKind::BrokenPipe && shutdown_wr_done
    {
        return Some(NormalizedTerminal::ExplicitWriteShutdown);
    }
    None
}

impl SocketInner {
    /// OTP's `TCP_REQ_RECV` on a descriptor that is no longer connected answers
    /// the delayed `closed` (or shown `econnreset`) a failed send left behind
    /// before it falls back to `enotconn` (inet_drv.c:12270-12285).
    pub(crate) fn take_delayed_read_reason(&self) -> Option<&'static str> {
        let mut terminal = self
            .io_terminal
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let reason = terminal.delayed_read.take()?;
        terminal.delayed_write = None;
        Some(match reason {
            TerminalReason::ConnectionReset => "econnreset",
            TerminalReason::Closed | TerminalReason::PacketTooLarge => "closed",
        })
    }

    /// The terminal state a receive would observe, without delivering a delayed
    /// result. An input poll with no receive outstanding must leave the delayed
    /// `closed`/`econnreset` for the next `recv`, as OTP's flag stays set until
    /// `TCP_REQ_RECV` clears it.
    pub(crate) fn peek_current_input(&self) -> Result<(), std::io::Error> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(socket_closed_error());
        }
        let terminal = self
            .io_terminal
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(reason) = terminal.delayed_read {
            return Err(reason.into_error());
        }
        if terminal.read_half_closed && !terminal.read_closed {
            return Err(TerminalReason::Closed.into_error());
        }
        if terminal.read_closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "socket is not connected",
            ));
        }
        Ok(())
    }

    pub(crate) fn preflight_current_input(&self) -> Result<(), std::io::Error> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(socket_closed_error());
        }
        self.preflight_io(IoDirection::Read)
    }

    // inet_drv's prebound close withdraws selection without changing the
    // connected descriptor state. Passive reads may end while its external
    // socket still admits writes; owned sockets retain exit_on_close policy.
    fn closes_on_read_error(&self) -> bool {
        self.exit_on_close
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0
            && !self.socket_fd.prebound()
    }

    pub(crate) fn read_is_terminal(&self) -> bool {
        let terminal = self
            .io_terminal
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        terminal.read_closed || terminal.read_half_closed || terminal.packet_read_disabled
    }

    pub(super) fn preflight_io(&self, direction: IoDirection) -> Result<(), std::io::Error> {
        let mut terminal = self
            .io_terminal
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let delayed = match direction {
            IoDirection::Read => terminal.delayed_read.take(),
            IoDirection::Write if terminal.write_closed => terminal.delayed_write.take(),
            IoDirection::Write => None,
        };
        if let Some(reason) = delayed {
            return Err(reason.into_error());
        }
        if direction == IoDirection::Read && terminal.read_half_closed && !terminal.read_closed {
            return Err(TerminalReason::Closed.into_error());
        }
        let closed = match direction {
            IoDirection::Read => terminal.read_closed,
            IoDirection::Write => terminal.write_closed,
        };
        if closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "socket is not connected",
            ));
        }
        Ok(())
    }

    /// Normalize and serialize a reset-like I/O failure.
    ///
    /// The returned boolean says whether this error went through the terminal
    /// state machine. Non-reset errors retain their original errno and let the
    /// caller use its existing error path.
    pub(super) fn finish_io_error(
        &self,
        direction: IoDirection,
        error: std::io::Error,
        delivery: IoErrorDelivery,
    ) -> (std::io::Error, bool) {
        let (result, terminal, wake) = self.settle_io_error(direction, error, delivery);
        if wake {
            self.shutdown.notify_waiters();
        }
        (result, terminal)
    }

    // Settle state and the descriptor effect while the original ordinary
    // output history may be borrowed. The caller wakes after that loan ends.
    pub(super) fn settle_io_error(
        &self,
        direction: IoDirection,
        error: std::io::Error,
        delivery: IoErrorDelivery,
    ) -> (std::io::Error, bool, bool) {
        let (result, newly_terminal, shutdown) = {
            let mut terminal = self
                .io_terminal
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let already_closed = match direction {
                IoDirection::Read => terminal.read_closed || terminal.read_half_closed,
                IoDirection::Write => terminal.write_closed,
            };
            if already_closed {
                if delivery == IoErrorDelivery::PassiveCurrent {
                    let delayed = match direction {
                        IoDirection::Read => terminal.delayed_read.take(),
                        IoDirection::Write => terminal.delayed_write.take(),
                    };
                    if let Some(reason) = delayed {
                        return (reason.into_error(), true, false);
                    }
                }
                return if direction == IoDirection::Read
                    && terminal.read_half_closed
                    && !terminal.read_closed
                {
                    (TerminalReason::Closed.into_error(), true, false)
                } else {
                    (
                        std::io::Error::new(
                            std::io::ErrorKind::NotConnected,
                            "socket is not connected",
                        ),
                        true,
                        false,
                    )
                };
            }

            let Some(normalized) = normalized_terminal(
                direction,
                error.kind(),
                terminal.shutdown_wr_done,
                cfg!(windows),
            ) else {
                return (error, false, false);
            };

            let reason = if normalized == NormalizedTerminal::Reset
                && self
                    .show_econnreset
                    .load(std::sync::atomic::Ordering::Relaxed)
            {
                TerminalReason::ConnectionReset
            } else {
                TerminalReason::Closed
            };
            let exit_on_close = self.closes_on_read_error();

            match direction {
                IoDirection::Read => {
                    terminal.read_closed = exit_on_close;
                    terminal.read_half_closed = !exit_on_close;
                    terminal.write_closed = exit_on_close;
                    if reason == TerminalReason::Closed {
                        terminal.delayed_write = Some(TerminalReason::Closed);
                    }
                    if delivery == IoErrorDelivery::ActiveReader {
                        if self.active_budget.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                            terminal.active_notice = Some(reason);
                        } else {
                            terminal.delayed_read = Some(reason);
                        }
                    }
                    (
                        reason.into_error(),
                        true,
                        if exit_on_close {
                            std::net::Shutdown::Both
                        } else {
                            std::net::Shutdown::Read
                        },
                    )
                }
                IoDirection::Write => {
                    let active = self.active_budget.load(std::sync::atomic::Ordering::SeqCst) != 0;
                    if active || !self.socket_fd.prebound() {
                        terminal.read_closed = true;
                        terminal.write_closed = true;
                        if active {
                            terminal.active_notice = Some(reason);
                        } else {
                            terminal.delayed_read = Some(reason);
                        }
                    }
                    // A passive prebound driver stays connected after its
                    // write error. Its next operation asks the same kernel
                    // descriptor again, without consuming a synthetic close.
                    (reason.into_error(), true, std::net::Shutdown::Both)
                }
            }
        };

        if newly_terminal {
            let _ = self.socket_fd.shutdown_terminal(shutdown);
        }
        (result, true, newly_terminal)
    }

    /// Serialize an oversized framed packet before waking waiters or releasing
    /// either socket half.
    ///
    /// OTP routes `tcp_remain` packet failures through `tcp_recv_error` with
    /// `EMSGSIZE` (`inet_drv.c:13084-13085`, `13141-13142`). That transition
    /// closes the full descriptor when `exit_on_close` is true and only
    /// deselects reads when it is false. Active delivery publishes the error before
    /// the close notification (`inet_drv.c:12782-12799`).
    pub(super) fn finish_packet_too_large(&self, delivery: IoErrorDelivery) -> std::io::Error {
        let (result, shutdown) = {
            let mut terminal = self
                .io_terminal
                .lock()
                .unwrap_or_else(|error| error.into_inner());

            if terminal.read_closed || terminal.read_half_closed {
                if delivery == IoErrorDelivery::PassiveCurrent
                    && let Some(reason) = terminal.delayed_read.take()
                {
                    return reason.into_error();
                }
                return if terminal.read_half_closed && !terminal.read_closed {
                    TerminalReason::Closed.into_error()
                } else {
                    std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is not connected")
                };
            }

            let exit_on_close = self.closes_on_read_error();
            terminal.read_closed = exit_on_close;
            terminal.read_half_closed = false;
            terminal.packet_read_disabled = !exit_on_close;
            terminal.write_closed = exit_on_close;
            if delivery == IoErrorDelivery::ActiveReader {
                if self.active_budget.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                    terminal.active_notice = Some(TerminalReason::PacketTooLarge);
                } else {
                    terminal.delayed_read = Some(TerminalReason::PacketTooLarge);
                }
            }

            (
                TerminalReason::PacketTooLarge.into_error(),
                exit_on_close.then_some(std::net::Shutdown::Both),
            )
        };

        // `desc_close_read` only deselects read events (inet_drv.c:5083-5098);
        // the descriptor keeps its read half, so a later passive receive waits
        // instead of seeing EOF.
        if let Some(shutdown) = shutdown {
            let _ = self.socket_fd.shutdown_terminal(shutdown);
        }
        self.shutdown.notify_waiters();
        result
    }

    /// Serialize an orderly peer EOF with reset/error terminal transitions.
    ///
    /// A passive receive either returns `closed` immediately or, when it has
    /// already collected raw bytes, leaves one delayed `closed` result. The
    /// background reader publishes a close only while it still has active
    /// delivery budget. `{active, once}` and `{active, N}` readers whose budget
    /// reached zero retain the result for the next passive receive instead.
    pub(super) fn finish_peer_eof(&self, delivery: PeerEofDelivery) -> std::io::Error {
        let (result, shutdown) = {
            let mut terminal = self
                .io_terminal
                .lock()
                .unwrap_or_else(|error| error.into_inner());

            if terminal.read_closed || terminal.read_half_closed {
                if delivery == PeerEofDelivery::PassiveCurrent
                    && let Some(reason) = terminal.delayed_read.take()
                {
                    return reason.into_error();
                }
                return if terminal.read_half_closed && !terminal.read_closed {
                    TerminalReason::Closed.into_error()
                } else {
                    std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is not connected")
                };
            }

            let exit_on_close = self.closes_on_read_error();
            terminal.read_half_closed = true;
            terminal.delayed_write = Some(TerminalReason::Closed);
            if exit_on_close {
                terminal.read_closed = true;
                terminal.write_closed = true;
            }

            match delivery {
                PeerEofDelivery::PassiveCurrent => {}
                PeerEofDelivery::PassiveAfterData => {
                    if exit_on_close {
                        terminal.delayed_read = Some(TerminalReason::Closed);
                    }
                }
                PeerEofDelivery::ActiveReader => {
                    if self.active_budget.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                        terminal.active_notice = Some(TerminalReason::Closed);
                    } else if exit_on_close {
                        terminal.delayed_read = Some(TerminalReason::Closed);
                    }
                }
            }

            (
                TerminalReason::Closed.into_error(),
                if exit_on_close {
                    std::net::Shutdown::Both
                } else {
                    std::net::Shutdown::Read
                },
            )
        };

        let _ = self.socket_fd.shutdown_terminal(shutdown);
        self.shutdown.notify_waiters();
        result
    }

    pub(super) fn claim_active_terminal_notice(&self) -> Option<TerminalReason> {
        self.io_terminal
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active_notice
            .take()
    }

    /// Set the reader's framing budget from `mode` and poke the reader to
    /// re-frame any raw remainder already buffered in `recv_buf` under the
    /// now-current packet/mode options. Called on every active-mode arm
    /// (`setopts`/`connect`). See [`SocketInner::active_budget`] and
    /// [`SocketInner::rearm`].
    pub(crate) fn arm_budget(&self, mode: dreamvm_resources::socket_delivery::ActiveMode) {
        self.active_budget
            .store(active_budget_for(mode), std::sync::atomic::Ordering::SeqCst);
        self.rearm.notify_one();
    }

    /// Force the active reader passive and wait until it returns the read half.
    ///
    /// `controlling_process/2` uses this as its provider-side cutoff. Once the
    /// returned future completes, the reader can no longer publish an
    /// old-owner delivery; bytes observed across the transition remain in the
    /// shared framing buffer for a later re-arm.
    pub(crate) async fn quiesce_active_reader(&self) -> Result<(), ()> {
        self.arm_budget(dreamvm_resources::socket_delivery::ActiveMode::Passive);
        match passive_read_half(self).await {
            Ok(guard) => {
                drop(guard);
                Ok(())
            }
            Err(_) => Err(()),
        }
    }
}
