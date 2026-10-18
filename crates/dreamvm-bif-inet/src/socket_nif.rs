//! Native host for the modern `socket` API through `prim_socket`.
//!
//! OTP's `socket.erl` delegates to `prim_socket.erl` and its `esock` NIF.
//! DREAM does not implement the C NIF ABI; this module hosts the supported
//! IPv4 and IPv6 stream/datagram operations and Unix-domain streams directly
//! in Rust.
//!
//! ## Public wrappers and private NIF entries
//!
//! `socket.erl` calls the `prim_socket` public functions (`prim_socket:open/4`,
//! `bind/2`, `connect/3`, `accept/2`, `send/4`, `recv/4`, ...) **cross-module**
//! (`call_ext`), which DREAM's merged BIF table dispatches. The
//! selected interpreter also intercepts local calls into declared `-nifs`
//! entries. Most socket operations still use public entry points, whose
//! parsers operate directly on the Erlang arguments. The private
//! `nif_supports/1` entry serves OTP's `prim_socket:init/0` at boot, so its
//! `persistent_term` encode tables reflect this host's numeric capabilities.
//!
//! ## Async stance (resilience: no `block_on` on a scheduler thread)
//!
//! Two styles of wait-bearing op coexist:
//!
//! - `send`, `recv`, `recvfrom`, `accept`, and `connect` implement OTP's
//!   `select` async protocol directly (see "Async select-protocol delivery"
//!   below). They never block:
//!   a non-blocking attempt runs on the scheduler thread and, on would-block,
//!   returns the operation's `select` result and arms an off-scheduler
//!   readiness future that delivers `{'$socket', Socket, select, Handle}` (or
//!   `abort`) when the fd is ready. This is *required* for the `nowait` /
//!   `select_handle` mode
//!   (`socket:recv(S, Len, nowait)` must return `{select, SelectInfo}`
//!   immediately, not block), and because `socket.erl` calls `prim_socket` with
//!   an indistinguishable `reference()` handle for both the nowait and the
//!   blocking paths, the blocking (`*_deadline`) path is driven by `socket.erl`'s
//!   own `receive`-loop off those same messages. Modern sendfile uses this
//!   protocol too and retains its file descriptor across `/4` continuations.
//! - UDP `sendto` uses the same nonblocking write-select discipline. On Unix,
//!   explicit asynchronous handles are select handles; completion handles are
//!   the Windows IOCP form and are not produced by this host.
//!
//! Host-side non-waiting ops (`bind`, `listen`, `shutdown`, scalar `getopt`,
//! endpoint queries, and capability queries) stay synchronous. Arbitrary
//! metadata uses the selected rooted build boundary. Lifecycle transitions
//! queue their registry message before returning an admitted result, matching
//! the native NIF's send-before-return contract without blocking host work.
//!
//! This is a partial host. Closed-handle metadata, most socket options,
//! message-vector and ancillary I/O, local-domain datagram sockets, and several
//! cancellation paths still differ from standard OTP. `stream`, `dgram`,
//! `seqpacket`, and `raw` descriptors all open here, with the host deciding
//! which domain/type/protocol combinations it will actually create.
//!
//! ## Socket handle
//!
//! `socket.erl` represents a socket as `{'$socket', SockRef}` and guards
//! `is_reference(SockRef)`, so the handle must be a real `reference()` (not a
//! `Resource` like the `gen_tcp` path uses). `open`/`accept` mint a fresh
//! node-local reference (same global counter as `erlang:make_ref/0`) and key the
//! current VM's socket registry on the reference's id words.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
#[cfg(test)]
use std::time::Duration;

use std::os::unix::io::{AsFd, BorrowedFd, OwnedFd};

#[cfg(all(feature = "socket-exit-bench", target_os = "linux"))]
pub(crate) mod socket_exit_perf;

use crate::socket_descriptor;

mod capability;
mod endpoint;
mod errno;
mod ioctl;
mod lifecycle;
mod option_tables;
mod options;
mod registry;
mod select;
mod socket_meta_selected;
mod socket_options_selected;
mod socket_recvfrom_selected;
mod socket_sendfile_selected;
mod socket_sendmmsg_selected;
mod socket_setopt_host_selected;
mod transfer;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, LexicalBoundedMapField, NativeBuild,
    NativeBuilt, NativeCall, NativeCallInstallRejection, RegionSetBoundedMapProjection,
    RegionSetIntegerSignMagnitude, RegionSetListVisit, RegionSetTermWalkControl,
    RegionSetTermWalkEdge, RegionSetTermWalkVisit, TermRef, TermRefListItem, TermRefWalkEvent,
};

#[cfg(test)]
use dreamvm_resources::OwnedMessagePayload;
use dreamvm_resources::async_bif;
use dreamvm_resources::native_message_inbox::{self, NativeMessageInbox};
use dreamvm_resources::socket_delivery;

use dreamvm_resources::{
    OwnedMessageBuildRecipe, OwnedMessageEnvelope, SocketRegistryAction, SocketSelectEvent,
    StagedToken,
};
use dreamvm_term::Pid;

#[cfg(test)]
use capability::bif_ps_nif_info_1_selected_shim;
#[cfg(test)]
use capability::bif_ps_use_registry_1_selected_shim;
#[cfg(test)]
use capability::is_supported_option_name;
use capability::{host_iov_max, selected_info_states, selected_nif_option_number};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
pub(crate) use endpoint::SocketEndpoint;
use endpoint::{
    IPPROTO_SCTP, adopted_socket_state, bind_endpoint, close_slot_state, connect_endpoint,
    connect_in_progress, endpoint_from_sockaddr, host_supports_sctp, make_stream_state,
    ordinal_endpoint, reset_cancelled_connect, s2_domain, selected_endpoint_arg,
    selected_endpoint_map, selected_endpoint_pairs, selected_endpoint_ref, with_host_socket,
};
use erly_symbols::Atom;
#[cfg(any(target_os = "linux", not(target_os = "linux")))]
use errno::MSG_FLAG_TABLE;
#[cfg(any(target_os = "linux", not(target_os = "linux")))]
pub(crate) use errno::errno_name;
pub(crate) use errno::io_reason;
use errno::nix_io_error;
use ioctl::selected_ioctl_map_value;
#[cfg(test)]
use lifecycle::bif_ps_nif_accept_2_selected_shim;
#[cfg(test)]
use lifecycle::bif_ps_nif_close_1_selected_shim;
#[cfg(test)]
use lifecycle::bif_ps_nif_connect_3_selected_shim;
#[cfg(test)]
use lifecycle::bif_ps_nif_open_4_selected_shim;
#[cfg(test)]
use lifecycle::bif_ps_nif_sockname_1_selected_shim;
#[cfg(test)]
use lifecycle::convert_raw_state;
use lifecycle::{
    selected_open_result, selected_select_handle_arg, selected_socket_install_failure,
    selected_socket_integer_range, selected_socket_key, selected_socket_raise,
};
use option_tables::{
    IP_MTU_DISCOVER_MODES, IP_TOS_DSCP_CODES, IP_TOS_LEGACY_CODES, IP_TOS_PRECEDENCE_CODES,
    IPV6_MTU_DISCOVER_MODES, OPTION_LEVELS, OptAccess, OptShape, PlainOpt, STRUCTURED_OPTIONS,
    find_plain_option, ip_tos_code, ip_tos_name, supported_option_names,
};
#[cfg(test)]
use options::bif_ps_nif_getopt_3_selected_shim;
#[cfg(test)]
use options::bif_ps_nif_setopt_5_selected_shim;
#[cfg(test)]
use options::selected_named_int_payload;
#[cfg(target_os = "linux")]
use options::{
    SelectedIpv4Filter, SelectedIpv4Membership, selected_pktoption_name, selected_pktoption_value,
};
use options::{
    SelectedOptionLevel, selected_native_binary, selected_native_set, selected_option_level,
    selected_option_projection_failure, selected_plain_get, selected_plain_set,
    selected_rcvbuf_value, selected_set_controller, selected_socket_atom_arg,
    selected_socket_option_arg, selected_socket_option_number,
};
use registry::{
    ActiveSendfile, GlobalSocketCounters, ModernDatagram, ModernListener, ModernReadHalf,
    ModernStream, ModernWriteHalf, OTP_RECV_BUFFER_SIZE_DEFAULT, OTP_RECV_CTRL_BUFFER_SIZE_DEFAULT,
    OTP_SEND_CTRL_BUFFER_SIZE_DEFAULT, OperationQueue, RefKey, SelectNotification,
    SelectQueuedMessage, SelectRegistration, SelectRegistrationState, Slot, SockDomain, SockState,
    SockType, SocketOrigin, SocketRegistryEntry, StreamState, current_prim_socket_registry,
    notify_socket_registry, select_abort_reason, select_closed,
};
pub use registry::{
    PrimSocketRegistry, clear_current_prim_socket_registry, set_current_prim_socket_registry,
    snapshot_current_prim_socket_registry,
};
use select::{
    CancelSelectResult, QueueAdmission, SelectedListener, SelectedWriter, admit_operation_ref,
    admit_writer_ref, arm_ordinal_ready, arm_queued_accept_ready_ref, arm_queued_send_ready_ref,
    arm_selected_connect_ready, arm_selected_recv_ready, cancel_select_registration,
    close_slot_after_controller_exit, complete_operation, install_select_abort,
    new_select_registration_ref, promote_operation, publish_select_notification,
    queue_select_notification, reset_operation_queue, retire_owner_operation, retire_owner_select,
    retire_writer_for_owner, stop_all_select, take_owned_queued_select, take_owned_select,
};
#[cfg(test)]
use transfer::ReadNow;
#[cfg(test)]
use transfer::SelectedSendVectorRejection;
#[cfg(test)]
use transfer::WriteNow;
#[cfg(test)]
use transfer::bif_ps_nif_cancel_3_selected_shim;
#[cfg(test)]
use transfer::bif_ps_nif_recv_4_selected_shim;
#[cfg(test)]
use transfer::bif_ps_nif_send_4_selected_shim;
#[cfg(test)]
use transfer::bif_ps_nif_sendto_5_selected_shim;
#[cfg(test)]
use transfer::prepare_stream_read;
#[cfg(test)]
use transfer::selected_recv_error;
#[cfg(test)]
use transfer::selected_sendmsg_vector;
#[cfg(test)]
use transfer::try_read_now;
#[cfg(test)]
use transfer::try_write_now;
use transfer::{
    AcceptNow, SelectedRecvHandle, SockIdentity, arm_queued_sendto_ready_ref,
    selected_recv_handle_arg_at, selected_sendmsg_address, selected_sendmsg_controls,
    selected_sendto_invalid_error, selected_socket_select_ref_key, try_accept_now,
};

#[cfg(test)]
thread_local! {
    /// Per-test-thread proof that a rejected contextless open never reaches
    /// the host descriptor allocation boundary.
    static HOST_SOCKET_OPEN_ATTEMPTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
use tokio::net::tcp::{OwnedReadHalf as TcpOwnedReadHalf, OwnedWriteHalf as TcpOwnedWriteHalf};
use tokio::net::unix::{OwnedReadHalf as UnixOwnedReadHalf, OwnedWriteHalf as UnixOwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket, UnixDatagram, UnixListener, UnixStream};
use tokio::task::AbortHandle;

use crate::socket_ioctl::{self, IoctlShape};

// ---------------------------------------------------------------------------
// prim_socket:cancel/3
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    use core::convert::Infallible;
    use dreamvm_bif_traits::{
        BifArgAccessRejection, NativeCallBackend, NativeCallBackendRejection, NativeCallBrand,
        RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_gc::{ProcessHeap, ProcessTermScope, Rootset};
    use dreamvm_term::{
        ExecutionWord, OwnedTerm, PreparedTermBuildPlan, RegionSetPinnedTerm, TermBuildRootMap,
        VmIdentityRuntimeOwner, atom_registry,
    };

    struct SocketTestArguments<'scope, 'heap> {
        words: &'scope [ExecutionWord],
        scope: std::cell::RefCell<&'scope mut ProcessTermScope<'heap>>,
    }

    impl TermScopeBackend for SocketTestArguments<'_, '_> {
        fn argument_count(&self) -> usize {
            self.words.len()
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.scope
                .borrow_mut()
                .with_term_ref(word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            left: usize,
            right: usize,
            visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let get = |index| {
                self.words
                    .get(index)
                    .copied()
                    .ok_or(BifArgAccessRejection::OutOfRange {
                        index,
                        len: self.words.len(),
                    })
            };
            self.scope
                .borrow_mut()
                .with_term_ref_pair(get(left)?, get(right)?, |left, right| {
                    visitor.visit(left, right)
                })
                .map_err(BifArgAccessRejection::Resident)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.scope
                .borrow_mut()
                .with_term_ref(word, |value| {
                    value.bounded_structural_len(dreamvm_bif_traits::BIF_COST_LIST_CELL_LIMIT)
                })
                .map_err(BifArgAccessRejection::Resident)?
                .map_err(BifArgAccessRejection::Projection)
        }
    }

    #[derive(Default)]
    struct SocketTestTerminal {
        build: Option<PreparedTermBuildPlan>,
        exception: Option<ExceptionSpec>,
    }

    impl NativeCallBackend for SocketTestTerminal {
        fn retain_pin(
            &mut self,
            _value: RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }
        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }
        fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
            false
        }
        fn install_return_build(
            &mut self,
            arguments: &[usize],
            pins: Vec<usize>,
            plan: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            if !arguments.is_empty()
                || !pins.is_empty()
                || self.build.is_some()
                || self.exception.is_some()
            {
                return Err(NativeCallBackendRejection::Invariant);
            }
            self.build = Some(plan);
            Ok(())
        }
        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            if value.is_some() || self.build.is_some() || self.exception.is_some() {
                return false;
            }
            self.exception = Some(exception);
            true
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum SocketTestReply {
        Atom(String),
        Boolean(bool),
        Data(Vec<u8>),
        Ref(dreamvm_term::Ref),
        Error(String, Option<Vec<u8>>),
        Exception(ExceptionSpec),
        Info { pairs: usize, owner_undefined: bool },
    }

    #[test]
    fn classic_resource_refuses_missing_monitor_registry_before_effects() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("socket runtime");
        let identity = dreamvm_term::VmIdentityDomain::new();
        let term_runtime = VmIdentityRuntimeOwner::new(identity.clone());
        let (_owner, lease) = term_runtime.claim_term_domain_owner().expect("term domain");
        let monitors = Arc::new(crate::InetMonitorRegistry::new_in_domain(identity.clone()));
        let delivery =
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(identity.clone());
        let watcher = identity.mint_pid(73, 0).expect("watcher");
        let reference = identity.mint_ref([73, 0, 0]).expect("monitor reference");
        let tcp = Arc::new(crate::tcp::TcpRegistry::new());
        crate::tcp::set_current_tcp_registry(Arc::clone(&tcp));
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .expect("real listener");
        let address = listener.local_addr().expect("listener address");
        let state =
            dreamvm_resources::Resource::new_unregistered(crate::resource::ListenerState::new(
                crate::resource::ListenerKind::Tcp(Arc::new(listener)),
                crate::resource::Endpoint::Inet(address),
                Some(watcher.clone()),
                crate::resource::SoftOpts::default(),
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            ));
        let socket = crate::tcp::test_register_listener_on(&tcp, state);
        assert!(monitors.register_owned(
            socket.clone(),
            reference.clone(),
            watcher.clone(),
            delivery.waker(),
        ));
        crate::monitor::clear_current_monitor_registry();
        let resource_plan = || {
            PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.resource(socket.clone())?;
                builder.select_result(value)
            })
            .expect("resource argument")
        };
        for provider in [
            crate::tcp::bif_close_1_selected_shim,
            crate::tcp::bif_inet_monitor_1_selected_shim,
        ] {
            assert_eq!(
                selected_socket_test_call_in_domain(&lease, vec![resource_plan()], provider),
                SocketTestReply::Exception(ExceptionSpec::RustPanic),
            );
        }
        let reference_plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.reference(reference.clone())?;
            builder.select_result(value)
        })
        .expect("reference argument");
        assert_eq!(
            selected_socket_test_call_in_domain(
                &lease,
                vec![reference_plan],
                crate::tcp::bif_inet_cancel_monitor_1_selected_shim,
            ),
            SocketTestReply::Exception(ExceptionSpec::RustPanic),
        );
        assert!(crate::tcp::lookup_listener(&socket).is_some());
        assert!(monitors.contains_resource_monitor(&reference));
        assert!(monitors.take_owned_downs().is_empty());

        crate::monitor::set_current_monitor_registry(Arc::clone(&monitors));
        assert_eq!(
            selected_socket_test_call_in_domain(
                &lease,
                vec![resource_plan()],
                crate::tcp::bif_close_1_selected_shim,
            ),
            SocketTestReply::Atom("ok".into()),
        );
        assert!(crate::tcp::lookup_listener(&socket).is_none());
        let downs = monitors.take_owned_downs();
        assert_eq!(downs.len(), 1);
        assert_eq!(downs[0].mref, reference);
        assert_eq!(downs[0].watcher, watcher);
        assert!(downs[0].socket.ptr_eq(&socket));
        crate::monitor::clear_current_monitor_registry();
        crate::tcp::clear_current_tcp_registry();
    }

    struct SocketTestYieldingDestination<'lease> {
        lease: &'lease dreamvm_term::SchedulerTermLease,
        result: Option<OwnedTerm>,
    }
    use dreamvm_error::{
        YieldingBuildTarget, YieldingEquality, YieldingListCell, YieldingMapSnapshotId,
        YieldingMapSnapshotStep, YieldingResumeFailure, YieldingRootId,
    };

    impl dreamvm_error::YieldingResumeDestination for SocketTestYieldingDestination<'_> {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn binary_len(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn small_integer(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_term_plan(
            &mut self,
            plan: PreparedTermBuildPlan,
            roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            assert!(roots.is_empty());
            assert!(matches!(target, YieldingBuildTarget::Return));
            let (value, incident) =
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(self.lease, plan, |atom| {
                    Ok::<_, std::convert::Infallible>(dreamvm_term::atom_registry::intern_atom(
                        &atom,
                    ))
                })
                .unwrap_or_else(|_| panic!("received message graph build failed"));
            assert!(!incident);
            assert!(self.result.replace(value).is_none());
            Ok(())
        }
    }

    struct SocketTestTermDomain {
        domain: dreamvm_term::VmIdentityDomain,
        lease: dreamvm_term::SchedulerTermLease,
        _owner: dreamvm_term::TermDomainOwner,
        _runtime: VmIdentityRuntimeOwner,
    }

    thread_local! {
        // A runtime claims its term domain once. Keep that owner alive across
        // every callback in this test thread, including calls in another VM.
        static SOCKET_TEST_TERM_DOMAINS: std::cell::RefCell<Vec<SocketTestTermDomain>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn selected_socket_test_call(
        registry: &PrimSocketRegistry,
        plans: Vec<PreparedTermBuildPlan>,
        body: impl for<'call> FnOnce(
            &mut NativeCall<'call>,
            BifArgs<'call>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call>,
    ) -> SocketTestReply {
        SOCKET_TEST_TERM_DOMAINS.with(|domains| {
            let mut domains = domains.borrow_mut();
            let index = domains
                .iter()
                .position(|fixture| fixture.domain.same_vm(&registry.identity_domain))
                .unwrap_or_else(|| {
                    let runtime = VmIdentityRuntimeOwner::new(registry.identity_domain.clone());
                    let (owner, lease) =
                        runtime.claim_term_domain_owner().expect("test term domain");
                    let index = domains.len();
                    domains.push(SocketTestTermDomain {
                        domain: registry.identity_domain.clone(),
                        lease,
                        _owner: owner,
                        _runtime: runtime,
                    });
                    index
                });
            selected_socket_test_call_in_domain(&domains[index].lease, plans, body)
        })
    }

    fn selected_socket_test_call_in_domain(
        lease: &dreamvm_term::SchedulerTermLease,
        plans: Vec<PreparedTermBuildPlan>,
        body: impl for<'call> FnOnce(
            &mut NativeCall<'call>,
            BifArgs<'call>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call>,
    ) -> SocketTestReply {
        let mut heap = ProcessHeap::new_in_term_domain(lease).expect("test heap");
        let mut words: Vec<ExecutionWord> = Vec::new();
        for plan in plans {
            let built = heap
                .with_term_scope(|mut scope| {
                    scope
                        .prepare_term_build(
                            lease,
                            plan,
                            TermBuildRootMap::from_complete_inventory_ordinals(
                                words.len(),
                                Box::new([]),
                            )
                            .expect("argument root map"),
                            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                            |admission| {
                                let mut roots = Rootset::with_capacity(words.len());
                                for word in &words {
                                    admission.admit(*word).expect("argument root admission");
                                }
                                roots.extend(words.iter_mut());
                                Ok::<_, Infallible>(roots)
                            },
                        )
                        .expect("argument preparation")
                        .build()
                })
                .expect("argument build");
            let mut word = heap.with_term_scope(|scope| scope.nil());
            built.into_parts().0.publish_into(&mut word);
            words.push(word);
        }
        let mut terminal = SocketTestTerminal::default();
        let yielding = heap.with_term_scope(|mut scope| {
            let brand = NativeCallBrand::new();
            let arguments = SocketTestArguments {
                words: &words,
                scope: std::cell::RefCell::new(&mut scope),
            };
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
            let mut call = NativeCall::from_backend(&brand, &mut terminal);
            match body(&mut call, args) {
                dreamvm_bif_traits::NativeOutcome::Return(_)
                | dreamvm_bif_traits::NativeOutcome::Except(_) => None,
                dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start) => Some(start),
                other => panic!("unexpected selected socket outcome: {other:?}"),
            }
        });
        if let Some(exception) = terminal.exception {
            assert!(terminal.build.is_none());
            return SocketTestReply::Exception(exception);
        }
        let mut output = heap.with_term_scope(|scope| scope.nil());
        let owned: OwnedTerm = if let Some(start) = yielding {
            assert!(terminal.build.is_none());
            assert_eq!(
                start.root_seed_count(),
                0,
                "cached receive result has no source roots"
            );
            assert_eq!(start.map_snapshot_seed_count(), 0);
            let mut continuation = start.bind(&[], &[]).expect("cached result admission");
            let mut destination = SocketTestYieldingDestination {
                lease,
                result: None,
            };
            assert!(matches!(
                continuation
                    .resume(&mut dreamvm_error::YieldingResumeContext::new(
                        &mut destination
                    ))
                    .expect("cached result settlement"),
                dreamvm_error::YieldingBifStep::Complete { .. }
            ));
            destination
                .result
                .expect("cached result destination publication")
        } else {
            let plan = terminal.build.expect("selected return build");
            let built = heap
                .with_term_scope(|mut scope| {
                    scope
                        .prepare_term_build(
                            lease,
                            plan,
                            TermBuildRootMap::from_complete_inventory_ordinals(
                                words.len(),
                                Box::new([]),
                            )
                            .expect("result root map"),
                            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                            |admission| {
                                let mut roots = Rootset::with_capacity(words.len());
                                for word in &words {
                                    admission.admit(*word).expect("result root admission");
                                }
                                roots.extend(words.iter_mut());
                                Ok::<_, Infallible>(roots)
                            },
                        )
                        .expect("result preparation")
                        .build()
                })
                .expect("result build");
            built.into_parts().0.publish_into(&mut output);
            heap.with_term_scope(|mut scope| scope.detach_owned_term(lease, output))
                .expect("owned result detach")
        };
        drop(words);
        heap.with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    lease,
                    owned,
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .expect("owned result preparation")
                .install(&mut output)
        })
        .expect("owned result install");
        heap.with_term_scope(|mut scope| {
            scope.with_term_ref(output, |value| {
                if let dreamvm_term::LexicalTermClass::Map { pairs } = value.class().unwrap() {
                    let owner = value
                        .atom_map_scalar(&Atom::known("owner"), usize::MAX)
                        .unwrap();
                    let owner_undefined = matches!(owner, Some((Some(atom), _))
                    if atom.as_str() == "undefined");
                    return SocketTestReply::Info {
                        pairs,
                        owner_undefined,
                    };
                }
                if let Some(atom) = value.as_atom().expect("result atom projection") {
                    return SocketTestReply::Atom(atom.as_str().to_owned());
                }
                assert_eq!(value.tuple_arity().expect("result tuple"), Some(2));
                let tag = value
                    .with_tuple_element(0, |tag| tag.as_atom().unwrap().unwrap())
                    .unwrap()
                    .unwrap();
                if tag.as_str() == "error" {
                    return value
                        .with_tuple_element(1, |reason| {
                            if let Some(atom) = reason.as_atom().unwrap() {
                                return SocketTestReply::Error(atom.as_str().to_owned(), None);
                            }
                            assert_eq!(reason.tuple_arity().unwrap(), Some(2));
                            let atom = reason
                                .with_tuple_element(0, |reason| reason.as_atom().unwrap().unwrap())
                                .unwrap()
                                .unwrap();
                            let bytes = reason
                                .with_tuple_element(1, |data| {
                                    data.as_binary_bytes().unwrap().unwrap()
                                })
                                .unwrap()
                                .unwrap();
                            SocketTestReply::Error(atom.as_str().to_owned(), Some(bytes))
                        })
                        .unwrap()
                        .unwrap();
                }
                assert_eq!(tag.as_str(), "ok");
                value
                    .with_tuple_element(1, |data| {
                        if let Some(atom) = data.as_atom().unwrap() {
                            return SocketTestReply::Boolean(match atom.as_str() {
                                "true" => true,
                                "false" => false,
                                _ => panic!("unexpected socket boolean result"),
                            });
                        }
                        if let Some(reference) = data.with_ordinary_ref(Clone::clone).unwrap() {
                            return SocketTestReply::Ref(reference);
                        }
                        SocketTestReply::Data(
                            data.as_binary_bytes().unwrap().expect("result binary"),
                        )
                    })
                    .unwrap()
                    .unwrap()
            })
        })
        .expect("owned result projection")
    }

    fn socket_test_plan(reference: dreamvm_term::Ref) -> PreparedTermBuildPlan {
        PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.reference(reference)?;
            builder.select_result(value)
        })
        .expect("reference plan")
    }

    fn socket_test_atom(name: &'static str) -> PreparedTermBuildPlan {
        PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.atom(Atom::known(name))?;
            builder.select_result(value)
        })
        .expect("atom plan")
    }

    fn selected_test_open(registry: &PrimSocketRegistry, use_registry: bool) -> dreamvm_term::Ref {
        let protocol = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(i64::from(libc::IPPROTO_TCP))?;
            builder.select_result(value)
        })
        .unwrap();
        let options = PreparedTermBuildPlan::build(0, move |builder, _| {
            let enabled = builder.atom(Atom::known(if use_registry { "true" } else { "false" }))?;
            let value = builder.ordered_atom_map(&[(Atom::known("use_registry"), enabled)])?;
            builder.select_result(value)
        })
        .unwrap();
        match selected_socket_test_call(
            registry,
            vec![
                socket_test_atom("inet"),
                socket_test_atom("stream"),
                protocol,
                options,
            ],
            bif_ps_nif_open_4_selected_shim,
        ) {
            SocketTestReply::Ref(reference) => reference,
            other => panic!("selected open did not return a socket reference: {other:?}"),
        }
    }

    #[test]
    fn selected_sendmsg_iov_boundary_retains_only_the_original_prefix() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let limit = usize::try_from(host_iov_max().max(16)).unwrap_or(16);
        // Tail sizes name real binary elements; None is a nonbinary element.
        for (name, tail_sizes, improper, invalid_prefix, expected_tail) in [
            ("exact", &[][..], false, false, Some(false)),
            (
                "empty proper tail",
                &[Some(0)][..],
                false,
                false,
                Some(false),
            ),
            (
                "empty then large omitted binary",
                &[Some(0), Some(65536)][..],
                false,
                false,
                Some(true),
            ),
            (
                "empty improper tail",
                &[Some(0)][..],
                true,
                false,
                Some(true),
            ),
            ("improper exactly at limit", &[][..], true, false, None),
            ("invalid prefix", &[][..], false, true, None),
            ("omitted nonbinary", &[None][..], false, false, Some(true)),
        ] {
            let iov = PreparedTermBuildPlan::build(0, |builder, _| {
                let mut list = if improper {
                    builder.atom(Atom::known("bad_tail"))?
                } else {
                    builder.nil()?
                };
                for size in tail_sizes.iter().rev() {
                    let item = match size {
                        Some(size) => builder
                            .binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![9; *size]))?,
                        None => builder.atom(Atom::known("not_binary"))?,
                    };
                    list = builder.cons(item, list)?;
                }
                for index in (0..limit).rev() {
                    let item = if invalid_prefix && index == 0 {
                        builder.atom(Atom::known("not_binary"))?
                    } else {
                        builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![7]))?
                    };
                    list = builder.cons(item, list)?;
                }
                builder.select_result(list)
            })
            .unwrap();
            assert_eq!(
                selected_socket_test_call(
                    &registry,
                    vec![
                        socket_test_atom("unused"),
                        socket_test_atom("unused"),
                        socket_test_atom("unused"),
                        socket_test_atom("unused"),
                        iov,
                    ],
                    |call, args| {
                        match (selected_sendmsg_vector(args), expected_tail) {
                            (Ok(vector), Some(expected_tail)) => {
                                assert_eq!(vector.byte_len, limit, "{name}");
                                assert_eq!(vector.chunks.len(), limit, "{name}");
                                assert!(vector.chunks.iter().all(|chunk| chunk == &[7]), "{name}");
                                assert_eq!(vector.has_tail, expected_tail, "{name}");
                            }
                            (Err(SelectedSendVectorRejection::Invalid), None) => {}
                            _ => panic!("unexpected IOV boundary projection: {name}"),
                        }
                        call.return_atom(args, Atom::known("ok"))
                            .expect("IOV boundary test terminal")
                    },
                ),
                SocketTestReply::Atom("ok".into()),
                "{name}"
            );
        }
    }

    fn selected_test_recv(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: Option<dreamvm_term::Ref>,
    ) -> SocketTestReply {
        let length = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(4)?;
            builder.select_result(value)
        })
        .unwrap();
        let flags = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(0)?;
            builder.select_result(value)
        })
        .unwrap();
        selected_socket_test_call(
            registry,
            vec![
                socket_test_plan(socket),
                length,
                flags,
                handle.map_or_else(|| socket_test_atom("zero"), socket_test_plan),
            ],
            bif_ps_nif_recv_4_selected_shim,
        )
    }

    fn selected_test_cancel(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: dreamvm_term::Ref,
    ) -> SocketTestReply {
        selected_test_cancel_operation(registry, socket, "recv", handle)
    }

    fn selected_test_cancel_operation(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        operation: &'static str,
        handle: dreamvm_term::Ref,
    ) -> SocketTestReply {
        selected_socket_test_call(
            registry,
            vec![
                socket_test_plan(socket),
                socket_test_atom(operation),
                socket_test_plan(handle),
            ],
            bif_ps_nif_cancel_3_selected_shim,
        )
    }

    fn selected_test_send(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: dreamvm_term::Ref,
    ) -> SocketTestReply {
        let data = PreparedTermBuildPlan::build(0, |builder, _| {
            let value =
                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(b"data".to_vec()))?;
            builder.select_result(value)
        })
        .unwrap();
        let flags = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(0)?;
            builder.select_result(value)
        })
        .unwrap();
        selected_socket_test_call(
            registry,
            vec![
                socket_test_plan(socket),
                data,
                flags,
                socket_test_plan(handle),
            ],
            bif_ps_nif_send_4_selected_shim,
        )
    }

    fn selected_fill_stream_send_buffer(
        registry: &PrimSocketRegistry,
        socket: &dreamvm_term::Ref,
    ) -> usize {
        let slot = registry
            .get(&selected_test_key(socket))
            .expect("live stream slot");
        let wr = {
            let state = slot.state.lock().expect("slot state");
            match &*state {
                SockState::Stream(stream) => Arc::clone(&stream.wr),
                _ => panic!("expected stream socket"),
            }
        };
        let chunk = [0x5au8; 64 * 1024];
        let mut written = 0;
        for _ in 0..512 {
            match try_write_now(&wr, &chunk, 0) {
                WriteNow::Complete(count) | WriteNow::Partial(count) => {
                    assert!(count > 0, "host reported a zero-byte stream write");
                    written += count;
                }
                WriteNow::WouldBlock => return written,
                WriteNow::Error(error) => panic!("fill send buffer: {error}"),
            }
        }
        panic!("stream send buffer accepted more than 32 MiB without blocking")
    }

    fn selected_test_abort_message(
        message: &dreamvm_resources::PidMessage,
        socket: &dreamvm_term::Ref,
        handle: &dreamvm_term::Ref,
    ) {
        let (payload, token, priority, _) = message.message.clone().into_parts();
        assert!(matches!(token, StagedToken::Preserve));
        assert!(!priority);
        let OwnedMessagePayload::Recipe(recipe) = payload else {
            panic!("socket abort must retain its destination recipe")
        };
        assert!(
            matches!(recipe.as_ref(), OwnedMessageBuildRecipe::SocketSelect {
            socket: actual_socket,
            event: SocketSelectEvent::Abort { handle: actual_handle, reason },
        } if actual_socket == socket && actual_handle == handle && reason.as_str() == "closed")
        );
    }

    fn selected_test_close(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
    ) -> SocketTestReply {
        selected_socket_test_call(
            registry,
            vec![socket_test_plan(socket)],
            bif_ps_nif_close_1_selected_shim,
        )
    }

    fn selected_test_ref(registry: &PrimSocketRegistry) -> (dreamvm_term::Ref, RefKey) {
        let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
        (
            registry
                .identity_domain
                .mint_ref(words)
                .expect("fixture reference"),
            words,
        )
    }

    fn selected_test_key(reference: &dreamvm_term::Ref) -> RefKey {
        reference
            .ids()
            .try_into()
            .expect("exact three-word socket reference")
    }

    fn selected_listening_socket(
        registry: &Arc<PrimSocketRegistry>,
        inbox: &Arc<NativeMessageInbox>,
        owner: &Pid,
    ) -> (dreamvm_term::Ref, SocketAddr) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().unwrap();
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let listener = tokio::net::TcpListener::from_std(listener).expect("Tokio listener");
        let (reference, key) = selected_test_ref(registry);
        let slot = Arc::new(Slot::new(
            SocketRegistryEntry::new(reference.clone(), Arc::clone(inbox), false),
            SockDomain::Inet,
            SockType::Stream,
            libc::IPPROTO_TCP,
            Some(owner.clone()),
            SockState::Listener(Arc::new(ModernListener::Tcp(listener))),
        ));
        slot.bound.store(true, Ordering::Release);
        registry.insert(key, slot);
        (reference, address)
    }

    fn selected_test_accept(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: Option<dreamvm_term::Ref>,
    ) -> SocketTestReply {
        let handle = handle.unwrap_or_else(|| selected_test_ref(registry).0);
        selected_socket_test_call(
            registry,
            vec![socket_test_plan(socket), socket_test_plan(handle)],
            bif_ps_nif_accept_2_selected_shim,
        )
    }

    fn selected_test_connect(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: dreamvm_term::Ref,
        address: SocketAddr,
    ) -> SocketTestReply {
        let endpoint = PreparedTermBuildPlan::build(0, |builder, _| {
            let SocketAddr::V4(address) = address else {
                panic!("IPv4 connect fixture");
            };
            let family = builder.atom(Atom::known("inet"))?;
            let octets = address
                .ip()
                .octets()
                .map(|byte| builder.small(i64::from(byte)))
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            let addr = builder.tuple(&octets)?;
            let port = builder.small(i64::from(address.port()))?;
            let endpoint = builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])?;
            builder.select_result(endpoint)
        })
        .unwrap();
        selected_socket_test_call(
            registry,
            vec![socket_test_plan(socket), socket_test_plan(handle), endpoint],
            bif_ps_nif_connect_3_selected_shim,
        )
    }

    fn selected_test_sendto(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        bytes: &[u8],
        address: SocketAddr,
        handle: dreamvm_term::Ref,
    ) -> SocketTestReply {
        let bytes = dreamvm_term::OwnedBinaryBytes::from_vec(bytes.to_vec());
        let data = PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.binary(bytes)?;
            builder.select_result(value)
        })
        .expect("sendto payload plan");
        let endpoint = PreparedTermBuildPlan::build(0, |builder, _| {
            let SocketAddr::V4(address) = address else {
                panic!("IPv4 sendto fixture");
            };
            let family = builder.atom(Atom::known("inet"))?;
            let octets = address
                .ip()
                .octets()
                .map(|byte| builder.small(i64::from(byte)))
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            let addr = builder.tuple(&octets)?;
            let port = builder.small(i64::from(address.port()))?;
            let endpoint = builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])?;
            builder.select_result(endpoint)
        })
        .expect("encoded sendto address plan");
        let flags = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(0)?;
            builder.select_result(value)
        })
        .expect("encoded sendto flags plan");
        // OTP's initial and continuation wrappers both use this encoded NIF route.
        selected_socket_test_call(
            registry,
            vec![
                socket_test_plan(socket),
                data,
                endpoint,
                flags,
                socket_test_plan(handle),
            ],
            bif_ps_nif_sendto_5_selected_shim,
        )
    }

    fn selected_bound_udp(
        registry: &PrimSocketRegistry,
        inbox: &Arc<NativeMessageInbox>,
        owner: &Pid,
    ) -> dreamvm_term::Ref {
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("UDP socket");
        udp.set_nonblocking(true).expect("nonblocking UDP");
        let udp = UdpSocket::from_std(udp).expect("Tokio UDP");
        let (reference, key) = selected_test_ref(registry);
        let slot = Arc::new(Slot::new(
            SocketRegistryEntry::new(reference.clone(), Arc::clone(inbox), false),
            SockDomain::Inet,
            SockType::Dgram,
            libc::IPPROTO_UDP,
            Some(owner.clone()),
            SockState::Udp(Arc::new(ModernDatagram::Inet(udp))),
        ));
        slot.bound.store(true, Ordering::Release);
        registry.insert(key, slot);
        reference
    }

    fn selected_arm_sendto(
        registry: &PrimSocketRegistry,
        socket: &dreamvm_term::Ref,
        handle: &dreamvm_term::Ref,
        owner: Pid,
    ) {
        let slot = registry
            .get(&selected_test_key(socket))
            .expect("live UDP slot");
        let registration = match admit_operation_ref(
            &slot.write_queue,
            &slot.pending_send,
            selected_test_key(handle),
            handle.clone(),
            owner,
        ) {
            QueueAdmission::Active(registration) => registration,
            _ => panic!("first sendto request must be active"),
        };
        arm_queued_sendto_ready_ref(&slot, registration);
    }

    fn selected_udp_local_addr(
        registry: &PrimSocketRegistry,
        socket: &dreamvm_term::Ref,
    ) -> SocketAddr {
        let slot = registry
            .get(&selected_test_key(socket))
            .expect("live UDP slot");
        let state = slot.state.lock().expect("UDP state");
        let SockState::Udp(udp) = &*state else {
            panic!("bound UDP fixture");
        };
        match udp.local_endpoint() {
            Some(SocketEndpoint::Inet(address)) => address,
            _ => panic!("bound IPv4 UDP fixture"),
        }
    }

    fn selected_accepted(reply: SocketTestReply) -> dreamvm_term::Ref {
        match reply {
            SocketTestReply::Ref(reference) => reference,
            other => panic!("expected selected accepted socket, got {other:?}"),
        }
    }

    fn selected_connected_stream(
        registry: &Arc<PrimSocketRegistry>,
        inbox: &Arc<NativeMessageInbox>,
        owner: &Pid,
    ) -> (dreamvm_term::Ref, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let peer = std::net::TcpStream::connect(listener.local_addr().unwrap()).expect("peer");
        let accepted = listener.accept().expect("accept").0;
        accepted.set_nonblocking(true).expect("nonblocking stream");
        socket2::SockRef::from(&accepted)
            .set_send_buffer_size(4 * 1024)
            .expect("small send buffer");
        let stream = TcpStream::from_std(accepted).expect("Tokio stream");
        let (reference, key) = selected_test_ref(registry);
        let slot = Arc::new(Slot::new(
            SocketRegistryEntry::new(reference.clone(), Arc::clone(inbox), false),
            SockDomain::Inet,
            SockType::Stream,
            libc::IPPROTO_TCP,
            Some(owner.clone()),
            make_stream_state(stream),
        ));
        registry.insert(key, slot);
        (reference, peer)
    }

    fn test_pid(registry: &PrimSocketRegistry, id: u32) -> Pid {
        registry
            .identity_domain
            .mint_pid(id, 0)
            .expect("valid test pid")
    }

    /// Receive one datagram on an inet test descriptor.
    async fn test_udp_recv_from(
        socket: &ModernDatagram,
        buf: &mut [u8],
    ) -> io::Result<(usize, SocketAddr)> {
        match socket {
            ModernDatagram::Inet(socket) => socket.recv_from(buf).await,
            ModernDatagram::Unix(_) => panic!("expected an inet UDP descriptor"),
        }
    }

    #[test]
    fn ref_key_roundtrips_through_mint() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let (reference, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_socket_select_ref_key(&reference, &registry),
            Ok(key)
        );
    }

    #[test]
    fn contextless_open_fails_before_host_or_registry_allocation() {
        clear_current_prim_socket_registry();
        let uninstalled = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let before_attempts = HOST_SOCKET_OPEN_ATTEMPTS.with(std::cell::Cell::get);

        let protocol = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(i64::from(libc::IPPROTO_TCP))?;
            builder.select_result(value)
        })
        .expect("TCP protocol plan");
        let options = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.ordered_atom_map(&[])?;
            builder.select_result(value)
        })
        .expect("empty options plan");
        assert_eq!(
            selected_socket_test_call(
                &uninstalled,
                vec![
                    socket_test_atom("inet"),
                    socket_test_atom("stream"),
                    protocol,
                    options
                ],
                bif_ps_nif_open_4_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::SystemLimit)
        );
        assert_eq!(
            HOST_SOCKET_OPEN_ATTEMPTS.with(std::cell::Cell::get),
            before_attempts,
            "contextless open reached socket(2)"
        );
        assert_eq!(uninstalled.global_counters().num_sockets, 0);
        assert!(current_prim_socket_registry().is_none());
    }

    #[test]
    fn contextless_lookup_and_info_fail_closed() {
        clear_current_prim_socket_registry();
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let handle = registry
            .identity_domain
            .mint_ref([71, 0, 0])
            .expect("valid test ref");
        assert!(registry.get(&selected_test_key(&handle)).is_none());
        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![socket_test_plan(handle.clone())],
                bif_ps_nif_info_1_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::SystemLimit)
        );
        assert_eq!(
            selected_test_close(&registry, handle),
            SocketTestReply::Exception(ExceptionSpec::SystemLimit)
        );
        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![socket_test_atom("true")],
                bif_ps_use_registry_1_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::SystemLimit)
        );
    }

    #[test]
    fn exact_visible_external_ref_is_not_a_local_socket_handle() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let (local, key) = selected_test_ref(&registry);
        let external = dreamvm_term::Ref::external(local.to_erly());

        assert_eq!(
            external.to_erly(),
            local.to_erly(),
            "the BEAM-visible reference is exact"
        );
        assert_eq!(selected_socket_select_ref_key(&local, &registry), Ok(key));
        assert!(matches!(
            selected_socket_select_ref_key(&external, &registry),
            Err(ExceptionSpec::Badarg)
        ));
    }

    #[test]
    fn ref_key_keeps_the_counter_high_word() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&registry));
        let term_for = |counter| {
            let words = dreamvm_term::ref_counter_words(counter);
            registry
                .identity_domain
                .mint_ref(words)
                .expect("valid socket ref")
        };

        let low = term_for(0);
        let high = term_for(1_u64 << 32);
        assert_ne!(
            selected_socket_select_ref_key(&low, &registry),
            selected_socket_select_ref_key(&high, &registry)
        );
        assert_eq!(
            selected_socket_select_ref_key(&high, &registry),
            Ok([0, 0, 1])
        );
        clear_current_prim_socket_registry();
    }

    #[test]
    fn operation_queue_withholds_ready_successor_until_fifo_promotion() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        let owner1 = test_pid(&registry, 70);
        let owner2 = test_pid(&registry, 71);
        let (handle1, key1) = selected_test_ref(&registry);
        let (handle2, key2) = selected_test_ref(&registry);
        let (socket, _) = selected_test_ref(&registry);
        let queue = Mutex::new(OperationQueue::default());
        let pending = Mutex::new(HashMap::new());

        assert!(matches!(
            admit_operation_ref(&queue, &pending, key1, handle1, owner1.clone(),),
            QueueAdmission::Active(_)
        ));
        let second = match admit_operation_ref(&queue, &pending, key2, handle2, owner2.clone()) {
            QueueAdmission::Waiting(registration) => registration,
            _ => panic!("second requestor must join the FIFO"),
        };
        queue_select_notification(&second, socket, SelectNotification::Select);
        assert!(
            inbox.drain().is_empty(),
            "queued readiness escaped before head promotion"
        );

        complete_operation(&queue, &pending, Some(&owner1));
        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner2);

        {
            let state = second.state.lock().expect("select state");
            let SelectRegistrationState::NotificationQueued(queued) = &*state else {
                panic!("promoted readiness must remain cancellation-addressable");
            };
            assert!(messages[0].message.same_publication(queued));
        }

        retire_owner_operation(&queue, &pending, &owner2);
        assert!(pending.lock().expect("pending queue").is_empty());
        assert!(queue.lock().expect("operation queue").current.is_none());
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    /// The selected receive terminal mirrors `socket.erl` `recv_error/2`: the bare
    /// `{error, Reason}` when nothing arrived, and the partial-data shape
    /// `{error, {Reason, Data}}` when bytes preceded the terminal condition.
    #[test]
    fn recv_terminal_shapes_match_socket_erl() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        assert_eq!(
            selected_socket_test_call(&registry, Vec::new(), |call, args| selected_recv_error(
                call,
                args,
                "econnreset",
                Vec::new()
            )),
            SocketTestReply::Error("econnreset".into(), None)
        );
        assert_eq!(
            selected_socket_test_call(&registry, Vec::new(), |call, args| selected_recv_error(
                call,
                args,
                "closed",
                Vec::new()
            )),
            SocketTestReply::Error("closed".into(), None)
        );
        assert_eq!(
            selected_socket_test_call(&registry, Vec::new(), |call, args| selected_recv_error(
                call,
                args,
                "closed",
                b"ab".to_vec()
            )),
            SocketTestReply::Error("closed".into(), Some(b"ab".to_vec()))
        );
    }

    /// A real peer RST must surface on the modern stream read as the specific
    /// errno atom (`econnreset`), not the bare `closed` DREAM collapsed every
    /// read failure to before this fix. The RST is driven by a plain `socket2`
    /// client with `SO_LINGER 0`: unlike tokio's split write half (which sends a
    /// graceful FIN on drop), a `socket2` socket's abortive close issues a
    /// genuine RST, so `try_read_now`'s `recv(2)` sees `ECONNRESET` and
    /// `io_reason` maps it -- matching OTP's `recv_check_fail` (`{error,
    /// econnreset}`).
    #[test]
    fn try_read_now_maps_peer_reset_to_econnreset() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let addr = listener.local_addr().expect("listener address");

        let client = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
            .expect("client socket");
        client.connect(&addr.into()).expect("client connect");
        let (accepted, _peer) = listener.accept().expect("accept");
        accepted.set_nonblocking(true).expect("server nonblocking");
        let server = TcpStream::from_std(accepted).expect("tokio server stream");
        let (rd, _wr) = server.into_split();
        let rd = Arc::new(tokio::sync::Mutex::new(ModernReadHalf::Tcp(rd)));

        // Abortive close: SO_LINGER 0 makes close(2) send RST, not FIN.
        client.set_linger(Some(Duration::ZERO)).expect("linger 0");
        drop(client);

        // The RST is near-instant on loopback, but poll a bounded number of
        // times so a slow scheduler cannot flake the test into the pre-RST
        // WouldBlock window.
        let mut last = None;
        for _ in 0..100 {
            let plan = (1, OTP_RECV_BUFFER_SIZE_DEFAULT);
            let buffers = prepare_stream_read(0, plan).expect("receive buffer");
            match try_read_now(&rd, 0, plan, 0, buffers) {
                ReadNow::WouldBlock(_) => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                other => {
                    last = Some(other);
                    break;
                }
            }
        }
        match last {
            Some(ReadNow::Error(reason, partial)) => {
                assert_eq!(
                    reason, "econnreset",
                    "a peer RST must map to econnreset, not a bare closed"
                );
                assert!(partial.is_empty(), "no bytes were sent before the RST");
            }
            Some(ReadNow::Eof(_)) => {
                panic!("peer RST collapsed to EOF/closed instead of econnreset")
            }
            Some(ReadNow::Data(_)) => panic!("unexpected data on a reset connection"),
            _ => panic!("no terminal read result observed within the RST poll window"),
        }
    }

    #[test]
    fn connect_cancel_stops_armed_writability_without_dropping_socket() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 57);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = selected_test_open(&registry, false);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_connect(
                &registry,
                socket.clone(),
                handle.clone(),
                listener.local_addr().expect("listener address")
            ),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "connect", handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "connect", handle),
            SocketTestReply::Atom("not_found".into())
        );
        assert!(matches!(
            &*registry
                .get(&selected_test_key(&socket))
                .expect("socket slot")
                .state
                .lock()
                .expect("socket state"),
            SockState::Raw(_)
        ));

        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a connect readiness notification"
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn connect_cancel_removes_select_already_queued_and_releases_logical_state() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 58);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = selected_test_open(&registry, false);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_connect(
                &registry,
                socket.clone(),
                handle.clone(),
                listener.local_addr().expect("listener address")
            ),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&socket))
            .expect("socket slot")
            .pending_connect
            .lock()
            .expect("pending connect")
            .get(&key)
            .cloned()
            .expect("connect registration");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("connect state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("writability task did not queue connect select");
        });

        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "connect", handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued connect select survived cancellation"
        );
        assert!(matches!(
            &*registry
                .get(&selected_test_key(&socket))
                .expect("socket slot")
                .state
                .lock()
                .expect("socket state"),
            SockState::Raw(_)
        ));

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_socket_aborts_pending_connect_and_stops_writability() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 59);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = selected_test_open(&registry, false);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_connect(
                &registry,
                socket.clone(),
                handle.clone(),
                listener.local_addr().expect("listener address")
            ),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &socket, &handle);

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn owner_cleanup_silently_retires_pending_connect() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 60);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = selected_test_open(&registry, false);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_connect(
                &registry,
                socket.clone(),
                handle,
                listener.local_addr().expect("listener address")
            ),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&socket)).is_none());
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted a connect lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn accept_cancel_stops_armed_readiness_without_dequeuing_connection() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 53);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (listener, address) = selected_listening_socket(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_accept(&registry, listener.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, listener.clone(), "accept", handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, listener.clone(), "accept", handle),
            SocketTestReply::Atom("not_found".into())
        );

        let _peer = std::net::TcpStream::connect(address).expect("connect peer");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left an accept readiness notification"
        );
        let accepted = selected_accepted(selected_test_accept(&registry, listener.clone(), None));

        assert_eq!(
            registry.get(&selected_test_key(&accepted)).unwrap().owner(),
            Some(owner.clone())
        );
        let foreign_vm = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&foreign_vm));
        assert!(selected_socket_select_ref_key(&accepted, &foreign_vm).is_err());
        clear_current_prim_socket_registry();
        assert_eq!(
            registry.close_owned_by(&owner),
            2,
            "captured registry cleans up both listener and accepted descriptor after context clear"
        );
        assert!(registry.get(&selected_test_key(&accepted)).is_none());
        assert!(registry.get(&selected_test_key(&listener)).is_none());
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn accept_cancel_removes_select_already_queued_without_dequeuing_connection() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 54);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (listener, address) = selected_listening_socket(&registry, &inbox, &owner);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_accept(&registry, listener.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&listener))
            .expect("listener slot")
            .pending_accept
            .lock()
            .expect("pending accept")
            .get(&key)
            .cloned()
            .expect("accept registration");
        let _peer = std::net::TcpStream::connect(address).expect("connect peer");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("accept state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("readiness task did not queue accept select");
        });

        assert_eq!(
            selected_test_cancel_operation(&registry, listener.clone(), "accept", handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued accept select survived cancellation"
        );
        let accepted = selected_accepted(selected_test_accept(&registry, listener.clone(), None));

        let _ = selected_test_close(&registry, accepted);
        let _ = selected_test_close(&registry, listener);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_listener_aborts_pending_accept_and_stops_readiness() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 55);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (listener, _address) = selected_listening_socket(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_accept(&registry, listener.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, listener.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &listener, &handle);

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn owner_cleanup_silently_retires_pending_accept() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 56);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (listener, _address) = selected_listening_socket(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_accept(&registry, listener.clone(), Some(handle)),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&listener)).is_none());
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted an accept lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn sendto_initial_and_continuation_leaf_preserve_payload_and_source() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 61);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let receiver = selected_bound_udp(&registry, &inbox, &owner);
        let sender = selected_bound_udp(&registry, &inbox, &owner);
        let destination = selected_udp_local_addr(&registry, &receiver);
        let receiver_udp = {
            let slot = registry
                .get(&selected_test_key(&receiver))
                .expect("receiver slot");
            let state = slot.state.lock().expect("receiver state");
            match &*state {
                SockState::Udp(udp) => match udp.as_ref() {
                    ModernDatagram::Inet(_) => Arc::clone(udp),
                    ModernDatagram::Unix(_) => panic!("expected an inet UDP receiver"),
                },
                _ => panic!("expected UDP receiver"),
            }
        };
        let (first_handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_sendto(
                &registry,
                sender.clone(),
                b"first",
                destination,
                first_handle
            ),
            SocketTestReply::Atom("ok".into())
        );
        let mut first = [0u8; 16];
        let (first_len, first_source) = runtime
            .block_on(test_udp_recv_from(&receiver_udp, &mut first))
            .expect("receive initial sendto");
        assert_eq!(&first[..first_len], b"first");
        assert_eq!(first_source, selected_udp_local_addr(&registry, &sender));

        let (continuation_handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_sendto(
                &registry,
                sender.clone(),
                b"continued",
                destination,
                continuation_handle
            ),
            SocketTestReply::Atom("ok".into())
        );
        let mut continued = [0u8; 16];
        let (continued_len, continued_source) = runtime
            .block_on(test_udp_recv_from(&receiver_udp, &mut continued))
            .expect("receive continued sendto");
        assert_eq!(&continued[..continued_len], b"continued");
        assert_eq!(continued_source, first_source);

        assert_eq!(
            selected_test_close(&registry, sender),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_close(&registry, receiver),
            SocketTestReply::Atom("ok".into())
        );
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn sendto_cancel_wins_before_writability_task_poll() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 62);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        selected_arm_sendto(&registry, &socket, &handle, owner);
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "sendto", handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "sendto", handle),
            SocketTestReply::Atom("not_found".into())
        );

        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a late sendto notification"
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn sendto_cancel_removes_writability_already_queued() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 63);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, key) = selected_test_ref(&registry);
        selected_arm_sendto(&registry, &socket, &handle, owner);
        let registration = registry
            .get(&selected_test_key(&socket))
            .expect("slot")
            .pending_send
            .lock()
            .expect("pending sendto")
            .get(&key)
            .cloned()
            .expect("sendto registration");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("sendto state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("writability task did not queue sendto select");
        });

        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "sendto", handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued sendto select survived cancellation"
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn close_and_owner_cleanup_retire_pending_sendto() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 64);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let closed = selected_bound_udp(&registry, &inbox, &owner);
        let (close_handle, _) = selected_test_ref(&registry);
        selected_arm_sendto(&registry, &closed, &close_handle, owner.clone());
        assert_eq!(
            selected_test_close(&registry, closed.clone()),
            SocketTestReply::Atom("ok".into())
        );
        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &closed, &close_handle);

        let cleaned = selected_bound_udp(&registry, &inbox, &owner);
        let (cleanup_handle, _) = selected_test_ref(&registry);
        selected_arm_sendto(&registry, &cleaned, &cleanup_handle, owner.clone());
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&cleaned)).is_none());
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted a sendto lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn datagram_recv_cancel_stops_armed_readiness_without_consuming_datagram() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 41);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle),
            SocketTestReply::Atom("not_found".into())
        );

        let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("sender");
        sender
            .send_to(b"data", selected_udp_local_addr(&registry, &socket))
            .expect("send datagram");
        runtime.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(20)).await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a select notification"
        );

        assert_eq!(
            selected_test_recv(&registry, socket.clone(), None),
            SocketTestReply::Data(b"data".to_vec()),
            "canceled readiness consumed the next datagram"
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn datagram_recv_cancel_removes_select_already_queued_in_native_ingress() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 42);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&socket))
            .expect("slot")
            .pending_recv
            .lock()
            .expect("pending")
            .get(&key)
            .cloned()
            .expect("registration");
        let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("sender");
        sender
            .send_to(b"ping", selected_udp_local_addr(&registry, &socket))
            .expect("send datagram");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("readiness task did not queue select");
        });

        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued select survived cancellation"
        );
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), None),
            SocketTestReply::Data(b"ping".to_vec()),
            "readiness notification consumed the datagram"
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_socket_aborts_pending_datagram_recv_and_stops_readiness() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 43);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &socket, &handle);

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn recv_cancel_stops_armed_readiness_without_consuming_stream_data() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 48);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle),
            SocketTestReply::Atom("not_found".into())
        );

        peer.write_all(b"data").expect("send stream data");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a receive readiness notification"
        );
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), None),
            SocketTestReply::Data(b"data".to_vec())
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn recv_cancel_removes_select_already_queued_in_native_ingress() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 49);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&socket))
            .expect("slot")
            .pending_recv
            .lock()
            .expect("pending recv")
            .get(&key)
            .cloned()
            .expect("recv registration");
        peer.write_all(b"data").expect("send stream data");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("recv state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("readiness task did not queue select");
        });

        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued receive select survived cancellation"
        );
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), None),
            SocketTestReply::Data(b"data".to_vec())
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_socket_aborts_pending_recv_and_stops_readiness() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 50);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, _peer) = selected_connected_stream(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        let (payload, token, priority, _) = messages[0].message.clone().into_parts();
        assert!(matches!(token, StagedToken::Preserve));
        assert!(!priority);
        let OwnedMessagePayload::Recipe(recipe) = payload else {
            panic!("socket abort must retain its destination recipe")
        };
        assert!(
            matches!(recipe.as_ref(), OwnedMessageBuildRecipe::SocketSelect {
            socket: actual_socket,
            event: SocketSelectEvent::Abort { handle: actual_handle, reason },
        } if actual_socket == &socket && actual_handle == &handle && reason.as_str() == "closed")
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn owner_cleanup_silently_retires_pending_recv() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 51);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle)),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&socket)).is_none());

        peer.write_all(b"data").expect("send stream data");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted a receive lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn abort_handle_installation_reaps_a_task_cancelled_before_install() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(inbox);
        let owner = test_pid(&registry, 52);
        let (handle, _) = selected_test_ref(&registry);
        let registration = new_select_registration_ref(handle, owner, true);
        let task = runtime.spawn(std::future::pending::<()>());

        assert_eq!(
            cancel_select_registration(&registration),
            CancelSelectResult::Ok
        );
        install_select_abort(&registration, task.abort_handle());
        runtime.block_on(async {
            assert!(
                task.await
                    .expect_err("cancelled task completed")
                    .is_cancelled(),
                "late-installed task was not reaped"
            );
        });

        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn send_cancel_stops_armed_writability_without_writing_abandoned_data() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 44);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let queued_bytes = selected_fill_stream_send_buffer(&registry, &socket);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_send(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "send", handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "send", handle),
            SocketTestReply::Atom("not_found".into())
        );

        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a send readiness notification"
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn send_cancel_removes_select_already_queued_in_native_ingress() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 45);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let queued_bytes = selected_fill_stream_send_buffer(&registry, &socket);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_send(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&socket))
            .expect("slot")
            .pending_send
            .lock()
            .expect("pending send")
            .get(&key)
            .cloned()
            .expect("send registration");
        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    *registration.state.lock().expect("send state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("writability task did not queue select");
        });

        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "send", handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued send select survived cancellation"
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_socket_aborts_pending_send_and_stops_writability() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 46);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, _peer) = selected_connected_stream(&registry, &inbox, &owner);
        selected_fill_stream_send_buffer(&registry, &socket);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_send(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &socket, &handle);

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn owner_cleanup_silently_retires_pending_send() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 47);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let queued_bytes = selected_fill_stream_send_buffer(&registry, &socket);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_send(&registry, socket.clone(), handle),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&socket)).is_none());

        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted a send lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    fn selected_install_sendfile_for_test(
        registry: &PrimSocketRegistry,
        socket: &dreamvm_term::Ref,
        owner: &Pid,
    ) -> (Arc<Slot>, dreamvm_term::Ref, std::sync::Weak<OwnedFd>) {
        let slot = registry.get(&selected_test_key(socket)).expect("slot");
        let (handle, key) = selected_test_ref(registry);
        let registration = match admit_writer_ref(&slot, key, handle.clone(), owner.clone()) {
            QueueAdmission::Active(registration) => registration,
            _ => panic!("fixture writer must be admitted"),
        };
        let file = Arc::new(std::fs::File::open("/dev/null").expect("file").into());
        let weak = Arc::downgrade(&file);
        *slot.active_sendfile.lock().expect("active sendfile") = Some(ActiveSendfile {
            file_fd: file,
            owner: Some(owner.clone()),
            key,
            registration: Arc::clone(&registration),
        });
        arm_queued_sendto_ready_ref(&slot, registration);
        (slot, handle, weak)
    }

    #[test]
    fn sendfile_cancel_drops_retained_file_and_stops_writability() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 73);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());
        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let queued_bytes = selected_fill_stream_send_buffer(&registry, &socket);
        let (slot, handle, file) = selected_install_sendfile_for_test(&registry, &socket, &owner);
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "sendfile", handle),
            SocketTestReply::Atom("ok".into())
        );
        assert!(
            slot.active_sendfile
                .lock()
                .expect("active sendfile")
                .is_none()
        );
        assert!(
            file.upgrade().is_none(),
            "cancel must retire the actual source duplicate"
        );
        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(inbox.drain().is_empty());
        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn close_and_owner_exit_reclaim_sendfile_continuation_state() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 74);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());
        let (closed_socket, _closed_peer) = selected_connected_stream(&registry, &inbox, &owner);
        let _ = selected_fill_stream_send_buffer(&registry, &closed_socket);
        let (closed_slot, close_handle, closed_file) =
            selected_install_sendfile_for_test(&registry, &closed_socket, &owner);
        assert_eq!(
            selected_test_close(&registry, closed_socket.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert!(
            closed_slot
                .active_sendfile
                .lock()
                .expect("active sendfile")
                .is_none()
        );
        assert!(
            closed_file.upgrade().is_none(),
            "close must retire the actual duplicate"
        );
        let close_messages = inbox.drain();
        assert_eq!(close_messages.len(), 1);
        selected_test_abort_message(&close_messages[0], &closed_socket, &close_handle);
        let (owned_socket, _owned_peer) = selected_connected_stream(&registry, &inbox, &owner);
        let _ = selected_fill_stream_send_buffer(&registry, &owned_socket);
        let (owned_slot, _owner_handle, owned_file) =
            selected_install_sendfile_for_test(&registry, &owned_socket, &owner);
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&owned_socket)).is_none());
        assert!(
            owned_slot
                .active_sendfile
                .lock()
                .expect("active sendfile")
                .is_none()
        );
        assert!(
            owned_file.upgrade().is_none(),
            "owner exit must retire the actual duplicate"
        );
        assert!(inbox.drain().is_empty());
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn close_retains_info_identity_after_owner_exit_without_retaining_live_slot() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&registry));
        let inbox = Arc::new(NativeMessageInbox::new());
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        let owner = test_pid(&registry, 71);
        async_bif::set_current_pid(owner.clone());
        let socket = selected_test_open(&registry, false);
        let key = selected_test_key(&socket);
        let live_slot = Arc::downgrade(&registry.get(&key).expect("live socket slot"));
        let info = |socket| {
            selected_socket_test_call(
                &registry,
                vec![socket_test_plan(socket)],
                bif_ps_nif_info_1_selected_shim,
            )
        };
        assert_eq!(
            info(socket.clone()),
            SocketTestReply::Info {
                pairs: 11,
                owner_undefined: false
            }
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            info(socket.clone()),
            SocketTestReply::Info {
                pairs: 11,
                owner_undefined: true
            },
            "info/1 on a just-closed handle returns the closed-state map"
        );
        assert!(registry.closed_info(&key).is_some());
        assert!(registry.get(&key).is_none());
        assert!(
            live_slot.upgrade().is_none(),
            "closed identity does not retain the live socket"
        );
        registry.close_owned_by(&owner);
        assert!(registry.closed_info(&key).is_some());
        assert!(registry.get(&key).is_none());
        assert!(live_slot.upgrade().is_none());
        assert_eq!(
            info(socket),
            SocketTestReply::Info {
                pairs: 11,
                owner_undefined: true
            },
            "owner exit preserves the closed handle's scalar identity"
        );
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[cfg(not(any(
        target_os = "fuchsia",
        target_os = "redox",
        target_os = "solaris",
        target_os = "illumos",
        target_os = "haiku"
    )))]
    #[test]
    fn ip_tos_codec_preserves_windows_atom_boundary() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let numeric = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(184)?;
            builder.select_result(value)
        })
        .expect("numeric TOS plan");
        let structured = PreparedTermBuildPlan::build(0, |builder, _| {
            let precedence = builder.atom(Atom::known("priority"))?;
            let tos = builder.atom(Atom::known("throughput"))?;
            let value = builder.ordered_atom_map(&[
                (Atom::known("precedence"), precedence),
                (Atom::known("tos"), tos),
            ])?;
            builder.select_result(value)
        })
        .expect("structured TOS plan");
        // prim_socket_nif.c shifts priority (the CS1 value 8) by five,
        // then masks it to zero; throughput contributes the native value 8.
        for (plan, expected) in [
            (numeric, Some(184)),
            (structured, Some(8)),
            (
                socket_test_atom("ef"),
                if cfg!(windows) { None } else { Some(184) },
            ),
        ] {
            assert_eq!(
                selected_socket_test_call(&registry, vec![plan], |call, args| {
                    assert_eq!(
                        args.with_term_ref(0, |value| selected_named_int_payload(
                            value,
                            ("ip", "tos")
                        ))
                        .unwrap()
                        .unwrap(),
                        expected
                    );
                    call.return_atom(args, Atom::known("ok"))
                        .expect("TOS test terminal")
                }),
                SocketTestReply::Atom("ok".into())
            );
        }
    }

    #[test]
    fn modern_socket_options_stay_in_their_vm_registry() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let first = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let second = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&first));
        let integer = |number| {
            PreparedTermBuildPlan::build(0, move |builder, _| {
                let value = builder.small(number)?;
                builder.select_result(value)
            })
            .expect("integer option plan")
        };
        let options = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.ordered_atom_map(&[])?;
            builder.select_result(value)
        })
        .expect("open options plan");
        let socket = selected_accepted(selected_socket_test_call(
            &first,
            vec![
                socket_test_atom("inet6"),
                socket_test_atom("dgram"),
                integer(i64::from(libc::IPPROTO_UDP)),
                options,
            ],
            bif_ps_nif_open_4_selected_shim,
        ));
        let level = || integer(i64::from(libc::IPPROTO_IPV6));
        let option = || integer(i64::from(libc::IPV6_V6ONLY));
        assert_eq!(
            selected_socket_test_call(
                &first,
                vec![
                    socket_test_plan(socket.clone()),
                    level(),
                    option(),
                    socket_test_atom("true"),
                    integer(0)
                ],
                bif_ps_nif_setopt_5_selected_shim
            ),
            SocketTestReply::Atom("ok".into())
        );

        set_current_prim_socket_registry(second);
        assert_eq!(
            selected_socket_test_call(
                &first,
                vec![socket_test_plan(socket.clone()), level(), option()],
                bif_ps_nif_getopt_3_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::Badarg)
        );
        set_current_prim_socket_registry(Arc::clone(&first));
        assert_eq!(
            selected_socket_test_call(
                &first,
                vec![socket_test_plan(socket.clone()), level(), option()],
                bif_ps_nif_getopt_3_selected_shim
            ),
            SocketTestReply::Boolean(true)
        );

        assert_eq!(
            selected_test_close(&first, socket),
            SocketTestReply::Atom("ok".into())
        );
        clear_current_prim_socket_registry();
    }

    #[test]
    fn use_registry_activation_is_idempotent_and_emits_one_lifecycle_pair() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));

        let socket = selected_test_open(&registry, false);
        assert!(inbox.is_empty(), "disabled open is not registered");
        let option = || {
            PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(1010)?;
                builder.select_result(value)
            })
            .expect("registry option plan")
        };
        let native = || {
            PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(0)?;
                builder.select_result(value)
            })
            .expect("native flag plan")
        };
        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![
                    socket_test_plan(socket.clone()),
                    socket_test_atom("otp"),
                    option()
                ],
                bif_ps_nif_getopt_3_selected_shim
            ),
            SocketTestReply::Boolean(false)
        );

        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![
                    socket_test_plan(socket.clone()),
                    socket_test_atom("otp"),
                    option(),
                    socket_test_atom("true"),
                    native()
                ],
                bif_ps_nif_setopt_5_selected_shim
            ),
            SocketTestReply::Atom("ok".to_owned())
        );
        assert_eq!(inbox.len(), 1, "activation emits one add");
        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![
                    socket_test_plan(socket.clone()),
                    socket_test_atom("otp"),
                    option(),
                    socket_test_atom("true"),
                    native()
                ],
                bif_ps_nif_setopt_5_selected_shim
            ),
            SocketTestReply::Atom("ok".to_owned())
        );
        assert_eq!(inbox.len(), 1, "repeat activation emits no duplicate");

        assert_eq!(
            selected_test_close(&registry, socket),
            SocketTestReply::Atom("ok".to_owned())
        );
        assert_eq!(inbox.len(), 2, "close emits the matching delete");
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    /// The table is the capability answer, so nothing may be reachable through
    /// `setopt`/`getopt` without being advertised, and nothing advertised may
    /// be missing an implementation.
    #[test]
    fn every_advertised_option_is_hosted_and_every_hosted_option_is_advertised() {
        for (level, _) in OPTION_LEVELS {
            let advertised = supported_option_names(level);
            let structured: &[&str] = STRUCTURED_OPTIONS
                .iter()
                .find(|(candidate, _)| *candidate == *level)
                .map_or(&[], |(_, names)| *names);
            for name in &advertised {
                assert!(
                    find_plain_option(level, name).is_some() || structured.contains(name),
                    "{level}/{name} is advertised with no implementation behind it"
                );
                assert!(
                    is_supported_option_name(level, name),
                    "{level}/{name} is listed but `is_supported/2` denies it"
                );
            }
            for option in OPTION_LEVELS
                .iter()
                .find(|(candidate, _)| *candidate == *level)
                .map_or::<&[PlainOpt], _>(&[], |(_, options)| *options)
                .iter()
                .filter(|option| option.hosted && option.advertised)
            {
                assert!(
                    advertised.contains(&option.name),
                    "{level}/{} is hosted but not advertised",
                    option.name
                );
                assert!(
                    !structured.contains(&option.name),
                    "{level}/{} is both a table row and a structured option",
                    option.name
                );
            }
        }
    }

    #[test]
    fn connected_stream_options_do_not_wait_for_a_pending_reader() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("listener address");
        let accept = std::thread::spawn(move || listener.accept().expect("accept").0);
        let client = std::net::TcpStream::connect(address).expect("connect");
        let accepted = accept.join().expect("accept thread");
        accepted.set_nonblocking(true).expect("set nonblocking");
        let state = make_stream_state(TcpStream::from_std(accepted).expect("tokio stream"));

        let SockState::Stream(stream) = &state else {
            unreachable!("make_stream_state always returns Stream")
        };
        let _pending_reader = stream.rd.try_lock().expect("read lock");
        assert!(
            stream.control.is_some(),
            "control descriptor was duplicated"
        );
        with_host_socket(&state, |socket| socket.set_nodelay(true)).expect("set nodelay");
        assert!(
            with_host_socket(&state, |socket| socket.nodelay()).expect("get nodelay"),
            "option state is shared with the live connected stream"
        );

        drop(client);
    }

    #[test]
    fn two_vm_prim_socket_registries_isolate_handles_and_recreation() {
        let vm_a = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let vm_b = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox_a = Arc::new(NativeMessageInbox::new());
        let inbox_b = Arc::new(NativeMessageInbox::new());
        let owner_a = test_pid(&vm_a, 1);
        let owner_b = test_pid(&vm_b, 1);
        async_bif::set_current_pid(owner_a.clone());

        set_current_prim_socket_registry(Arc::clone(&vm_a));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox_a));
        let socket_a = selected_test_open(&vm_a, true);
        assert!(
            selected_socket_select_ref_key(&socket_a, &vm_a).is_ok()
                && vm_a.get(&selected_test_key(&socket_a)).is_some()
        );
        assert_eq!(inbox_a.len(), 1, "VM A queued its registry add locally");
        assert_eq!(inbox_b.len(), 0);
        assert_eq!(vm_a.global_counters().num_sockets, 1);
        assert_eq!(vm_b.global_counters().num_sockets, 0);

        set_current_prim_socket_registry(Arc::clone(&vm_b));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox_b));
        async_bif::set_current_pid(owner_b.clone());
        assert!(selected_socket_select_ref_key(&socket_a, &vm_b).is_err());
        let foreign = dreamvm_term::Ref::external(socket_a.to_erly());
        assert_eq!(
            selected_socket_test_call(
                &vm_b,
                vec![socket_test_plan(foreign.clone())],
                bif_ps_nif_sockname_1_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::Badarg)
        );
        let (cancel_handle, _) = selected_test_ref(&vm_b);
        assert_eq!(
            selected_test_cancel(&vm_b, foreign, cancel_handle),
            SocketTestReply::Exception(ExceptionSpec::Badarg)
        );
        let socket_b = selected_test_open(&vm_b, true);
        assert_eq!(inbox_a.len(), 1);
        assert_eq!(inbox_b.len(), 1, "VM B queued its registry add locally");
        assert_eq!(vm_a.global_counters().num_sockets, 1);
        assert_eq!(vm_b.global_counters().num_sockets, 1);
        assert_ne!(
            selected_test_key(&socket_a),
            selected_test_key(&socket_b),
            "socket references use the process-wide canonical counter"
        );

        set_current_prim_socket_registry(Arc::clone(&vm_a));
        assert!(vm_a.get(&selected_test_key(&socket_a)).is_some());
        assert!(selected_socket_select_ref_key(&socket_b, &vm_a).is_err());
        assert_eq!(vm_a.close_owned_by(&owner_b), 0);
        assert_eq!(vm_a.close_owned_by(&owner_a), 1);
        assert_eq!(
            inbox_a.len(),
            2,
            "owner cleanup uses the socket's captured VM A inbox"
        );
        assert_eq!(inbox_b.len(), 1);
        assert_eq!(vm_a.global_counters().num_sockets, 0);
        assert_eq!(vm_b.global_counters().num_sockets, 1);

        set_current_prim_socket_registry(Arc::clone(&vm_b));
        assert!(selected_socket_select_ref_key(&socket_a, &vm_b).is_err());
        assert!(vm_b.get(&selected_test_key(&socket_b)).is_some());

        clear_current_prim_socket_registry();
        drop(vm_a);
        let recreated_a = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&recreated_a));
        assert!(selected_socket_select_ref_key(&socket_a, &recreated_a).is_err());
        assert!(selected_socket_select_ref_key(&socket_b, &recreated_a).is_err());

        assert_eq!(vm_b.close_owned_by(&owner_a), 0);
        assert_eq!(vm_b.close_owned_by(&owner_b), 1);
        assert_eq!(inbox_b.len(), 2);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[tokio::test]
    async fn failed_reactor_conversion_keeps_the_same_descriptor_number_for_a_retry() {
        use std::os::fd::{AsRawFd, OwnedFd};
        // epoll refuses regular files, so registering this descriptor fails.
        let file = std::fs::File::open("/dev/null").unwrap();
        let socket = socket2::Socket::from(OwnedFd::from(file));
        socket.set_nonblocking(true).unwrap();
        let number = socket.as_raw_fd();
        let mut state = SockState::Raw(socket);
        let error = convert_raw_state(&mut state, |socket| {
            ModernDatagram::from_socket(SockDomain::Local, socket)
                .map(|socket| SockState::Udp(Arc::new(socket)))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EPERM));
        let SockState::Raw(socket) = &state else {
            panic!("a failed conversion must not close the slot");
        };
        assert_eq!(
            socket.as_raw_fd(),
            number,
            "cached descriptor numbers must stay valid"
        );
    }
}
