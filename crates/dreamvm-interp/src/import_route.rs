//! Immutable MFA selection; argument-dependent admission stays in each body.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum InterceptId {
    ClassicBirth = 1,
    InitStop = 2,
    Hibernate = 3,
    Pdict = 4,
    Apply = 5,
    Code = 6,
    Init = 7,
    NetKernelChild = 8,
    NetKernel = 9,
    PrimLoader = 10,
    InetHost = 11,
    File = 12,
    OsMon = 13,
    Application = 14,
    Release = 15,
    Heart = 16,
    StandardError = 17,
    Runtime = 18,
    Port = 19,
    Send = 20,
    MonitorPort = 21,
    PortSignal = 22,
    DemonitorPort = 23,
    InetControl = 24,
    Persistent = 25,
    Unicode = 26,
    PersistentGet = 27,
}
impl InterceptId {
    fn decode(word: u64) -> Option<Self> {
        Some(match word {
            1 => Self::ClassicBirth,
            2 => Self::InitStop,
            3 => Self::Hibernate,
            4 => Self::Pdict,
            5 => Self::Apply,
            6 => Self::Code,
            7 => Self::Init,
            8 => Self::NetKernelChild,
            9 => Self::NetKernel,
            10 => Self::PrimLoader,
            11 => Self::InetHost,
            12 => Self::File,
            13 => Self::OsMon,
            14 => Self::Application,
            15 => Self::Release,
            16 => Self::Heart,
            17 => Self::StandardError,
            18 => Self::Runtime,
            19 => Self::Port,
            20 => Self::Send,
            21 => Self::MonitorPort,
            22 => Self::PortSignal,
            23 => Self::DemonitorPort,
            24 => Self::InetControl,
            25 => Self::Persistent,
            26 => Self::Unicode,
            27 => Self::PersistentGet,
            _ => return None,
        })
    }
}
// An immutable fact of the exact resolved process row. Canonical decoding
// retains its original intercept/provider route; only the packed consumer
// uses this hint before qualifying the original call and current operands.
pub(super) const SCOPED_RELATIONSHIP_CALL: u64 = 1 << 63;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ImportRoute {
    Unclassified,
    PureUser,
    Complex,
    Static(BifRef),
    Process(u32, Option<dreamvm_bif_erlang::SavedCallDispatch>),
    Intercept(InterceptId),
    Ets(u8),
}
impl ImportRoute {
    pub(super) fn encode(self) -> u64 {
        match self {
            Self::Unclassified => 0,
            Self::PureUser => 1,
            Self::Complex => 2,
            Self::Static(bif) => 3 | (u64::from(bif.index()) << 8),
            Self::Process(index, entry) => {
                use dreamvm_bif_erlang::SavedCallDispatch::*;
                let entry = match entry {
                    None => 0,
                    Some(Unclassified) => 1,
                    Some(Ordinary) => 2,
                    Some(Heavy) => 3,
                    Some(YieldInstruction) => 4,
                };
                4 | (u64::from(index) << 8) | (entry << 40)
            }
            Self::Intercept(id) => 5 | ((id as u64) << 8),
            Self::Ets(point_kind) => 6 | (u64::from(point_kind) << 8),
        }
    }
    pub(super) fn encode_scoped_relationship(self, index: u32) -> u64 {
        match self {
            Self::Process(original, _) => {
                assert_eq!(original, index, "the hint retains its exact process row");
                self.encode() | SCOPED_RELATIONSHIP_CALL
            }
            Self::Intercept(InterceptId::MonitorPort | InterceptId::DemonitorPort) => {
                self.encode() | SCOPED_RELATIONSHIP_CALL | (u64::from(index) << 16)
            }
            _ => self.encode(),
        }
    }

    pub(super) fn scoped_relationship_index(word: u64) -> Option<u32> {
        if word & SCOPED_RELATIONSHIP_CALL == 0 {
            return None;
        }
        let payload = word & !SCOPED_RELATIONSHIP_CALL;
        match payload & 255 {
            4 if payload >> 40 <= 4 => Some((payload >> 8) as u32),
            5 if payload >> 48 == 0
                && matches!(
                    InterceptId::decode((payload >> 8) & 255),
                    Some(InterceptId::MonitorPort | InterceptId::DemonitorPort)
                ) =>
            {
                Some((payload >> 16) as u32)
            }
            _ => None,
        }
    }

    pub(super) fn decode(word: u64) -> Self {
        let scoped_relationship = word & SCOPED_RELATIONSHIP_CALL != 0;
        if scoped_relationship && Self::scoped_relationship_index(word).is_none() {
            return Self::Complex;
        }
        let word = word & !SCOPED_RELATIONSHIP_CALL;
        match word & 255 {
            0 => Self::Unclassified,
            1 => Self::PureUser,
            3 => Self::Static(BifRef::new((word >> 8) as u32)),
            4 => {
                use dreamvm_bif_erlang::SavedCallDispatch::*;
                let entry = match word >> 40 {
                    1 => Some(Unclassified),
                    2 => Some(Ordinary),
                    3 => Some(Heavy),
                    4 => Some(YieldInstruction),
                    _ => None,
                };
                Self::Process((word >> 8) as u32, entry)
            }
            5 => InterceptId::decode(if scoped_relationship {
                (word >> 8) & 255
            } else {
                word >> 8
            })
            .map_or(Self::Complex, Self::Intercept),
            6 => Self::Ets((word >> 8) as u8),
            _ => Self::Complex,
        }
    }
}
impl Dispatcher<'_, '_, '_> {
    pub(super) fn resolve_intercept_id(
        module: &str,
        function: &str,
        arity: u32,
    ) -> Option<InterceptId> {
        use InterceptId::*;
        Some(match module {
            "erlang" => match (function, arity) {
                ("hibernate", 0 | 3) => Hibernate,
                _ if Self::is_pdict_intercept(function, arity) => Pdict,
                ("apply", 2 | 3) => Apply,
                ("delete_module", 1) => Code,
                _ if runtime_bif_may_intercept(module, function, arity) => Runtime,
                ("ports", 0) | ("port_get_data", 1) | ("port_set_data", 2) => Port,
                ("send", 2 | 3) | ("!", 2) => Send,
                ("monitor", 2) => MonitorPort,
                ("link", 1 | 2) | ("unlink", 1) | ("exit", 2) | ("exit_signal", 2) => PortSignal,
                ("demonitor", 1 | 2) => DemonitorPort,
                _ => return None,
            },
            "erts_internal" => match (function, arity) {
                _ if runtime_bif_may_intercept(module, function, arity) => Runtime,
                ("ports", 0)
                | ("open_port", 2)
                | ("port_command", 3)
                | ("port_control", 3)
                | ("port_close", 1)
                | ("port_connect", 2)
                | ("port_info", 1 | 2)
                | ("port_get_data", 1)
                | ("port_set_data", 2) => Port,
                _ => return None,
            },
            "code" | "code_server" | "erts_code_purger" => Code,
            "init" => Init,
            "dreamvm_user_io" => match (function, arity) {
                ("request_stop", 2) | ("request_reboot", 0) => InitStop,
                _ => Init,
            },
            "gen_server" if (function, arity) == ("start_link", 4) => NetKernelChild,
            "net_kernel" => NetKernel,
            "erl_prim_loader" => PrimLoader,
            "inet_gethost_native" => InetHost,
            "file" | "prim_file" => File,
            "os_mon" => OsMon,
            "application_controller" => Application,
            "release_handler" => Release,
            "heart" => Heart,
            "standard_error" => StandardError,
            "gen_tcp" | "gen_udp" | "gen_sctp" | "inet_tcp" | "inet6_tcp" | "local_tcp"
            | "inet_udp" => {
                if Self::is_direct_classic_birth_target(module, function, arity) {
                    ClassicBirth
                } else if matches!(module, "gen_tcp" | "gen_udp" | "gen_sctp")
                    && (function, arity) == ("controlling_process", 2)
                {
                    InetControl
                } else {
                    return None;
                }
            }
            "persistent_term" => {
                if function == "get" && matches!(arity, 1 | 2) {
                    PersistentGet
                } else {
                    Persistent
                }
            }
            "unicode"
                if arity == 2
                    && matches!(function, "characters_to_binary" | "characters_to_list") =>
            {
                Unicode
            }
            "dreamvm_on_load_coordinator" | "records"
                if runtime_bif_may_intercept(module, function, arity) =>
            {
                Runtime
            }
            _ => return None,
        })
    }

    pub(super) fn intercept_id_for_site(
        &self,
        module: &str,
        function: &str,
        arity: u32,
        site: DispatchSite,
    ) -> Option<InterceptId> {
        let source = self.cur_module.owner().activated_module();
        let import = if site.is_direct() {
            match source.module().instructions.get(self.process.ip) {
                Some(Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. })
                    if dest.arity == arity
                        && source.atom(dest.module)?.atom().as_str() == module
                        && source.atom(dest.function)?.atom().as_str() == function =>
                {
                    source.call_import(dest)
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(import) = import {
            match ImportRoute::decode(import.route()) {
                ImportRoute::Intercept(id) => return Some(id),
                ImportRoute::PureUser
                | ImportRoute::Ets(_)
                | ImportRoute::Static(_)
                | ImportRoute::Process(..) => {
                    return None;
                }
                ImportRoute::Unclassified | ImportRoute::Complex => {}
            }
        }
        Self::resolve_intercept_id(module, function, arity)
    }

    pub(super) fn dispatch_intercept_id(
        &mut self,
        id: InterceptId,
        module_name: &str,
        func_name: &str,
        arity: u32,
        site: DispatchSite,
    ) -> Option<MfaDispatchOutcome> {
        use InterceptId::*;
        use MfaDispatchOutcome::Handled;
        let is_tail = site.is_tail();
        let dest_arity = arity;
        let result = match id {
            Pdict => Some(self.dispatch_selected_pdict_intercept(func_name, arity, is_tail)),
            Apply => {
                if let Some(intercept) = native_entry_intercept_kind(module_name, func_name, arity)
                {
                    // Static apply exports are instructions. OTP also flattens a
                    // nested MFA apply/3 in beam_common.c::apply/fixed_apply. Other
                    // dynamic exports enter the real erlang wrapper, whose function
                    // ingress, code generation and error frames remain authoritative.
                    let instruction = site.is_direct()
                        || (intercept == NativeEntryInterceptKind::Apply3
                            && matches!(
                                site,
                                DispatchSite::Apply
                                    | DispatchSite::ApplyLast
                                    | DispatchSite::Apply3 { .. }
                            ));
                    if !instruction {
                        return Some(MfaDispatchOutcome::FallThrough);
                    }
                    let result = match intercept {
                        NativeEntryInterceptKind::Apply2 => {
                            self.try_intercept_apply2(module_name, func_name, arity, is_tail)
                        }
                        NativeEntryInterceptKind::Apply3 => {
                            self.try_intercept_apply3(module_name, func_name, arity, is_tail)
                        }
                        NativeEntryInterceptKind::Send => {
                            unreachable!("send retains its ordered intercept position")
                        }
                    };
                    return Some(Handled(result.expect(
                        "the native-entry intercept authority selects a claiming body",
                    )));
                }

                return None;
            }
            ClassicBirth => {
                self.try_intercept_direct_classic_birth(module_name, func_name, arity, is_tail)
            }
            InitStop => self.try_intercept_init_stop(module_name, func_name, arity, site),
            Hibernate => self.try_intercept_hibernate(module_name, func_name, arity),
            Code => self
                .try_intercept_code(module_name, func_name, dest_arity, arity, site)
                .or_else(|| {
                    self.try_intercept_runtime_bif(module_name, func_name, dest_arity, arity, site)
                }),
            Init => self.try_intercept_init(module_name, func_name, dest_arity, arity, is_tail),
            NetKernelChild => {
                self.try_intercept_net_kernel_child(module_name, func_name, arity, is_tail)
            }
            NetKernel => {
                self.try_intercept_net_kernel(module_name, func_name, dest_arity, arity, is_tail)
            }
            PrimLoader => self.try_intercept_erl_prim_loader(
                module_name,
                func_name,
                dest_arity,
                arity,
                is_tail,
            ),
            InetHost => self.try_intercept_inet_gethost_native(
                module_name,
                func_name,
                dest_arity,
                arity,
                is_tail,
            ),
            File => self
                .try_intercept_embedded_file(module_name, func_name, dest_arity, arity, is_tail)
                .or_else(|| {
                    self.try_intercept_file(module_name, func_name, dest_arity, arity, is_tail)
                }),
            OsMon => self.try_intercept_os_mon(module_name, func_name, dest_arity, arity, is_tail),
            Application => self.try_intercept_application_controller(
                module_name,
                func_name,
                dest_arity,
                arity,
                is_tail,
            ),
            Release => {
                self.try_intercept_release_handler_install(module_name, func_name, arity, is_tail)
            }
            Heart => self.try_intercept_heart(module_name, func_name, arity, is_tail),
            StandardError => self.try_intercept_standard_error(
                module_name,
                func_name,
                dest_arity,
                arity,
                is_tail,
            ),
            Runtime => {
                self.try_intercept_runtime_bif(module_name, func_name, dest_arity, arity, site)
            }
            Port => {
                self.try_intercept_port(module_name, func_name, dest_arity, arity, is_tail, site)
            }
            Send => {
                self.try_intercept_send(module_name, func_name, dest_arity, arity, is_tail, site)
            }
            MonitorPort => self.try_intercept_monitor_port(module_name, func_name, arity, is_tail),
            PortSignal => self.try_intercept_port_signal(module_name, func_name, arity, is_tail),
            DemonitorPort => {
                self.try_intercept_demonitor_port(module_name, func_name, arity, is_tail)
            }
            InetControl => {
                self.try_intercept_inet_controlling_process(module_name, func_name, arity, is_tail)
            }
            Persistent | PersistentGet => self.try_intercept_persistent_term(
                module_name,
                func_name,
                dest_arity,
                arity,
                is_tail,
            ),
            Unicode => {
                self.try_intercept_unicode_encoding_trap(module_name, func_name, arity, is_tail)
            }
        };
        result.map(Handled)
    }
}

#[cfg(test)]
mod scoped_relationship_route_tests {
    use super::*;

    #[test]
    fn malformed_scoped_hints_keep_the_ordinary_fallback() {
        let send = ImportRoute::Intercept(InterceptId::Send);
        assert!(ImportRoute::decode(send.encode()) == send);
        for malformed in [
            send.encode() | SCOPED_RELATIONSHIP_CALL,
            send.encode() | SCOPED_RELATIONSHIP_CALL | (3 << 16),
            ImportRoute::Intercept(InterceptId::MonitorPort).encode_scoped_relationship(7)
                | (1 << 55),
            ImportRoute::Process(7, None).encode_scoped_relationship(7) | (5 << 40),
            SCOPED_RELATIONSHIP_CALL,
        ] {
            assert_eq!(ImportRoute::scoped_relationship_index(malformed), None);
            assert!(ImportRoute::decode(malformed) == ImportRoute::Complex);
        }
    }

    #[test]
    fn scoped_hint_preserves_original_process_and_port_intercept_routes() {
        use dreamvm_bif_erlang::SavedCallDispatch::*;
        for entry in [
            None,
            Some(Unclassified),
            Some(Ordinary),
            Some(Heavy),
            Some(YieldInstruction),
        ] {
            for index in [0, 1, u32::MAX] {
                let route = ImportRoute::Process(index, entry);
                let encoded = route.encode_scoped_relationship(index);
                assert!(ImportRoute::decode(encoded) == route);
                assert_eq!(ImportRoute::scoped_relationship_index(encoded), Some(index));
            }
        }
        for id in [InterceptId::MonitorPort, InterceptId::DemonitorPort] {
            let route = ImportRoute::Intercept(id);
            for index in [0, 1, u32::MAX] {
                let encoded = route.encode_scoped_relationship(index);
                assert!(ImportRoute::decode(encoded) == route);
                assert_eq!(ImportRoute::scoped_relationship_index(encoded), Some(index));
            }
        }
    }
}
