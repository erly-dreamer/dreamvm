//! Selected classic inet option queries over the canonical socket owners.
use crate::resource::PacketMode;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotId, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
use dreamvm_resources::socket_delivery::ActiveMode;
use dreamvm_term::{BuiltTerm, RegionSetTermBuildRejection, TermBuilder};
use erly_symbols::Atom;

// These portable output recipes contain no execution words or owner coordinates.
pub(crate) enum Value {
    Atom(Atom),
    Integer(i64),
    Tuple(Vec<Value>),
    List(Vec<Value>),
    Binary(Vec<u8>),
    Nil,
}
impl Value {
    pub(crate) fn atom(value: Atom) -> Self {
        Self::Atom(value)
    }
    pub(crate) fn boolean(value: bool) -> Self {
        Self::Atom(Atom::known(if value { "true" } else { "false" }))
    }
    pub(crate) fn tuple(value: Vec<Self>) -> Self {
        Self::Tuple(value)
    }
    fn nil() -> Self {
        Self::Nil
    }
    fn binary_bytes(&self) -> usize {
        match self {
            Self::Binary(bytes) => bytes.len(),
            Self::Tuple(values) | Self::List(values) => values.iter().map(Self::binary_bytes).sum(),
            _ => 0,
        }
    }
    fn build<'a>(
        &self,
        builder: &mut TermBuilder<'a>,
    ) -> Result<BuiltTerm<'a>, RegionSetTermBuildRejection> {
        match self {
            Self::Atom(value) => builder.atom(value.clone()),
            Self::Integer(value) => builder.small(*value),
            Self::Nil => builder.nil(),
            Self::Binary(value) => {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(value.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                bytes.extend_from_slice(value);
                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))
            }
            Self::Tuple(values) => {
                let mut fields = Vec::new();
                fields
                    .try_reserve_exact(values.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for value in values {
                    fields.push(value.build(builder)?);
                }
                builder.tuple(&fields)
            }
            Self::List(values) => {
                let mut list = builder.nil()?;
                for value in values.iter().rev() {
                    let head = value.build(builder)?;
                    list = builder.cons(head, list)?;
                }
                Ok(list)
            }
        }
    }
}
impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}
enum GetoptOutcome {
    Value(Value),
    Omit,
    Unknown,
}
struct GetoptState<'a> {
    active: ActiveMode,
    kernel: Option<&'a crate::resource::KernelOptSnapshot>,
    send_timeout_ms: Option<u64>,
    send_timeout_close: bool,
    exit_on_close: bool,
    soft_opts: &'a crate::resource::SoftOpts,
    datagram: bool,
    sctp: bool,
}
fn opt_bool(_name: &str, value: Option<bool>) -> GetoptOutcome {
    value.map_or(GetoptOutcome::Omit, |v| {
        GetoptOutcome::Value(Value::boolean(v))
    })
}
fn opt_int(_name: &str, value: Option<u32>) -> GetoptOutcome {
    value.map_or(GetoptOutcome::Omit, |v| {
        GetoptOutcome::Value(Value::from(i64::from(v)))
    })
}
fn active_mode_term(mode: ActiveMode) -> Value {
    match mode {
        ActiveMode::Passive => Value::boolean(false),
        ActiveMode::True => Value::boolean(true),
        ActiveMode::Once => Value::Atom(Atom::known("once")),
        ActiveMode::Multi(n) => Value::from(i64::from(n)),
        ActiveMode::DriverWord(word) => Value::Integer(i64::from(word)),
    }
}

fn getopts_pair(name: &str, state: &GetoptState<'_>) -> GetoptOutcome {
    let GetoptState {
        active,
        kernel,
        send_timeout_ms,
        send_timeout_close,
        exit_on_close,
        soft_opts,
        datagram,
        sctp,
    } = *state;

    let value: Value = match name {
        "active" => active_mode_term(active),
        "mode" => {
            if soft_opts.binary_mode != 0 {
                Value::atom(Atom::known("binary"))
            } else {
                Value::atom(Atom::known("list"))
            }
        }
        "nodelay" => match kernel.and_then(|k| k.nodelay) {
            Some(on) => Value::boolean(on),
            None => return GetoptOutcome::Omit,
        },
        "keepalive" => return opt_bool(name, kernel.and_then(|k| k.keepalive)),
        "packet" => match &soft_opts.packet {
            PacketMode::DriverWord(word) => Value::Integer(i64::from(*word)),
            PacketMode::Size(n) => Value::from(*n as i64),
            PacketMode::Named(s) => {
                let a: erly_symbols::Atom = match s.parse() {
                    Ok(a) => a,
                    Err(_) => return GetoptOutcome::Unknown,
                };
                Value::atom(a)
            }
        },
        "packet_size" => Value::from(soft_opts.packet_size as i64),
        "buffer" => Value::from(soft_opts.buffer as i64),
        "priority" => match kernel.and_then(|k| k.priority) {
            Some(priority) => Value::from(priority as i64),
            None => return GetoptOutcome::Omit,
        },
        "tos" => match kernel.and_then(|k| k.tos) {
            Some(tos) => Value::from(tos as i64),
            None => return GetoptOutcome::Omit,
        },
        "multicast_if" => match kernel.map(|k| k.multicast_if) {
            Some(crate::resource::MulticastInterface::Ipv4(bytes)) => Value::Tuple(
                bytes
                    .into_iter()
                    .map(|byte| Value::Integer(i64::from(byte)))
                    .collect(),
            ),
            Some(crate::resource::MulticastInterface::Ipv6(index)) => {
                Value::Integer(i64::from(index))
            }
            Some(crate::resource::MulticastInterface::Unsupported) => {
                return GetoptOutcome::Unknown;
            }
            _ => return GetoptOutcome::Omit,
        },
        "multicast_ttl" => match kernel.and_then(|k| k.multicast_ttl) {
            Some(ttl) => Value::from(ttl as i64),
            None => return GetoptOutcome::Omit,
        },
        "multicast_loop" => match kernel.and_then(|k| k.multicast_loop) {
            Some(on) => Value::boolean(on),
            None => return GetoptOutcome::Omit,
        },
        "delay_send" | "send_timeout" | "send_timeout_close" | "high_watermark"
        | "low_watermark" | "show_econnreset" | "read_ahead" | "user_timeout" | "nopush"
            if datagram =>
        {
            return GetoptOutcome::Omit;
        }
        "read_packets" if !datagram => return GetoptOutcome::Omit,
        "netns" => return GetoptOutcome::Omit,
        "delay_send" => Value::boolean(soft_opts.delay_send),
        "high_msgq_watermark" => {
            Value::from(soft_opts.high_msgq_watermark.min(i32::MAX as usize) as i64)
        }
        "low_msgq_watermark" => {
            Value::from(soft_opts.low_msgq_watermark.min(i32::MAX as usize) as i64)
        }
        "read_packets" => Value::from(soft_opts.read_packets as i64),
        "show_econnreset" => Value::boolean(soft_opts.show_econnreset),
        "read_ahead" => Value::boolean(soft_opts.read_ahead),
        "user_timeout" => Value::from(soft_opts.user_timeout as i64),
        "debug" => Value::boolean(soft_opts.debug),
        "nopush" => Value::boolean(soft_opts.nopush),
        "non_block_send" => Value::boolean(false),
        "header" => Value::from(soft_opts.header as i64),
        "deliver" => {
            if soft_opts.deliver_term != 0 {
                Value::atom(Atom::known("term"))
            } else {
                Value::atom(Atom::known("port"))
            }
        }
        "high_watermark" => Value::from(soft_opts.high_watermark as i64),
        "low_watermark" => Value::from(soft_opts.low_watermark as i64),
        "reuseaddr" => return opt_bool(name, kernel.and_then(|k| k.reuseaddr)),
        "linger" => {
            let Some((onoff, secs)) = kernel.and_then(|k| k.linger) else {
                return GetoptOutcome::Omit;
            };
            Value::tuple(vec![Value::boolean(onoff), Value::from(secs as i64)])
        }
        "recbuf" => {
            return opt_int(
                name,
                kernel
                    .and_then(|k| k.recbuf)
                    .and_then(|v| u32::try_from(v).ok()),
            );
        }
        "sndbuf" => {
            return opt_int(
                name,
                kernel
                    .and_then(|k| k.sndbuf)
                    .and_then(|v| u32::try_from(v).ok()),
            );
        }
        "send_timeout" => match send_timeout_ms {
            Some(ms) => Value::from(ms as i64),
            None => Value::atom(Atom::known("infinity")),
        },
        "send_timeout_close" => {
            if send_timeout_close {
                Value::atom(Atom::known("true"))
            } else {
                Value::atom(Atom::known("false"))
            }
        }
        "exit_on_close" => {
            if exit_on_close {
                Value::atom(Atom::known("true"))
            } else {
                Value::atom(Atom::known("false"))
            }
        }
        "reuseport" => return opt_bool(name, kernel.and_then(|k| k.reuseport)),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "reuseport_lb" => return opt_bool(name, kernel.and_then(|k| k.reuseport)),
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        "reuseport_lb" => return GetoptOutcome::Omit,
        #[cfg(not(windows))]
        "exclusiveaddruse" if !sctp => Value::boolean(false),
        "exclusiveaddruse" => return GetoptOutcome::Omit,
        "broadcast" => return opt_bool(name, kernel.and_then(|k| k.broadcast)),
        "dontroute" => return opt_bool(name, kernel.and_then(|k| k.dontroute)),
        "recvtos" => return opt_bool(name, kernel.and_then(|k| k.recvtos)),
        "recvttl" => return opt_bool(name, kernel.and_then(|k| k.recvttl)),
        "recvtclass" => return opt_bool(name, kernel.and_then(|k| k.recvtclass)),
        "ipv6_v6only" => return opt_bool(name, kernel.and_then(|k| k.only_v6)),
        "ttl" => return opt_int(name, kernel.and_then(|k| k.ttl)),
        "keepidle" => return opt_int(name, kernel.and_then(|k| k.keepidle)),
        "keepintvl" => return opt_int(name, kernel.and_then(|k| k.keepintvl)),
        "keepcnt" => return opt_int(name, kernel.and_then(|k| k.keepcnt)),
        "tclass" => return opt_int(name, kernel.and_then(|k| k.tclass)),
        "pktoptions" => Value::nil(),
        _ => return GetoptOutcome::Unknown,
    };

    GetoptOutcome::Value(value)
}

struct Snapshot {
    active: ActiveMode,
    kernel: crate::resource::KernelOptSnapshot,
    soft: crate::resource::SoftOpts,
    datagram: bool,
    sctp: bool,
}
impl Snapshot {
    fn state(&self) -> GetoptState<'_> {
        GetoptState {
            active: self.active,
            kernel: Some(&self.kernel),
            send_timeout_ms: self.soft.send_timeout_ms,
            send_timeout_close: self.soft.send_timeout_close != 0,
            exit_on_close: self.soft.exit_on_close != 0,
            soft_opts: &self.soft,
            datagram: self.datagram,
            sctp: self.sctp,
        }
    }
    #[cfg(not(feature = "getopts-requested-kernel"))]
    fn from_socket(socket: &crate::resource::SocketState) -> Self {
        let inner = socket.inner();
        let mut soft = socket.soft_opts();
        soft.send_timeout_ms = socket.send_timeout_ms();
        soft.send_timeout_close = socket.send_timeout_close_word();
        soft.exit_on_close = inner
            .exit_on_close
            .load(std::sync::atomic::Ordering::Acquire);
        let active = socket.active_mode_with(dreamvm_resources::socket_delivery::active_mode);
        Self {
            active,
            kernel: inner.socket_fd.kernel_opts(),
            soft,
            datagram: false,
            sctp: false,
        }
    }
    #[cfg(not(feature = "getopts-requested-kernel"))]
    fn from_listener(listener: &crate::resource::ListenerState) -> Option<Self> {
        Some(Self {
            active: listener.listen_active(),
            kernel: listener.kernel_opts()?,
            soft: listener.soft_opts(),
            datagram: false,
            sctp: false,
        })
    }
    #[cfg(not(feature = "getopts-requested-kernel"))]
    fn from_datagram(socket: &crate::udp::UdpSocketState) -> Self {
        let inner = socket.inner();
        let mut soft = socket.soft_opts();
        soft.binary_mode = inner.binary_mode.load(std::sync::atomic::Ordering::Acquire);
        let active = socket
            .delivery_id()
            .and_then(dreamvm_resources::socket_delivery::active_mode)
            .unwrap_or(ActiveMode::Passive);
        Self {
            active,
            kernel: inner.sock_handle.kernel_opts(),
            soft,
            datagram: true,
            sctp: matches!(
                inner.sock_handle.as_ref(),
                crate::resource::DatagramSocket::Sctp(_)
            ),
        }
    }
    #[cfg(not(feature = "getopts-requested-kernel"))]
    fn read(resource: &dreamvm_term::ResourceRef) -> Option<Self> {
        if let Some(socket) = crate::tcp::lookup_socket(resource) {
            return socket.with_value(Self::from_socket).ok();
        }
        if let Some(listener) = crate::tcp::lookup_listener(resource) {
            return listener.with_value(Self::from_listener).ok().flatten();
        }
        crate::udp::lookup_udp(resource)?
            .with_value(Self::from_datagram)
            .ok()
    }
    #[cfg(not(feature = "getopts-requested-kernel"))]
    fn read_classic(resource: &crate::classic_port::ClassicPortResource) -> Option<Self> {
        use crate::classic_port::ClassicResource;
        match resource.original_resource() {
            ClassicResource::Connected(socket) => socket.with_value(Self::from_socket).ok(),
            ClassicResource::Listener(listener) => {
                listener.with_value(Self::from_listener).ok().flatten()
            }
            ClassicResource::Datagram(socket) => socket.with_value(Self::from_datagram).ok(),
        }
    }

    #[cfg(feature = "getopts-requested-kernel")]
    fn from_socket(
        socket: &crate::resource::SocketState,
        mask: crate::resource::KernelOptMask,
    ) -> Self {
        let inner = socket.inner();
        let mut soft = socket.soft_opts();
        soft.send_timeout_ms = socket.send_timeout_ms();
        soft.send_timeout_close = socket.send_timeout_close_word();
        soft.exit_on_close = inner
            .exit_on_close
            .load(std::sync::atomic::Ordering::Acquire);
        let active = socket.active_mode_with(dreamvm_resources::socket_delivery::active_mode);
        Self {
            active,
            kernel: inner.socket_fd.requested_kernel_opts(mask),
            soft,
            datagram: false,
            sctp: false,
        }
    }
    #[cfg(feature = "getopts-requested-kernel")]
    fn from_listener(
        listener: &crate::resource::ListenerState,
        mask: crate::resource::KernelOptMask,
    ) -> Option<Self> {
        Some(Self {
            active: listener.listen_active(),
            kernel: listener.requested_kernel_opts(mask)?,
            soft: listener.soft_opts(),
            datagram: false,
            sctp: false,
        })
    }
    #[cfg(feature = "getopts-requested-kernel")]
    fn from_datagram(
        socket: &crate::udp::UdpSocketState,
        mask: crate::resource::KernelOptMask,
    ) -> Self {
        let inner = socket.inner();
        let mut soft = socket.soft_opts();
        soft.binary_mode = inner.binary_mode.load(std::sync::atomic::Ordering::Acquire);
        let active = socket
            .delivery_id()
            .and_then(dreamvm_resources::socket_delivery::active_mode)
            .unwrap_or(ActiveMode::Passive);
        Self {
            active,
            kernel: inner.sock_handle.requested_kernel_opts(mask),
            soft,
            datagram: true,
            sctp: matches!(
                inner.sock_handle.as_ref(),
                crate::resource::DatagramSocket::Sctp(_)
            ),
        }
    }
    #[cfg(feature = "getopts-requested-kernel")]
    fn read(
        resource: &dreamvm_term::ResourceRef,
        mask: crate::resource::KernelOptMask,
    ) -> Option<Self> {
        if let Some(socket) = crate::tcp::lookup_socket(resource) {
            return socket
                .with_value(|state| Self::from_socket(state, mask))
                .ok();
        }
        if let Some(listener) = crate::tcp::lookup_listener(resource) {
            return listener
                .with_value(|state| Self::from_listener(state, mask))
                .ok()
                .flatten();
        }
        crate::udp::lookup_udp(resource)?
            .with_value(|state| Self::from_datagram(state, mask))
            .ok()
    }
    #[cfg(feature = "getopts-requested-kernel")]
    fn read_classic(
        resource: &crate::classic_port::ClassicPortResource,
        mask: crate::resource::KernelOptMask,
    ) -> Option<Self> {
        use crate::classic_port::ClassicResource;
        match resource.original_resource() {
            ClassicResource::Connected(socket) => socket
                .with_value(|state| Self::from_socket(state, mask))
                .ok(),
            ClassicResource::Listener(listener) => listener
                .with_value(|state| Self::from_listener(state, mask))
                .ok()
                .flatten(),
            ClassicResource::Datagram(socket) => socket
                .with_value(|state| Self::from_datagram(state, mask))
                .ok(),
        }
    }
}

// One parsed entry and one result install are retained independently so a
// destination refusal never repeats an already accepted output cons.
struct Seed {
    malformed: bool,
}
impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        3
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 => Some(YieldingRootSeed::Argument(0)),
            1 => Some(YieldingRootSeed::Argument(1)),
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
        Ok(Box::new(Query {
            socket: *socket,
            cursor: *cursor,
            output: *output,
            pending: None,
            keys: Vec::new(),
            snapshot: None,
            next: None,
            value: None,
            validated: false,
            prepared: 0,
            build_charge: None,
            malformed: self.malformed,
            driver_rejected: false,
            encoded_arities: Vec::new(),
            #[cfg(feature = "getopts-requested-kernel")]
            kernel_mask: crate::resource::KernelOptMask::default(),
        }))
    }
}
struct Query {
    socket: YieldingRootId,
    cursor: YieldingRootId,
    output: YieldingRootId,
    pending: Option<YieldingRootId>,
    keys: Vec<Key>,
    snapshot: Option<Snapshot>,
    next: Option<usize>,
    value: Option<Value>,
    validated: bool,
    prepared: usize,
    build_charge: Option<usize>,
    malformed: bool,
    driver_rejected: bool,
    encoded_arities: Vec<u8>,
    #[cfg(feature = "getopts-requested-kernel")]
    kernel_mask: crate::resource::KernelOptMask,
}
impl Query {
    fn error(
        &self,
        context: &mut YieldingResumeContext<'_>,
        work: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_term(&[], |builder, _| {
            let error = builder.atom(Atom::known("error"))?;
            let reason = builder.atom(Atom::known("einval"))?;
            let pair = builder.tuple(&[error, reason])?;
            builder.select_result(pair)
        })?;
        Ok(YieldingBifStep::Complete { reductions: work })
    }
}
impl YieldingBifContinuation for Query {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.malformed {
            context.raise_inet_options_function_clause(
                self.cursor,
                dreamvm_error::InetOptionsFunctionClauseKind::Argument,
                &[],
            )?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        let mut work = 0;
        while work < 64 {
            if !self.validated {
                if let Some(head) = self.pending {
                    self.keys
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Build)?;
                    self.encoded_arities
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Build)?;
                    let arity = if context.tuple_arity(head)?.is_some() {
                        3
                    } else {
                        2
                    };
                    let Some(key) = parse_key(context, head)? else {
                        return self.error(context, work);
                    };
                    if matches!(&key, Key::Raw { size, .. } if *size > 65536) {
                        self.driver_rejected = true;
                    }
                    #[cfg(feature = "getopts-requested-kernel")]
                    if let Key::Name(name) = &key {
                        self.kernel_mask.include_name(name.as_str());
                    }
                    self.keys.push(key);
                    self.encoded_arities.push(arity);
                    context.release_root(head)?;
                    self.pending = None;
                    work += 1;
                    continue;
                }
                match context.pop_list_root(self.cursor)? {
                    YieldingListCell::Cons { head } => self.pending = Some(head),
                    YieldingListCell::Nil => self.validated = true,
                    YieldingListCell::Improper => {
                        context.raise_inet_options_function_clause(
                            self.cursor,
                            dreamvm_error::InetOptionsFunctionClauseKind::ImproperTail,
                            &self.encoded_arities,
                        )?;
                        return Ok(YieldingBifStep::Complete { reductions: work });
                    }
                }
                work += 1;
                continue;
            }
            // Encoding the complete list precedes the driver's buffer limit.
            // An improper suffix therefore still raises at enc_opts/1.
            if self.driver_rejected {
                return self.error(context, work);
            }
            if self.prepared < self.keys.len() {
                if let Key::Raw {
                    size,
                    source,
                    bytes,
                    ..
                } = &mut self.keys[self.prepared]
                    && bytes.len() < *size
                {
                    if bytes.is_empty() {
                        bytes
                            .try_reserve_exact(*size)
                            .map_err(|_| YieldingResumeFailure::Build)?;
                    }
                    let len = (*size - bytes.len()).min((64 - work) as usize);
                    let mut chunk = [0; 64];
                    if let Some(root) = *source
                        && !context.copy_binary_window(root, bytes.len(), &mut chunk[..len])?
                    {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                    bytes.extend_from_slice(&chunk[..len]);
                    work += len as u32;
                    continue;
                }
                self.prepared += 1;
                work += 1;
                continue;
            }
            if self.snapshot.is_none() {
                let Some(resource) =
                    crate::classic_port::yielding_socket_resource(context, self.socket)?
                else {
                    return self.error(context, work);
                };
                let Some(snapshot) = Snapshot::read(
                    &resource,
                    #[cfg(feature = "getopts-requested-kernel")]
                    self.kernel_mask,
                ) else {
                    return self.error(context, work);
                };
                self.snapshot = Some(snapshot);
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
                    let pair = builder.tuple(&[ok, list])?;
                    builder.select_result(pair)
                })?;
                return Ok(YieldingBifStep::Complete { reductions: work });
            }
            if self.value.is_none() {
                let key = &mut self.keys[next - 1];
                let state = self
                    .snapshot
                    .as_ref()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?
                    .state();
                let outcome = match key {
                    Key::Name(name) if name.as_str() == "bind_to_device" => {
                        #[cfg(any(target_os = "linux", target_os = "android"))]
                        {
                            let Some(resource) = crate::classic_port::yielding_socket_resource(
                                context,
                                self.socket,
                            )?
                            else {
                                return self.error(context, work);
                            };
                            let mut bytes = Vec::new();
                            bytes
                                .try_reserve_exact(libc::IFNAMSIZ)
                                .map_err(|_| YieldingResumeFailure::Build)?;
                            bytes.resize(libc::IFNAMSIZ, 0);
                            match read_raw(
                                &resource,
                                libc::SOL_SOCKET,
                                libc::SO_BINDTODEVICE,
                                bytes,
                            )? {
                                Some(Some(mut bytes)) => {
                                    if let Some(end) = bytes.iter().position(|byte| *byte == 0) {
                                        bytes.truncate(end);
                                    }
                                    GetoptOutcome::Value(Value::Binary(bytes))
                                }
                                Some(None) => GetoptOutcome::Omit,
                                None => return self.error(context, work),
                            }
                        }
                        #[cfg(not(any(target_os = "linux", target_os = "android")))]
                        {
                            GetoptOutcome::Omit
                        }
                    }
                    Key::Name(name) => getopts_pair(name.as_str(), &state),
                    Key::Sctp { name, assoc, addr } => {
                        let Some(resource) =
                            crate::classic_port::yielding_socket_resource(context, self.socket)?
                        else {
                            return self.error(context, work);
                        };
                        match crate::sctp::with_sctp_socket(&resource, |socket| {
                            crate::sctp_opts::read_selected_getopt(
                                socket,
                                name.as_str(),
                                *assoc,
                                addr.as_ref(),
                            )
                        }) {
                            Some(Ok(Some(value))) => GetoptOutcome::Value(value),
                            Some(Ok(None)) => GetoptOutcome::Omit,
                            Some(Err(error)) => return Err(error),
                            None => return self.error(context, work),
                        }
                    }
                    Key::Raw {
                        level, name, bytes, ..
                    } => {
                        let Some(resource) =
                            crate::classic_port::yielding_socket_resource(context, self.socket)?
                        else {
                            return self.error(context, work);
                        };
                        match match read_raw(&resource, *level, *name, std::mem::take(bytes)) {
                            Ok(result) => result,
                            Err(error) => {
                                self.prepared = self.prepared.min(next - 1);
                                return Err(error);
                            }
                        } {
                            Some(Some(bytes)) => GetoptOutcome::Value(Value::Tuple(vec![
                                Value::Atom(Atom::known("raw")),
                                Value::Integer(i64::from(*level)),
                                Value::Integer(i64::from(*name)),
                                Value::Binary(bytes),
                            ])),
                            Some(None) => GetoptOutcome::Omit,
                            None => return self.error(context, work),
                        }
                    }
                };
                match outcome {
                    GetoptOutcome::Unknown => return self.error(context, work),
                    GetoptOutcome::Omit => {
                        self.next = Some(next - 1);
                        work += 1;
                        continue;
                    }
                    GetoptOutcome::Value(value) => self.value = Some(value),
                }
            }
            let value = self
                .value
                .as_ref()
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let charge = self
                .build_charge
                .get_or_insert_with(|| value.binary_bytes());
            if *charge != 0 {
                let charged = (*charge).min((64 - work) as usize);
                *charge -= charged;
                work += charged as u32;
                if *charge != 0 || work == 64 {
                    continue;
                }
            }
            let key = &self.keys[next - 1];
            self.build_charge = None;
            context.replace_root(self.output, &[self.output], |builder, roots| {
                let tail = builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let pair = match key {
                    Key::Name(name) | Key::Sctp { name, .. } => {
                        let name = builder.atom(name.clone())?;
                        let value = value.build(builder)?;
                        builder.tuple(&[name, value])?
                    }
                    Key::Raw { .. } => value.build(builder)?,
                };
                let list = builder.cons(pair, tail)?;
                builder.select_result(list)
            })?;
            self.value = None;
            self.build_charge = None;
            self.next = Some(next - 1);
            work += 1;
        }
        Ok(YieldingBifStep::Yielded { reductions: work })
    }
}

enum Key {
    Name(Atom),
    Raw {
        level: i32,
        name: i32,
        size: usize,
        source: Option<YieldingRootId>,
        bytes: Vec<u8>,
    },
    Sctp {
        name: Atom,
        assoc: i32,
        addr: Option<crate::sctp_opts::SctpAddrSpec>,
    },
}
fn low_integer(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<(bool, u32)>, YieldingResumeFailure> {
    use dreamvm_term::RegionSetIntegerSignMagnitude as Integer;
    let (negative, low) = match context.integer_sign_magnitude(root)? {
        Integer::Nonnegative(value) => (false, value as u32),
        Integer::Negative(value) => (true, value as u32),
        Integer::PositiveOverflow | Integer::NegativeOverflow => {
            let negative = matches!(
                context.integer_sign_magnitude(root)?,
                Integer::NegativeOverflow
            );
            let mut limb = [0];
            if context.copy_integer_limb_window(root, 0, &mut limb)? != Some(1) {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
            (negative, limb[0] as u32)
        }
        _ => return Ok(None),
    };
    Ok(Some((
        negative,
        if negative { low.wrapping_neg() } else { low },
    )))
}
fn scalar_field(
    context: &mut YieldingResumeContext<'_>,
    tuple: YieldingRootId,
    index: usize,
) -> Result<Option<i32>, YieldingResumeFailure> {
    let root = context.retain_tuple_element(tuple, index)?;
    let result = low_integer(context, root).map(|value| value.map(|(_, low)| low as i32));
    context.release_root(root)?;
    result
}

fn parse_key(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<Key>, YieldingResumeFailure> {
    if let Some(name) = context.atom_identity(root)? {
        // No reads occur before the complete request list is validated.
        if sctp_shape(name.as_str()).is_some() {
            if !is_sctp_bare_allowed(name.as_str()) {
                return Ok(None);
            }
            return Ok(Some(Key::Sctp {
                name,
                assoc: 0,
                addr: None,
            }));
        }
        return parse_named(name);
    }
    if context.tuple_arity(root)? == Some(2) {
        let tag = context.retain_tuple_element(root, 0)?;
        let result = context.atom_identity(tag);
        context.release_root(tag)?;
        let Some(name) = result? else {
            return Ok(None);
        };
        let value = context.retain_tuple_element(root, 1)?;
        let result = parse_supplied(context, &name, value);
        context.release_root(value)?;
        return result;
    }
    if context.tuple_arity(root)? != Some(4) {
        return Ok(None);
    }
    let tag = context.retain_tuple_element(root, 0)?;
    let name = context.atom_identity(tag);
    context.release_root(tag)?;
    if name?.is_none_or(|name| name.as_str() != "raw") {
        return Ok(None);
    }
    let Some(level) = scalar_field(context, root, 1)? else {
        return Ok(None);
    };
    let Some(name) = scalar_field(context, root, 2)? else {
        return Ok(None);
    };
    let size_root = context.retain_tuple_element(root, 3)?;
    let result = (|| {
        // binary_or_uint accepts every nonnegative integer. int32 emits its
        // low bits, including when the magnitude exceeds one machine word.
        if let Some((negative, size)) = low_integer(context, size_root)? {
            if negative {
                return Ok(None);
            }
            return Ok(Some(Key::Raw {
                level,
                name,
                size: size as usize,
                source: None,
                bytes: Vec::new(),
            }));
        }
        let Some(size) = context
            .binary_len(size_root)?
            .filter(|size| u32::try_from(*size).is_ok())
        else {
            return Ok(None);
        };
        Ok(Some(Key::Raw {
            level,
            name,
            size,
            source: Some(size_root),
            bytes: Vec::new(),
        }))
    })();
    if !matches!(
        &result,
        Ok(Some(Key::Raw {
            source: Some(_),
            ..
        }))
    ) {
        context.release_root(size_root)?;
    }
    result
}
fn read_raw(
    resource: &dreamvm_term::ResourceRef,
    level: i32,
    name: i32,
    bytes: Vec<u8>,
) -> Result<Option<Option<Vec<u8>>>, YieldingResumeFailure> {
    let result = if let Some(socket) = crate::tcp::lookup_socket(resource) {
        socket
            .with_value(|socket| {
                socket
                    .inner()
                    .socket_fd
                    .raw_getopt_buffer(level, name, bytes)
            })
            .ok()
    } else if let Some(listener) = crate::tcp::lookup_listener(resource) {
        listener
            .with_value(|listener| listener.raw_getopt_buffer(level, name, bytes))
            .ok()
            .flatten()
    } else if let Some(socket) = crate::udp::lookup_udp(resource) {
        socket
            .with_value(|socket| {
                socket
                    .inner()
                    .sock_handle
                    .raw_getopt_buffer(level, name, bytes)
            })
            .ok()
    } else {
        None
    };
    match result {
        Some(Ok(bytes)) => Ok(Some(Some(bytes))),
        Some(Err(error)) if error.kind() == std::io::ErrorKind::OutOfMemory => {
            Err(YieldingResumeFailure::Build)
        }
        Some(Err(_)) => Ok(Some(None)),
        None => Ok(None),
    }
}

fn read_classic_raw(
    resource: &crate::classic_port::ClassicPortResource,
    level: i32,
    name: i32,
    bytes: Vec<u8>,
) -> Result<Option<Option<Vec<u8>>>, YieldingResumeFailure> {
    use crate::classic_port::ClassicResource;
    let result = match resource.original_resource() {
        ClassicResource::Connected(socket) => socket
            .with_value(|socket| {
                socket
                    .inner()
                    .socket_fd
                    .raw_getopt_buffer(level, name, bytes)
            })
            .ok(),
        ClassicResource::Listener(listener) => listener
            .with_value(|listener| listener.raw_getopt_buffer(level, name, bytes))
            .ok()
            .flatten(),
        ClassicResource::Datagram(socket) => socket
            .with_value(|socket| {
                socket
                    .inner()
                    .sock_handle
                    .raw_getopt_buffer(level, name, bytes)
            })
            .ok(),
    };
    match result {
        Some(Ok(bytes)) => Ok(Some(Some(bytes))),
        Some(Err(error)) if error.kind() == std::io::ErrorKind::OutOfMemory => {
            Err(YieldingResumeFailure::Build)
        }
        Some(Err(_)) => Ok(Some(None)),
        None => Ok(None),
    }
}

fn is_sctp_bare_allowed(name: &str) -> bool {
    !matches!(
        name,
        "sctp_status" | "sctp_primary_addr" | "sctp_set_peer_primary_addr"
    )
}

fn sctp_shape(name: &str) -> Option<(usize, Option<usize>, Option<usize>)> {
    Some(match name {
        "sctp_nodelay"
        | "sctp_disable_fragments"
        | "sctp_i_want_mapped_v4_addr"
        | "sctp_autoclose"
        | "sctp_maxseg" => (0, None, None),
        "sctp_initmsg" => (5, None, None),
        "sctp_events" => (10, None, None),
        "sctp_rtoinfo" => (5, Some(1), None),
        "sctp_associnfo" => (7, Some(1), None),
        "sctp_adaptation_layer" => (2, None, None),
        "sctp_default_send_param" => (10, Some(9), None),
        "sctp_delayed_ack_time" => (3, Some(1), None),
        "sctp_status" => (10, Some(1), None),
        "sctp_primary_addr" => (3, Some(1), None),
        "sctp_get_peer_addr_info" => (8, Some(1), Some(2)),
        "sctp_peer_addr_params" => (8, Some(1), Some(2)),
        _ => return None,
    })
}

fn parse_ip_root(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<std::net::IpAddr>, YieldingResumeFailure> {
    match context.tuple_arity(root)? {
        Some(4) => {
            let mut octets = [0u8; 4];
            for (i, octet) in octets.iter_mut().enumerate() {
                let elem = context.retain_tuple_element(root, i)?;
                let val = low_integer(context, elem)?;
                context.release_root(elem)?;
                match val {
                    Some((false, v)) if v <= 255 => *octet = v as u8,
                    _ => return Ok(None),
                }
            }
            Ok(Some(std::net::IpAddr::V4(std::net::Ipv4Addr::from(octets))))
        }
        Some(8) => {
            let mut octets = [0u16; 8];
            for (i, octet) in octets.iter_mut().enumerate() {
                let elem = context.retain_tuple_element(root, i)?;
                let val = low_integer(context, elem)?;
                context.release_root(elem)?;
                match val {
                    Some((false, v)) if v <= 65535 => *octet = v as u16,
                    _ => return Ok(None),
                }
            }
            Ok(Some(std::net::IpAddr::V6(std::net::Ipv6Addr::from(octets))))
        }
        _ => Ok(None),
    }
}

fn parse_sctp_address_root(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<Option<crate::sctp_opts::SctpAddrSpec>>, YieldingResumeFailure> {
    if is_undefined(context, root)? {
        return Ok(Some(None));
    }
    if let Some(atom) = context.atom_identity(root)? {
        if atom.as_str() == "any" {
            return Ok(Some(Some(crate::sctp_opts::SctpAddrSpec::Any(0))));
        }
        return Ok(None);
    }
    if context.tuple_arity(root)? == Some(2) {
        let first = context.retain_tuple_element(root, 0)?;
        let second = context.retain_tuple_element(root, 1)?;
        let result = (|| -> Result<Option<Option<crate::sctp_opts::SctpAddrSpec>>, YieldingResumeFailure> {
            if let Some(fam) = context.atom_identity(first)? {
                if fam.as_str() == "any" {
                    if let Some((false, port)) = low_integer(context, second)?
                        && port <= 65535
                    {
                        return Ok(Some(Some(crate::sctp_opts::SctpAddrSpec::Any(port as u16))));
                    }
                    return Ok(None);
                } else if fam.as_str() == "inet" || fam.as_str() == "inet6" {
                    return parse_sctp_address_root(context, second);
                }
            }
            if let Some(ip) = parse_ip_root(context, first)?
                && let Some((false, port)) = low_integer(context, second)?
                && port <= 65535
            {
                return Ok(Some(Some(crate::sctp_opts::SctpAddrSpec::Ip(ip, port as u16))));
            }
            Ok(None)
        })();
        context.release_root(second)?;
        context.release_root(first)?;
        return result;
    }
    Ok(None)
}

fn is_undefined(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<bool, YieldingResumeFailure> {
    Ok(context
        .atom_identity(root)?
        .is_some_and(|atom| atom.as_str() == "undefined"))
}
fn parse_supplied(
    context: &mut YieldingResumeContext<'_>,
    name: &Atom,
    root: YieldingRootId,
) -> Result<Option<Key>, YieldingResumeFailure> {
    let undefined = is_undefined(context, root)?;
    let Some((arity, assoc_field, addr_field)) = sctp_shape(name.as_str()) else {
        return if undefined {
            parse_named(name.clone())
        } else {
            Ok(None)
        };
    };
    if undefined {
        if !is_sctp_bare_allowed(name.as_str()) {
            return Ok(None);
        }
        return Ok(Some(Key::Sctp {
            name: name.clone(),
            assoc: 0,
            addr: None,
        }));
    }
    if arity == 0 || context.tuple_arity(root)? != Some(arity) {
        return Ok(None);
    }
    let mut assoc = 0;
    let mut addr = None;
    // prim_inet:type_value_record starts at element 1 (after tag).
    // Non-request fields must be undefined for a GET operation.
    for index in 1..arity {
        let field = context.retain_tuple_element(root, index)?;
        let result = (|| {
            if Some(index) == assoc_field {
                if is_undefined(context, field)? {
                    if name.as_str() == "sctp_status"
                        || name.as_str() == "sctp_primary_addr"
                        || name.as_str() == "sctp_set_peer_primary_addr"
                    {
                        Ok(None)
                    } else {
                        Ok(Some(0))
                    }
                } else {
                    context
                        .integer_sign_magnitude(field)
                        .map(|value| match value {
                            dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(value) => {
                                u32::try_from(value).ok().map(|value| value as i32)
                            }
                            _ => None,
                        })
                }
            } else if Some(index) == addr_field {
                match parse_sctp_address_root(context, field)? {
                    Some(parsed) => {
                        addr = parsed;
                        Ok(Some(0))
                    }
                    None => Ok(None),
                }
            } else {
                is_undefined(context, field).map(|valid| valid.then_some(0))
            }
        })();
        context.release_root(field)?;
        let Some(value) = result? else {
            return Ok(None);
        };
        if Some(index) == assoc_field {
            assoc = value;
        }
    }
    Ok(Some(Key::Sctp {
        name: name.clone(),
        assoc,
        addr,
    }))
}
fn parse_named(name: Atom) -> Result<Option<Key>, YieldingResumeFailure> {
    // Supplied undefined uses the same recognized ordinary query names.
    const NAMES: &[&str] = &[
        "active",
        "mode",
        "nodelay",
        "keepalive",
        "packet",
        "packet_size",
        "buffer",
        "priority",
        "tos",
        "multicast_ttl",
        "multicast_loop",
        "multicast_if",
        "delay_send",
        "send_timeout",
        "send_timeout_close",
        "high_watermark",
        "low_watermark",
        "show_econnreset",
        "read_ahead",
        "user_timeout",
        "nopush",
        "read_packets",
        "netns",
        "high_msgq_watermark",
        "low_msgq_watermark",
        "debug",
        "non_block_send",
        "header",
        "deliver",
        "reuseaddr",
        "linger",
        "recbuf",
        "sndbuf",
        "exit_on_close",
        "reuseport",
        "broadcast",
        "dontroute",
        "recvtos",
        "recvttl",
        "recvtclass",
        "ipv6_v6only",
        "ttl",
        "keepidle",
        "keepintvl",
        "keepcnt",
        "tclass",
        "pktoptions",
        "reuseport_lb",
        "exclusiveaddruse",
        "bind_to_device",
    ];
    Ok(NAMES.contains(&name.as_str()).then_some(Key::Name(name)))
}

/// Read requested classic socket options from the current canonical descriptor.
#[dreamvm_bif_macro::bif(module = "inet", name = "getopts", arity = 2, cost = 5)]
pub fn getopts_2<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_getopts(call, args, false)
}

/// Serve the preloaded primitive query through the same canonical snapshot.
/// Port argument guards retain prim_inet's original function-clause origin.
#[dreamvm_bif_macro::bif(module = "prim_inet", name = "getopts", arity = 2, cost = 5)]
pub fn prim_getopts_2<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_getopts(call, args, true)
}

fn selected_getopts<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    primitive: bool,
) -> NativeOutcome<'call> {
    let classic = args.with_term_ref(0, |value| {
        if primitive {
            if value.as_port()?.is_none() {
                return Ok(Some(false));
            }
            // A live linked Port without a provider locator belongs to the
            // loaded wrapper and its original port_control protocol. Do not
            // start a native continuation that cannot borrow that backing.
            return match crate::classic_port::selected_socket_input(value)? {
                Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)) => Ok(None),
                _ => Ok(Some(true)),
            };
        }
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
                // A closed Port still satisfies the wrapper's is_port guard.
                // The fully validated query returns the driver einval result.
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
                .expect("options projection leaves the terminal available");
        }
    };
    let malformed = match args.with_term_ref(1, |value| value.class()) {
        Ok(Ok(dreamvm_term::LexicalTermClass::Nil | dreamvm_term::LexicalTermClass::ListCell)) => {
            false
        }
        Ok(Ok(_)) => true,
        _ => {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
                .expect("query terminal available");
        }
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed {
        malformed: invalid_socket || malformed,
    }))
}

// A linked raw descriptor uses the same selected host reader policy.
pub(crate) fn read_linked_kernel_opts(
    fd: impl std::os::fd::AsFd,
    request: &[u8],
) -> crate::resource::KernelOptSnapshot {
    #[cfg(feature = "getopts-requested-kernel")]
    {
        crate::resource::read_requested_kernel_opts(fd, classic_kernel_mask(request))
    }
    #[cfg(not(feature = "getopts-requested-kernel"))]
    {
        let _ = request;
        crate::resource::read_kernel_opts(fd)
    }
}

pub(crate) fn read_linked_external_kernel_opts(
    fd: crate::socket_descriptor::Nonowning,
    request: &[u8],
) -> crate::resource::KernelOptSnapshot {
    #[cfg(feature = "getopts-requested-kernel")]
    {
        crate::resource::read_external_kernel_opts(fd, classic_kernel_mask(request))
    }
    #[cfg(not(feature = "getopts-requested-kernel"))]
    {
        let _ = request;
        crate::resource::read_external_kernel_opts(fd)
    }
}

// Advisory only: never return an error or execute an option here. In particular,
// raw reads may consume state (SO_ERROR), so the retained named snapshot still
// precedes every raw read in the original executor below. A malformed suffix
// must not suppress the executor's accepted prefix effects.
#[cfg(feature = "getopts-requested-kernel")]
fn classic_kernel_mask(mut cursor: &[u8]) -> crate::resource::KernelOptMask {
    let mut mask = crate::resource::KernelOptMask::default();
    while let Some((&id, tail)) = cursor.split_first() {
        cursor = tail;
        if id == 34 {
            let Some(header) = cursor.get(..13) else {
                break;
            };
            let size =
                u32::from_be_bytes(header[9..13].try_into().expect("checked raw header")) as usize;
            if size > 64 * 1024 {
                break;
            }
            let supplied = header[8] != 0;
            let Some(skip) = 13_usize.checked_add(if supplied { size } else { 0 }) else {
                break;
            };
            let Some(rest) = cursor.get(skip..) else {
                break;
            };
            cursor = rest;
            continue;
        }
        let name = match id {
            0 => "reuseaddr",
            1 => "keepalive",
            2 => "dontroute",
            3 => "linger",
            4 => "broadcast",
            6 => "sndbuf",
            7 => "recbuf",
            8 => "priority",
            9 => "tos",
            10 => "nodelay",
            11 => "multicast_if",
            12 => "multicast_ttl",
            13 => "multicast_loop",
            16 => "ipv6_v6only",
            17 => "reuseport",
            #[cfg(any(target_os = "linux", target_os = "android"))]
            18 => "reuseport",
            41 => "tclass",
            43 => "recvtos",
            44 => "recvtclass",
            46 => "ttl",
            47 => "recvttl",
            51 => "keepcnt",
            52 => "keepidle",
            53 => "keepintvl",
            // These original cases do not read the common kernel snapshot.
            5 | 20..=28 | 30..=33 | 35..=39 | 48..=50 | 54 | 99 => continue,
            #[cfg(not(windows))]
            19 => continue,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            42 | 45 => continue,
            _ => break,
        };
        mask.include_name(name);
    }
    mask
}

// The control bytes are the pinned inet_drv protocol, not a term carrier.
// Keep the same typed socket snapshot used by selected inet:getopts.
pub(crate) fn classic_control_getopts(
    resource: &crate::classic_port::ClassicPortResource,
    request: &[u8],
    active: ActiveMode,
) -> Result<Vec<u8>, crate::classic_control::ClassicControlFailure> {
    use crate::classic_control::ClassicControlFailure as Error;
    const LIMIT: usize = 64 * 1024;
    let mut snapshot = Snapshot::read_classic(
        resource,
        #[cfg(feature = "getopts-requested-kernel")]
        classic_kernel_mask(request),
    )
    .ok_or(Error::Driver("einval"))?;
    snapshot.active = active;
    let mut reply = Vec::new();
    reply.try_reserve_exact(LIMIT).map_err(|_| Error::Storage)?;
    reply.push(1);
    let mut cursor = request;
    while let Some((&id, tail)) = cursor.split_first() {
        cursor = tail;
        // inet_fill_opts reserves the ordinary record before its switch,
        // including entries omitted after a failed host query.
        if reply.len().checked_add(5).is_none_or(|size| size > LIMIT) {
            return Err(Error::Driver("einval"));
        }
        if id == 34 {
            if cursor.len() < 13 {
                return Err(Error::Driver("einval"));
            }
            let level = i32::from_be_bytes(cursor[0..4].try_into().expect("checked raw header"));
            let name = i32::from_be_bytes(cursor[4..8].try_into().expect("checked raw header"));
            let supplied = cursor[8] != 0;
            let size =
                u32::from_be_bytes(cursor[9..13].try_into().expect("checked raw header")) as usize;
            cursor = &cursor[13..];
            if size > LIMIT || reply.len().checked_add(13 + size).is_none_or(|n| n > LIMIT) {
                return Err(Error::Driver("einval"));
            }
            if supplied && cursor.len() < size {
                return Err(Error::Driver("einval"));
            }
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(size).map_err(|_| Error::Storage)?;
            if supplied {
                bytes.extend_from_slice(&cursor[..size]);
                cursor = &cursor[size..];
            } else {
                bytes.resize(size, 0);
            }
            match read_classic_raw(resource, level, name, bytes).map_err(|_| Error::Storage)? {
                Some(Some(bytes)) => {
                    reply.push(id);
                    reply.extend_from_slice(&level.to_be_bytes());
                    reply.extend_from_slice(&name.to_be_bytes());
                    reply.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                    reply.extend_from_slice(&bytes);
                }
                Some(None) => {}
                None => return Err(Error::Driver("einval")),
            }
            continue;
        }
        if id == 19 {
            // inet_fill_opts returns zero for exclusiveaddruse off Windows.
            #[cfg(not(windows))]
            {
                reply.push(id);
                reply.extend_from_slice(&0_u32.to_be_bytes());
                continue;
            }
        }
        if id == 5 {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(4).map_err(|_| Error::Storage)?;
            bytes.resize(4, 0);
            if let Some(Some(bytes)) =
                read_classic_raw(resource, libc::SOL_SOCKET, libc::SO_OOBINLINE, bytes)
                    .map_err(|_| Error::Storage)?
            {
                let bytes: [u8; 4] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| Error::Driver("einval"))?;
                reply.push(id);
                reply.extend_from_slice(&u32::from_ne_bytes(bytes).to_be_bytes());
            }
            continue;
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if id == 42 {
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(libc::IFNAMSIZ)
                .map_err(|_| Error::Storage)?;
            bytes.resize(libc::IFNAMSIZ, 0);
            if let Some(Some(mut bytes)) =
                read_classic_raw(resource, libc::SOL_SOCKET, libc::SO_BINDTODEVICE, bytes)
                    .map_err(|_| Error::Storage)?
            {
                if let Some(end) = bytes.iter().position(|byte| *byte == 0) {
                    bytes.truncate(end);
                }
                if reply.len() + 5 + bytes.len() > LIMIT {
                    return Err(Error::Driver("einval"));
                }
                reply.push(id);
                reply.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                reply.extend_from_slice(&bytes);
            }
            continue;
        }
        if id == 38 {
            if let Some(bytes) = &snapshot.soft.namespace {
                let end = bytes
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(bytes.len());
                if reply.len() + 5 + end > LIMIT {
                    return Err(Error::Driver("einval"));
                }
                reply.push(id);
                reply.extend_from_slice(&(end as u32).to_be_bytes());
                reply.extend_from_slice(&bytes[..end]);
            }
            continue;
        }
        if id == 26 || (id == 35 && !snapshot.datagram) {
            let word = if id == 26 {
                snapshot.soft.exit_on_close
            } else {
                snapshot.soft.send_timeout_close
            };
            reply.push(id);
            reply.extend_from_slice(&word.to_be_bytes());
            continue;
        }
        if matches!(id, 24 | 25) {
            let word = if id == 24 {
                snapshot.soft.binary_mode
            } else {
                snapshot.soft.deliver_term
            };
            reply.push(id);
            reply.extend_from_slice(&word.to_be_bytes());
            continue;
        }
        if id == 23
            && let PacketMode::DriverWord(word) = snapshot.soft.packet
        {
            reply.push(id);
            reply.extend_from_slice(&word.to_be_bytes());
            continue;
        }
        let name = match id {
            0 => "reuseaddr",
            1 => "keepalive",
            2 => "dontroute",
            3 => "linger",
            4 => "broadcast",
            6 => "sndbuf",
            7 => "recbuf",
            8 => "priority",
            9 => "tos",
            10 => "nodelay",
            11 => "multicast_if",
            12 => "multicast_ttl",
            13 => "multicast_loop",
            16 => "ipv6_v6only",
            17 => "reuseport",
            #[cfg(any(target_os = "linux", target_os = "android"))]
            18 => "reuseport",
            20 => "buffer",
            21 => "header",
            22 => "active",
            23 => "packet",
            24 => "mode",
            25 => "deliver",
            26 => "exit_on_close",
            27 => "high_watermark",
            28 => "low_watermark",
            30 => "send_timeout",
            31 => "delay_send",
            32 => "packet_size",
            33 => "read_packets",
            35 => "send_timeout_close",
            36 => "high_msgq_watermark",
            37 => "low_msgq_watermark",
            38 => "netns",
            39 => "show_econnreset",
            41 => "tclass",
            43 => "recvtos",
            44 => "recvtclass",
            45 => "pktoptions",
            46 => "ttl",
            47 => "recvttl",
            48 => "nopush",
            49 => "read_ahead",
            50 => "non_block_send",
            51 => "keepcnt",
            52 => "keepidle",
            53 => "keepintvl",
            54 => "user_timeout",
            99 => "debug",
            _ => return Err(Error::Driver("einval")),
        };
        if id == 45 {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if let Some(bytes) = classic_pktoptions(resource)? {
                if reply.len() + 5 + bytes.len() > LIMIT {
                    return Err(Error::Driver("einval"));
                }
                reply.push(id);
                reply.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                reply.extend_from_slice(&bytes);
            }
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            return Err(Error::Driver("einval"));
            continue;
        }
        // OTP inet_fill_opts omits INET_LOPT_LINE_DELIM from its query switch.
        // The accepted setter remains independent of GETOPTS support.
        let outcome = getopts_pair(name, &snapshot.state());
        let value = match outcome {
            GetoptOutcome::Value(value) => value,
            GetoptOutcome::Omit => continue,
            GetoptOutcome::Unknown => return Err(Error::Driver("einval")),
        };
        if id == 22 {
            let (mode, count) = match snapshot.active {
                ActiveMode::Passive => (0_u32, None),
                ActiveMode::True => (1, None),
                ActiveMode::Once => (2, None),
                ActiveMode::Multi(count) => (3, Some(count)),
                ActiveMode::DriverWord(word) => (word as u32, None),
            };
            if count.is_some() && reply.len() + 7 > LIMIT {
                return Err(Error::Driver("einval"));
            }
            reply.push(id);
            reply.extend_from_slice(&mode.to_be_bytes());
            if let Some(count) = count {
                reply.extend_from_slice(&(count as i16).to_be_bytes());
            }
            continue;
        }
        if id == 11 {
            append_classic_multicast_interface(&mut reply, &value)?;
        } else if id == 3 {
            let Value::Tuple(fields) = value else {
                return Err(Error::Driver("einval"));
            };
            let [enabled, seconds] = fields.as_slice() else {
                return Err(Error::Driver("einval"));
            };
            if reply.len() + 9 > LIMIT {
                return Err(Error::Driver("einval"));
            }
            reply.push(id);
            reply.extend_from_slice(&control_word(enabled, id)?.to_be_bytes());
            reply.extend_from_slice(&control_word(seconds, id)?.to_be_bytes());
        } else {
            reply.push(id);
            reply.extend_from_slice(&control_word(&value, id)?.to_be_bytes());
        }
    }
    Ok(reply)
}
// prim_inet:dec_value(mif, ...) consumes the value word followed by a
// separate family word. Keep this deterministic codec independent of the
// pinned inet_drv getter's documented uninitialized-slot bug.
fn append_classic_multicast_interface(
    reply: &mut Vec<u8>,
    value: &Value,
) -> Result<(), crate::classic_control::ClassicControlFailure> {
    use crate::classic_control::ClassicControlFailure as Error;
    let (word, family) = if let Value::Tuple(fields) = value {
        let [a, b, c, d] = fields.as_slice() else {
            return Err(Error::Driver("einval"));
        };
        (
            [
                control_word(a, 11)? as u8,
                control_word(b, 11)? as u8,
                control_word(c, 11)? as u8,
                control_word(d, 11)? as u8,
            ],
            1_u32,
        )
    } else {
        (control_word(value, 11)?.to_be_bytes(), 2_u32)
    };
    if reply
        .len()
        .checked_add(9)
        .is_none_or(|length| length > 64 * 1024)
    {
        return Err(Error::Driver("einval"));
    }
    reply.push(11);
    reply.extend_from_slice(&word);
    reply.extend_from_slice(&family.to_be_bytes());
    Ok(())
}

fn control_word(
    value: &Value,
    id: u8,
) -> Result<u32, crate::classic_control::ClassicControlFailure> {
    use crate::classic_control::ClassicControlFailure as Error;
    match value {
        Value::Integer(value) => Ok(if id == 23 && *value == 4 {
            3
        } else {
            *value as u32
        }),
        Value::Atom(value) => Ok(match value.as_str() {
            "false" | "list" | "port" => 0,
            "true" | "binary" | "term" => 1,
            "infinity" => u32::MAX,
            "sunrm" if id == 23 => 5,
            "asn1" if id == 23 => 4,
            "cdr" if id == 23 => 6,
            "fcgi" if id == 23 => 7,
            "line" if id == 23 => 8,
            "tpkt" if id == 23 => 9,
            "http" if id == 23 => 10,
            "httph" if id == 23 => 11,
            "ssl_tls" if id == 23 => 12,
            "http_bin" if id == 23 => 13,
            "httph_bin" if id == 23 => 14,
            _ => return Err(Error::Driver("einval")),
        }),
        _ => Err(Error::Driver("einval")),
    }
}

#[cfg(all(test, feature = "getopts-requested-kernel"))]
mod requested_snapshot_tests {
    use super::*;

    fn mask(names: &[&str]) -> crate::resource::KernelOptMask {
        let mut mask = crate::resource::KernelOptMask::default();
        for name in names {
            mask.include_name(name);
        }
        mask
    }

    fn raw_record(supplied: u8, size: u32, body: &[u8]) -> Vec<u8> {
        let mut bytes = vec![34];
        bytes.extend_from_slice(&libc::SOL_SOCKET.to_be_bytes());
        bytes.extend_from_slice(&libc::SO_ERROR.to_be_bytes());
        bytes.push(supplied);
        bytes.extend_from_slice(&size.to_be_bytes());
        bytes.extend_from_slice(body);
        bytes
    }

    #[test]
    fn advisory_mask_skips_raw_input_bytes_and_keeps_following_named_options() {
        for supplied in [0, 1, 9] {
            let data = [0, 1, 2, 3, 4, 6, 8, 9, 10, 11, 34, 255];
            let mut request = vec![7];
            request.extend(raw_record(
                supplied,
                data.len() as u32,
                if supplied == 0 { &[] } else { &data },
            ));
            request.extend_from_slice(&[6, 7, 22, 24, 23]);
            assert_eq!(classic_kernel_mask(&request), mask(&["recbuf", "sndbuf"]));
        }
    }

    #[test]
    fn advisory_mask_stops_at_malformed_raw_or_unknown_suffix_without_reinterpreting_it() {
        let raw = raw_record(1, 5, &[0, 1, 2, 3, 4]);
        for cut in 1..raw.len() {
            let mut request = vec![7];
            request.extend_from_slice(&raw[..cut]);
            assert_eq!(classic_kernel_mask(&request), mask(&["recbuf"]));
        }
        let mut oversized = vec![7];
        oversized.extend(raw_record(0, 65537, &[]));
        oversized.push(6);
        assert_eq!(classic_kernel_mask(&oversized), mask(&["recbuf"]));
        assert_eq!(classic_kernel_mask(&[7, 255, 6]), mask(&["recbuf"]));
        assert_eq!(classic_kernel_mask(&[]), mask(&[]));
        assert_eq!(classic_kernel_mask(&[22, 24, 23]), mask(&[]));
    }

    #[test]
    fn empty_snapshot_still_requires_live_original_listener() {
        use crate::resource::{Endpoint, ListenerKind, ListenerState, SoftOpts};
        use std::sync::Arc;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let descriptor = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = descriptor.local_addr().unwrap();
        descriptor.set_nonblocking(true).unwrap();
        let listener = ListenerState::new(
            ListenerKind::Tcp(Arc::new(
                tokio::net::TcpListener::from_std(descriptor).unwrap(),
            )),
            Endpoint::Inet(address),
            None,
            SoftOpts::default(),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        );
        let snapshot = Snapshot::from_listener(&listener, mask(&[])).unwrap();
        assert!(snapshot.kernel.recbuf.is_none());
        assert!(matches!(snapshot.active, ActiveMode::Passive));
        crate::resource::listener_close(&listener.clone_inner());
        assert!(Snapshot::from_listener(&listener, mask(&[])).is_none());
        assert!(matches!(snapshot.active, ActiveMode::Passive));
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn classic_pktoptions(
    resource: &crate::classic_port::ClassicPortResource,
) -> Result<Option<Vec<u8>>, crate::classic_control::ClassicControlFailure> {
    use crate::classic_control::ClassicControlFailure as Error;
    use crate::classic_port::ClassicResource;
    use crate::resource::Endpoint;
    let endpoint = match resource.original_resource() {
        ClassicResource::Connected(socket) => socket
            .with_value(|state| crate::resource::socket_local_addr(state.inner()))
            .ok()
            .flatten(),
        ClassicResource::Listener(listener) => listener.with_value(|state| state.local_addr()).ok(),
        ClassicResource::Datagram(socket) => socket
            .with_value(|state| state.inner().observed_local_endpoint())
            .ok()
            .flatten(),
    }
    .ok_or(Error::Driver("einval"))?;
    let (level, name) = match endpoint {
        Endpoint::Inet(address) if address.is_ipv4() => (libc::IPPROTO_IP, libc::IP_PKTOPTIONS),
        Endpoint::Inet(_) => (libc::IPPROTO_IPV6, libc::IPV6_2292PKTOPTIONS),
        Endpoint::Unix(_) => return Err(Error::Driver("einval")),
    };
    let align = std::mem::size_of::<usize>();
    let header = std::mem::size_of::<libc::cmsghdr>();
    let aligned = |size: usize| (size + align - 1) & !(align - 1);
    let capacity = 2 * (aligned(header) + aligned(4));
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| Error::Storage)?;
    bytes.resize(capacity, 0);
    let Some(Some(bytes)) =
        read_classic_raw(resource, level, name, bytes).map_err(|_| Error::Storage)?
    else {
        return Ok(None);
    };
    let mut output = Vec::new();
    output.try_reserve_exact(10).map_err(|_| Error::Storage)?;
    let mut cursor = bytes.as_slice();
    while cursor.len() >= header {
        let length =
            usize::from_ne_bytes(cursor[..align].try_into().expect("native cmsghdr length"));
        if length < aligned(header) || length > cursor.len() {
            return Err(Error::Driver("einval"));
        }
        let level_offset = std::mem::offset_of!(libc::cmsghdr, cmsg_level);
        let type_offset = std::mem::offset_of!(libc::cmsghdr, cmsg_type);
        let level = i32::from_ne_bytes(
            cursor[level_offset..level_offset + 4]
                .try_into()
                .expect("native cmsghdr level"),
        );
        let kind = i32::from_ne_bytes(
            cursor[type_offset..type_offset + 4]
                .try_into()
                .expect("native cmsghdr type"),
        );
        let id = match (level, kind) {
            (libc::IPPROTO_IP, libc::IP_TOS | libc::IP_RECVTOS) => Some(9),
            (libc::IPPROTO_IP, libc::IP_TTL | libc::IP_RECVTTL) => Some(46),
            (libc::IPPROTO_IPV6, libc::IPV6_TCLASS | libc::IPV6_RECVTCLASS) => Some(41),
            _ => None,
        };
        if let Some(id) = id {
            let payload = &cursor[aligned(header)..length];
            let value = match payload.len() {
                1 => u32::from(payload[0]),
                2 => u32::from(u16::from_ne_bytes(
                    payload.try_into().expect("native u16 cmsg"),
                )),
                4 => u32::from_ne_bytes(payload.try_into().expect("native u32 cmsg")),
                8 => u64::from_ne_bytes(payload.try_into().expect("native u64 cmsg")) as u32,
                _ => 0,
            };
            output.try_reserve(5).map_err(|_| Error::Storage)?;
            output.push(id);
            output.extend_from_slice(&value.to_be_bytes());
        }
        let next = aligned(length);
        if next >= cursor.len() {
            break;
        }
        cursor = &cursor[next..];
    }
    Ok(Some(output))
}

#[cfg(test)]
mod multicast_interface_wire_tests {
    use super::*;

    #[test]
    fn multicast_interface_control_encodes_value_and_family_before_following_option() {
        let mut ipv4 = vec![1];
        let address = Value::Tuple([127, 0, 0, 1].map(Value::Integer).into());
        append_classic_multicast_interface(&mut ipv4, &address).unwrap();
        ipv4.extend_from_slice(&[24, 0, 0, 0, 1]);
        assert_eq!(ipv4, [1, 11, 127, 0, 0, 1, 0, 0, 0, 1, 24, 0, 0, 0, 1]);
        let mut ipv6 = vec![1];
        append_classic_multicast_interface(&mut ipv6, &Value::Integer(0x0102_0304)).unwrap();
        assert_eq!(ipv6, [1, 11, 1, 2, 3, 4, 0, 0, 0, 2]);
    }

    #[test]
    fn multicast_interface_control_obeys_full_record_reply_bound_without_partial_append() {
        let value = Value::Integer(1);
        let mut exact = vec![0; 64 * 1024 - 9];
        append_classic_multicast_interface(&mut exact, &value).unwrap();
        assert_eq!(exact.len(), 64 * 1024);
        let mut over = vec![0; 64 * 1024 - 8];
        assert!(append_classic_multicast_interface(&mut over, &value).is_err());
        assert_eq!(over.len(), 64 * 1024 - 8);
        assert!(over.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn parse_named_accepts_otp_options() {
        for name in ["bind_to_device", "reuseport_lb", "exclusiveaddruse"] {
            let key = parse_named(Atom::known(name)).unwrap();
            assert!(
                matches!(key, Some(Key::Name(ref a)) if a.as_str() == name),
                "expected Key::Name for {name}"
            );
        }
        assert!(parse_named(Atom::known("unknown_foo")).unwrap().is_none());
    }

    #[test]
    fn getopts_pair_handles_reuseport_lb_and_exclusiveaddruse() {
        let soft = crate::resource::SoftOpts::default();
        let kernel = crate::resource::KernelOptSnapshot {
            recbuf: None,
            sndbuf: None,
            nodelay: None,
            keepalive: None,
            reuseaddr: None,
            linger: None,
            tos: None,
            priority: None,
            reuseport: Some(true),
            broadcast: None,
            dontroute: None,
            ttl: None,
            recvtos: None,
            recvttl: None,
            keepidle: None,
            keepintvl: None,
            keepcnt: None,
            only_v6: None,
            recvtclass: None,
            tclass: None,
            multicast_if: crate::resource::MulticastInterface::Unavailable,
            multicast_ttl: None,
            multicast_loop: None,
        };
        let state = GetoptState {
            active: ActiveMode::Passive,
            kernel: Some(&kernel),
            send_timeout_ms: None,
            send_timeout_close: false,
            exit_on_close: false,
            soft_opts: &soft,
            datagram: false,
            sctp: false,
        };

        #[cfg(not(windows))]
        {
            let outcome = getopts_pair("exclusiveaddruse", &state);
            assert!(
                matches!(outcome, GetoptOutcome::Value(Value::Atom(ref a)) if a.as_str() == "false")
            );

            let sctp_state = GetoptState {
                sctp: true,
                ..state
            };
            let outcome = getopts_pair("exclusiveaddruse", &sctp_state);
            assert!(matches!(outcome, GetoptOutcome::Omit));
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let outcome = getopts_pair("reuseport_lb", &state);
            assert!(
                matches!(outcome, GetoptOutcome::Value(Value::Atom(ref a)) if a.as_str() == "true")
            );
        }
    }
}
