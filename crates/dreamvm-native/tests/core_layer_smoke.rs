//! Single-crate consumer smoke test for the lower `embed::core` and
//! `process::core` layers across both `--no-default-features --features
//! native-processes` and default `beam` modes.

#![forbid(unsafe_code)]

use std::time::Duration;

use dreamvm_native::codec::{Decode, Encode};
use dreamvm_native::embed::ShutdownOutcome;
use dreamvm_native::embed::core::{CoreVm, CoreVmConfig};
use dreamvm_native::process::CoreDest;
use dreamvm_native::process::core::{
    CoreAsyncCtx, CoreCallReply, CoreProcessSpec, CoreServiceCtx, CoreTypedService, GenCallFrom,
};

#[derive(Encode, Decode, Debug, PartialEq, Eq)]
struct FacadePing {
    seq: i64,
    label: String,
}

#[derive(Encode, Decode, Debug, PartialEq, Eq)]
struct FacadePong {
    doubled: i64,
    echoed: String,
}

struct FacadeEchoService;

impl CoreTypedService for FacadeEchoService {
    type CallReq = FacadePing;
    type CallReply = FacadePong;
    type CastMsg = ();

    fn handle_call(
        &mut self,
        _from: GenCallFrom,
        req: Self::CallReq,
        _ctx: &mut CoreServiceCtx<'_>,
    ) -> CoreCallReply<Self::CallReply> {
        CoreCallReply::Reply(FacadePong {
            doubled: req.seq * 2,
            echoed: req.label,
        })
    }
}

#[test]
fn core_layer_derive_codec_and_homes_work_in_all_feature_modes() {
    let vm = CoreVm::start(
        CoreVmConfig::new()
            .node_name("facade_smoke@localhost")
            .schedulers(2)
            .drain_timeout(Duration::from_millis(500)),
    )
    .expect("start CoreVm through dreamvm-native");
    let node = vm.node().clone();

    let svc = node
        .spawn_service(FacadeEchoService, Some("facade_echo"))
        .expect("spawn FacadeEchoService");

    let (tx, rx) = std::sync::mpsc::channel();
    let _client = node
        .spawn_process(CoreProcessSpec::async_fn(
            move |ctx: CoreAsyncCtx| async move {
                let reply: FacadePong = ctx
                    .call(
                        CoreDest::Named("facade_echo".to_owned()),
                        &FacadePing {
                            seq: 21,
                            label: "via_dreamvm_native".to_owned(),
                        },
                        Duration::from_millis(300),
                    )
                    .await
                    .expect("call FacadeEchoService");
                let _ = tx.send(reply);
            },
        ))
        .expect("spawn async client");

    let got = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("client reply");
    assert_eq!(
        got,
        FacadePong {
            doubled: 42,
            echoed: "via_dreamvm_native".to_owned(),
        }
    );

    let _ = svc.exit("kill");
    assert_eq!(vm.stop(), ShutdownOutcome::Drained);
}
