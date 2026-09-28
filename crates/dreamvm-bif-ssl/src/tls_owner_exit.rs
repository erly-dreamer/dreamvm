// VM-owned TLS socket and listener teardown. The same terminal runs in
// selected and inverse-gated compositions.

/// A TLS socket victim of the owner-EOL sweep, snapshotted under the registry
/// lock: connected sockets close via their inner halves; staged-handshake
/// sockets drop the resource to release the raw TCP transport.
enum SocketVictim {
    Connected {
        key: usize,
        inner: TlsSocketInner,
        delivery_id: Option<u64>,
    },
    Handshaking {
        key: usize,
        res: Resource<TlsSocketState>,
    },
}

/// Close and deregister every TLS socket and listener owned by `owner`,
/// returning the number of resources released.
///
/// The TLS counterpart of `dreamvm_bif_inet::close_owned_sockets_for_owner`,
/// called from the same scheduler process-exit path. A process that opened a
/// TLS socket or listener and exits without `ssl:close/1` would otherwise leak
/// the OS fd, the `TlsSocketState`/`TlsListenerState`, and (for an active
/// socket) its `socket_delivery` reader task, because the resource tables hold
/// a `Resource<T>` clone the GC drop hook (correctly) never collects while the
/// table entry is live.
///
/// For each matching entry it deregisters active-mode delivery, closes the fd
/// via the inner halves (the `ssl:close/1` path), and removes the table entry.
///
/// ## Leak-direction safety
///
/// - A socket already closed via `ssl:close/1` is no longer in the table, so the
///   sweep does not find it (no double-close; the close fns are idempotent
///   regardless).
/// - Only entries whose recorded owner equals `owner` are touched. A socket
///   handed off via `ssl:controlling_process/2` is attributed to the new owner,
///   so the original process's exit does not tear down a live connection.
///
/// ## Performance
///
/// O(n) scan per process exit (n = live TLS sockets + listeners); the tables are
/// keyed by `Arc` pointer rather than owner. Add an owner-to-keys index if this
/// scan becomes visible in process-exit profiles.
///
/// OTP releases the fd from the `ssl_connection` owner-monitor terminate path
/// when the owning process goes down.
///
/// # Panics
///
/// Panics if `registry`'s socket or listener mutex is poisoned, which only
/// happens if a prior holder of that lock panicked while it was held.
pub fn close_owned_sockets_for_owner(
    registry: &TlsRegistry,
    owner: &dreamvm_term::Pid,
    handle: &tokio::runtime::Handle,
) -> usize {
    let mut closed = 0usize;

    // Sockets: snapshot (key, inner-handle, delivery_id) for owner matches under
    // the lock, then deregister + remove the table entry synchronously, and
    // spawn a fire-and-forget close task for the async close_notify. The
    // process is already dead; there is no caller to resume, so fire-and-forget
    // is the correct shape (no trap_io -- that needs a live process slot).
    let socket_victims: Vec<SocketVictim> = registry
        .sockets
        .lock()
        .expect("tls socket registry poisoned")
        .iter()
        .filter_map(|(key, res)| {
            res.with_value(|ss| {
                if ss.owner().as_ref() != Some(owner) {
                    return None;
                }
                // A connected socket is torn down via its inner halves; a socket
                // still paused in a staged handshake has no split stream -- drop
                // the resource (closing the raw TCP transport / `StartHandshake`).
                if ss.is_connected() {
                    Some(SocketVictim::Connected {
                        key: *key,
                        inner: ss.clone_inner(),
                        delivery_id: ss.delivery_id(),
                    })
                } else {
                    Some(SocketVictim::Handshaking {
                        key: *key,
                        res: res.clone(),
                    })
                }
            })
            .ok()
            .flatten()
        })
        .collect();

    for victim in socket_victims {
        match victim {
            SocketVictim::Connected {
                key,
                inner,
                delivery_id,
            } => {
                if let Some(id) = delivery_id {
                    socket_delivery::deregister(id);
                }
                // Tombstone the allocation exactly as `ssl:close/1` does, so a
                // later `ssl:recv` on a surviving term answers `{error, closed}`
                // regardless of which path closed the socket. The `inner` clone
                // below keeps the halves alive independently of the resource.
                if let Some(res) = registry.remove_socket(key) {
                    res.close();
                }
                // Fire-and-forget: the process is dead; we just need the
                // close_notify to eventually go on the wire. The `inner` Arc
                // keeps the halves alive until the spawned task finishes.
                handle.spawn(async move { tls_socket_close(&inner).await });
                closed += 1;
            }
            SocketVictim::Handshaking { key, res } => {
                registry.remove_socket(key);
                // Force-close drops the `PausedHandshake` (and its
                // `StartHandshake`) now, releasing the raw TCP fd rather than
                // waiting on the last GC-held `ResourceRef`.
                res.close();
                closed += 1;
            }
        }
    }

    // Listeners: same shape, no delivery registration to clear.
    // tls_listener_close is synchronous (no async I/O).
    let listener_victims: Vec<(usize, TlsListenerCell, std::net::SocketAddr)> = registry
        .listeners
        .lock()
        .expect("tls listener registry poisoned")
        .iter()
        .filter_map(|(key, res)| {
            res.with_value(|ls| {
                if ls.owner().as_ref() == Some(owner) {
                    let (cell, _acceptor, _io_accounting) = ls.clone_inner();
                    Some((*key, cell, ls.local_addr()))
                } else {
                    None
                }
            })
            .ok()
            .flatten()
        })
        .collect();

    for (key, cell, local_addr) in listener_victims {
        tracing::trace!(
            target: "dreamvm_bif_ssl::listener_close",
            pid = ?owner,
            port = local_addr.port(),
            kind = "tls",
            site = "owner_eol",
            "listener_close",
        );
        tls_listener_close(&cell);
        // Same tombstone as the explicit-close path: a listen socket released
        // because its owner exited still answers `{error, closed}` to a later
        // accept on a surviving copy of the term.
        if let Some(res) = registry.remove_listener(key) {
            res.close();
        }
        closed += 1;
    }

    closed
}
