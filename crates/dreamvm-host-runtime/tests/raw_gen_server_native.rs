//! Raw gen_servers run in a Rust-only VM: calls, hibernation, and a typed
//! refusal for BEAM imports, which need the BEAM engine.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::raw_gen_server::{
    Action, Call, CallReply, Context, EtfTerm, GenServer, Hibernate,
};
use dreamvm_host_runtime::{HibernateAfter, ServiceSpec, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TermSink, TurnDecoder,
};
use dreamvm_nif::imports::ImportError;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(5);

#[dreamvm_nif::beam_module("native_rules")]
mod native_rules {
    /// A same-pid import a Rust-only VM cannot run.
    #[import(process)]
    pub fn check() -> Atom;
}

/// A request that is just an atom; the raw service replies with an atom.
struct Ask(&'static str);

impl BeamEncode for Ask {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom(self.0).encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Ask {
    fn decode_beam<'turn>(
        _dec: &TurnDecoder<'a, 'turn>,
        _word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        Err(CoreDecodeError::WrongType {
            expected: "an outgoing request",
            actual: "term",
        })
    }
}

impl Request for Ask {
    type Reply = Atom;
}

static RESUMES: AtomicUsize = AtomicUsize::new(0);

struct Napper;

impl GenServer for Napper {
    type State = u32;

    fn init(_args: EtfTerm) -> Result<u32, EtfTerm> {
        Ok(0)
    }

    fn handle_call(state: u32, call: Call, context: &mut Context<'_>) -> CallReply<u32> {
        let reply = |name: &str| EtfTerm::Atom(Atom::known(name));
        match &call.request {
            EtfTerm::Atom(a) if a.as_str() == "ping" => call.reply(reply("pong"), state),
            EtfTerm::Atom(a) if a.as_str() == "nap" => call.reply_hibernate(reply("zzz"), state),
            EtfTerm::Atom(a) if a.as_str() == "import" => {
                let answer = match native_rules::check_prepare(context) {
                    Err(ImportError::Unavailable) => "unavailable",
                    Err(_) => "other_error",
                    Ok(_) => "prepared",
                };
                call.reply(reply(answer), state)
            }
            _ => call.reply(reply("unknown"), state),
        }
    }

    fn handle_cast(state: u32, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u32> {
        Action::Continue { state }
    }

    fn handle_info(state: u32, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u32> {
        Action::Continue { state }
    }
}

impl Hibernate for Napper {
    type Dormant = u32;

    fn hibernate(state: u32) -> u32 {
        state
    }

    fn resume(dormant: u32) -> Result<u32, EtfTerm> {
        RESUMES.fetch_add(1, Ordering::SeqCst);
        Ok(dormant)
    }
}

#[test]
fn a_raw_gen_server_runs_hibernates_and_refuses_beam_imports_without_beam() {
    let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("Rust-only VM boots");
    let node = vm.node();
    let service = node
        .spawn_service_blocking(ServiceSpec::hibernating_gen_server::<Napper>(
            EtfTerm::Nil,
            HibernateAfter::Never,
        ))
        .expect("raw service starts");
    let ask = |what| service.call_blocking(Ask(what), TIMEOUT).expect("call");
    assert_eq!(ask("ping"), atom("pong"));
    assert_eq!(ask("nap"), atom("zzz"));
    assert_eq!(ask("ping"), atom("pong"));
    assert_eq!(
        RESUMES.load(Ordering::SeqCst),
        1,
        "the nap's state came back"
    );
    assert_eq!(ask("import"), atom("unavailable"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
