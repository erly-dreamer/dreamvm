//! Selected classic inet statistics over the existing resource owners.
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotId, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
use dreamvm_resources::{Resource, ResourceState};
use dreamvm_term::RegionSetTermBuildRejection;
use erly_symbols::Atom;

const KEYS: [&str; 10] = [
    "recv_oct",
    "recv_cnt",
    "recv_max",
    "recv_avg",
    "recv_dvi",
    "send_oct",
    "send_cnt",
    "send_max",
    "send_avg",
    "send_pend",
];

fn start<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    default: bool,
) -> NativeOutcome<'call> {
    let classic = args.with_term_ref(0, |value| {
        use dreamvm_term::RegionSetTermProjectionRejection;
        match crate::classic_port::selected_socket_input(value)? {
            Some(crate::classic_port::SelectedSocketInput::Live {
                resource: reference,
                ..
            }) => {
                return Ok::<_, RegionSetTermProjectionRejection>(Some(
                    crate::tcp::lookup_socket(&reference).is_some()
                        || crate::tcp::lookup_listener(&reference).is_some()
                        || crate::udp::lookup_udp(&reference).is_some()
                        || crate::tcp::is_closed_handle_pub(&reference),
                ));
            }
            Some(crate::classic_port::SelectedSocketInput::ClosedPort(_)) => {
                // prim_inet:getstat/2 guards the Port term, not driver liveness.
                // Retain normal statistics validation before the closed-driver
                // projection returns einval.
                return Ok(Some(true));
            }
            Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)) => return Ok(None),
            None => {}
        }
        if value.tuple_arity()? == Some(3) {
            let tag = value
                .with_tuple_element(0, |part| part.as_atom())?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)??;
            let module = value
                .with_tuple_element(1, |part| part.as_atom())?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)??;
            if tag.is_some_and(|tag| tag.as_str() == "$inet") && module.is_some() {
                return Ok(None);
            }
        }
        Ok(Some(false))
    });
    let invalid_socket = match classic {
        Ok(Ok(Some(valid))) => !valid,
        Ok(Ok(None)) => return NativeOutcome::NotHandled,
        _ => {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
                .expect("statistics projection leaves the terminal available");
        }
    };
    let malformed_stats = if default {
        false
    } else {
        match args.with_term_ref(1, |value| value.class()) {
            Ok(Ok(
                dreamvm_term::LexicalTermClass::Nil | dreamvm_term::LexicalTermClass::ListCell,
            )) => false,
            Ok(Ok(_)) => true,
            _ => {
                return call
                    .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
                    .expect("statistics shape projection leaves the terminal available");
            }
        }
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed {
        default,
        argument_failure: invalid_socket || malformed_stats,
    }))
}

/// Read the canonical classic driver statistics in OTP default order.
#[dreamvm_bif_macro::bif(module = "inet", name = "getstat", arity = 1, cost = 2)]
pub fn getstat_1<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start(call, args, true)
}
/// Validate all requested names before reading one socket statistics cohort.
#[dreamvm_bif_macro::bif(module = "inet", name = "getstat", arity = 2, cost = 2)]
pub fn getstat_2<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start(call, args, false)
}

struct Seed {
    default: bool,
    argument_failure: bool,
}
impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        3
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 => Some(YieldingRootSeed::Argument(0)),
            1 => Some(if self.default {
                YieldingRootSeed::Nil
            } else {
                YieldingRootSeed::Argument(1)
            }),
            2 => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        maps: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [socket, cursor, output] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let mut keys = Vec::new();
        if self.default {
            keys.try_reserve_exact(KEYS.len())
                .map_err(|_| YieldingResumeFailure::Build)?;
            keys.extend(0..KEYS.len());
        }
        Ok(Box::new(Query {
            socket: *socket,
            cursor: *cursor,
            output: *output,
            pending: None,
            keys,
            values: None,
            next: None,
            validated: self.default,
            argument_failure: self.argument_failure,
            default: self.default,
            default_stats_ready: false,
        }))
    }
}
struct Query {
    socket: YieldingRootId,
    cursor: YieldingRootId,
    output: YieldingRootId,
    pending: Option<YieldingRootId>,
    keys: Vec<usize>,
    values: Option<[u64; 10]>,
    next: Option<usize>,
    validated: bool,
    argument_failure: bool,
    default: bool,
    default_stats_ready: bool,
}
impl Query {
    fn error(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reason: &'static str,
        work: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_term(&[], |builder, _| {
            let error = builder.atom(Atom::known("error"))?;
            let reason = builder.atom(Atom::known(reason))?;
            let result = builder.tuple(&[error, reason])?;
            builder.select_result(result)
        })?;
        Ok(YieldingBifStep::Complete { reductions: work })
    }
}
impl YieldingBifContinuation for Query {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.argument_failure {
            let stats = if self.default {
                if !self.default_stats_ready {
                    context.replace_root(self.output, &[], |builder, _| {
                        let mut list = builder.nil()?;
                        for key in KEYS.iter().rev() {
                            let key = builder.atom(Atom::known(key))?;
                            list = builder.cons(key, list)?;
                        }
                        builder.select_result(list)
                    })?;
                    self.default_stats_ready = true;
                }
                self.output
            } else {
                self.cursor
            };
            context.raise_inet_stats_function_clause(
                stats,
                dreamvm_error::InetStatsFunctionClauseKind::Argument,
            )?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        let mut work = 0u32;
        while work < 256 {
            if !self.validated {
                if let Some(head) = self.pending {
                    let atom = context.atom_identity(head)?;
                    let Some(index) = atom
                        .as_ref()
                        .and_then(|atom| KEYS.iter().position(|key| *key == atom.as_str()))
                    else {
                        return self.error(context, "einval", work);
                    };
                    self.keys
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Build)?;
                    self.keys.push(index);
                    context.release_root(head)?;
                    self.pending = None;
                    work += 1;
                    continue;
                }
                match context.pop_list_root(self.cursor)? {
                    YieldingListCell::Cons { head } => self.pending = Some(head),
                    YieldingListCell::Nil => self.validated = true,
                    YieldingListCell::Improper => {
                        context.raise_inet_stats_function_clause(
                            self.cursor,
                            dreamvm_error::InetStatsFunctionClauseKind::ImproperTail {
                                encoded_names: self.keys.len(),
                            },
                        )?;
                        return Ok(YieldingBifStep::Complete { reductions: work });
                    }
                }
                work += 1;
                continue;
            }
            if self.values.is_none() {
                let Some(resource) =
                    crate::classic_port::yielding_socket_resource(context, self.socket)?
                else {
                    return self.error(context, "einval", work);
                };
                let Some(values) = stats_values(&resource) else {
                    return self.error(context, "einval", work);
                };
                self.values = Some(values);
                self.next = Some(self.keys.len());
            }
            let next = self.next.ok_or(YieldingResumeFailure::BackendInvariant)?;
            if next == 0 {
                context.return_term(&[self.output], |builder, roots| {
                    let ok = builder.atom(Atom::known("ok"))?;
                    let list = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let result = builder.tuple(&[ok, list])?;
                    builder.select_result(result)
                })?;
                return Ok(YieldingBifStep::Complete { reductions: work });
            }
            let index = self.keys[next - 1];
            let value = self.values.ok_or(YieldingResumeFailure::BackendInvariant)?[index];
            context.replace_root(self.output, &[self.output], |builder, roots| {
                let tail = builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let name = builder.atom(Atom::known(KEYS[index]))?;
                let value = builder.unsigned_integer(value)?;
                let pair = builder.tuple(&[name, value])?;
                let list = builder.cons(pair, tail)?;
                builder.select_result(list)
            })?;
            self.next = Some(next - 1);
            work += 1;
        }
        Ok(YieldingBifStep::Yielded { reductions: work })
    }
}

/// The ten driver counters for a live TCP socket, listener or UDP socket.
/// `None` when the socket is unknown or closed, including a close that lands
/// between the registry lookup and the read: OTP answers a closed port with
/// `einval`.
fn stats_values(resource: &dreamvm_term::ResourceRef) -> Option<[u64; 10]> {
    if let Some(socket) = crate::tcp::lookup_socket(resource) {
        snapshot(&socket, |socket| socket.inner().stats.snapshot())
    } else if let Some(listener) = crate::tcp::lookup_listener(resource) {
        snapshot(&listener, |_| [0; 10])
    } else if let Some(socket) = crate::udp::lookup_udp(resource) {
        // packet_inet_output never enqueues into the driver output queue.
        snapshot(&socket, |socket| socket.inner().stats.snapshot())
    } else {
        None
    }
}

fn snapshot<T: ResourceState>(
    resource: &Resource<T>,
    read: impl FnOnce(&T) -> [u64; 10],
) -> Option<[u64; 10]> {
    resource.with_value(read).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::{AcceptedStream, SocketState};
    use std::sync::Arc;

    #[tokio::test]
    async fn snapshot_of_a_socket_closed_after_lookup_is_none() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connect = tokio::net::TcpStream::connect(listener.local_addr().unwrap());
        let (client, accepted) = tokio::join!(connect, listener.accept());
        let _client = client.unwrap();
        let (server, _) = accepted.unwrap();
        let socket = Resource::new_unregistered(
            SocketState::new(
                AcceptedStream::Tcp(server),
                None,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            )
            .expect("socket state"),
        );
        let read = |socket: &SocketState| socket.inner().stats.snapshot();
        assert_eq!(snapshot(&socket, read), Some([0; 10]));
        socket.close();
        assert_eq!(snapshot(&socket, read), None);
    }

    #[tokio::test]
    async fn listener_closed_after_lookup_has_no_stats() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let state = crate::resource::ListenerState::new(
            crate::resource::ListenerKind::Tcp(Arc::new(listener)),
            crate::resource::Endpoint::Inet(address),
            None,
            crate::resource::SoftOpts::default(),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        );
        let resource = Resource::new_unregistered(state);
        let registry = crate::tcp::current_or_standalone_tcp_registry();
        let rref = crate::tcp::test_register_listener_on(&registry, resource.clone());
        assert_eq!(stats_values(&rref), Some([0; 10]));
        // The close lands after the registry still answers the lookup.
        resource.close();
        assert_eq!(stats_values(&rref), None);
    }
}
