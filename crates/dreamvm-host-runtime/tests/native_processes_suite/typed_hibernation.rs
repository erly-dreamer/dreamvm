//! Typed services compact their state while idle and resume before the next message.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    HandleCall, HibernateAfter, NoMessage, ServiceContext, ServiceSpec, ShutdownOutcome,
    TypedCallReply, TypedGenServer, TypedHibernate, Vm, VmConfig, atom,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnDecoder,
};
use erly_symbols::Atom;

static HIBERNATIONS: AtomicUsize = AtomicUsize::new(0);
static RESUMES: AtomicUsize = AtomicUsize::new(0);

/// `count` replies with the count; `nap` replies, then hibernates at once.
enum Ask {
    Count,
    Nap,
}

impl BeamEncode for Ask {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom(match self {
            Self::Count => "count",
            Self::Nap => "nap",
        })
        .encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Ask {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        match Atom::decode_beam(dec, word)?.as_str() {
            "count" => Ok(Self::Count),
            "nap" => Ok(Self::Nap),
            _ => Err(CoreDecodeError::WrongType {
                expected: "count | nap",
                actual: "atom",
            }),
        }
    }
}

impl Request for Ask {
    type Reply = i64;
}

struct Sleeper {
    count: i64,
}

impl TypedGenServer for Sleeper {
    type Calls = Ask;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ask> for Sleeper {
    fn handle_call(&mut self, ask: Ask, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        self.count += 1;
        match ask {
            Ask::Count => TypedCallReply::Reply(self.count),
            Ask::Nap => TypedCallReply::ReplyHibernate(self.count),
        }
    }
}

impl TypedHibernate for Sleeper {
    type Dormant = i64;

    fn hibernate(self) -> i64 {
        HIBERNATIONS.fetch_add(1, Ordering::SeqCst);
        self.count
    }

    fn resume(count: i64) -> Result<Self, OwnedTerm> {
        RESUMES.fetch_add(1, Ordering::SeqCst);
        Ok(Self { count })
    }
}

fn wait_for(counter: &AtomicUsize, at_least: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while counter.load(Ordering::SeqCst) < at_least {
        assert!(Instant::now() < deadline, "service hibernates");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn typed_service_hibernates_when_idle_or_asked_and_resumes_on_demand() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    node.spawn_service_blocking(
        ServiceSpec::builder(|| Sleeper { count: 0 })
            .hibernate(HibernateAfter::After(Duration::from_millis(10)))
            .build()
            .named("sleeper"),
    )
    .expect("hibernating typed service starts");

    // Idle past the deadline: the service hibernates, and a call resumes it.
    wait_for(&HIBERNATIONS, 1);
    let count = node
        .call_blocking("sleeper", Ask::Count, Duration::from_secs(5))
        .expect("a hibernated service answers");
    assert_eq!(count, 1);
    assert_eq!(RESUMES.load(Ordering::SeqCst), 1);

    // ReplyHibernate hibernates right after the reply.
    let before = HIBERNATIONS.load(Ordering::SeqCst);
    let count = node
        .call_blocking("sleeper", Ask::Nap, Duration::from_secs(5))
        .expect("nap replies");
    assert_eq!(count, 2);
    wait_for(&HIBERNATIONS, before + 1);
    let count = node
        .call_blocking("sleeper", Ask::Count, Duration::from_secs(5))
        .expect("the napping service resumes");
    assert_eq!(count, 3);

    // An idle check that elapses while the service is already dormant leaves
    // the hibernated state in place.
    let count = node
        .call_blocking("sleeper", Ask::Nap, Duration::from_secs(5))
        .expect("nap replies");
    assert_eq!(count, 4);
    std::thread::sleep(Duration::from_millis(200));
    let count = node
        .call_blocking("sleeper", Ask::Count, Duration::from_secs(5))
        .expect("the service resumes after a later idle check");
    assert_eq!(count, 5);

    let sleeper = node.whereis("sleeper").expect("registered");
    assert!(sleeper.exit("shutdown"));
    drop(sleeper);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
