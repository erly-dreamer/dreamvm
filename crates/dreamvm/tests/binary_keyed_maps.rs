//! Facade integration tests for `#[term(keys = "binary")]` structs/enums and
//! `MapView::get_binary` / `MapView::get_str` inside a running VM through `dreamvm`.

#![cfg(all(feature = "actors", feature = "beam-core"))]
#![forbid(unsafe_code)]

use std::time::Duration;

use dreamvm::bif::{BifEnv, BifErr, BifRet, BifVal, TermView, bif};
use dreamvm::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
#[term(keys = "binary")]
struct BinConfig {
    host: String,
    port: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
#[term(keys = "binary")]
enum BinEvent {
    Message {
        body: String,
        seq: u64,
    },
    #[term(keys = "atom")]
    Ping {
        id: u64,
    },
}

fn inspect_config_impl<'call>(
    env: &mut BifEnv<'_, 'call, '_>,
    term: BifVal<'call>,
) -> Result<BifVal<'call>, BifErr> {
    let TermView::Map(view) = env.view(term) else {
        return Err(BifErr::BadMap);
    };
    let host = view.get_binary(b"host").ok_or(BifErr::BadArg)?;
    let port = view.get_str("port").ok_or(BifErr::BadArg)?;
    if view.get_str("missing").is_some() {
        return Err(BifErr::BadArg);
    }
    env.ctx.try_tuple(&[host, port])
}

#[bif(module = "binary_keyed_maps_bif", arity = 1)]
fn inspect_config<'ctx, 'call, 'vm>(
    env: &mut BifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match inspect_config_impl(env, args[0]) {
        Ok(term) => BifRet::ok(term),
        Err(err) => BifRet::err(err),
    }
}

#[bif(module = "binary_keyed_maps_bif", typed)]
fn echo_event(ev: BinEvent) -> BinEvent {
    ev
}

#[test]
fn facade_binary_keyed_struct_and_map_view_in_running_vm() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start VM");
    let node = vm.node();

    let cfg = BinConfig {
        host: "localhost".into(),
        port: 8080,
    };
    let encoded = OwnedTerm::encode(&cfg).expect("encode BinConfig");
    assert_eq!(
        encoded.decode::<BinConfig>().expect("decode BinConfig"),
        cfg
    );

    let (host, port): (String, u64) = node
        .eval_blocking(
            "binary_keyed_maps_bif",
            "inspect_config",
            &[encoded],
            TIMEOUT,
        )
        .expect("call inspect_config BIF");
    assert_eq!(host, "localhost");
    assert_eq!(port, 8080);

    let _ = vm.stop_blocking();
}

#[test]
fn facade_binary_keyed_enum_with_atom_override_in_running_vm() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start VM");
    let node = vm.node();

    for ev in [
        BinEvent::Message {
            body: "hello".into(),
            seq: 7,
        },
        BinEvent::Ping { id: 99 },
    ] {
        let encoded = OwnedTerm::encode(&ev).expect("encode BinEvent");
        let decoded: BinEvent = node
            .eval_blocking("binary_keyed_maps_bif", "echo_event", &[encoded], TIMEOUT)
            .expect("call echo_event typed BIF");
        assert_eq!(decoded, ev);
    }

    let _ = vm.stop_blocking();
}
