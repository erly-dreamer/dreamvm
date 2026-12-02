//! Probe: `megaco`'s message codec encodes byte-identically on DREAM vs C BEAM
//! (the pinned OTP) across all three production encoders -- pretty text, compact
//! text, and BER/ASN.1 -- end-to-end through the real megaco encoder `.beam`s.
//!
//! ## What this proves
//!
//! megaco (the H.248 / MEGACO media-gateway-control stack) serialises every
//! outbound message through an `EncodingMod:encode_message/2` callback. The
//! three production encoders exercise three very different code paths from one
//! shared message record tree:
//!
//! - `megaco_pretty_text_encoder` -- the human-readable text grammar
//!   (whitespace + token layout).
//! - `megaco_compact_text_encoder` -- the minimal text grammar.
//! - `megaco_ber_encoder` -- the ASN.1 BER binary encoding (leans on the asn1
//!   runtime through the generated `megaco_ber_media_gateway_control_v1`
//!   codec).
//!
//! The probe builds one `#'MegacoMessage'{}` -- the canonical
//! ServiceChange(restart, "901 - Cold Boot") "cold boot" transaction a media
//! gateway sends on startup -- and runs each encoder *on DREAM*, asserting the
//! bytes are byte-for-byte equal to the pinned OTP. Each `run/1` also decodes its
//! own output back through the matching decoder and asserts the decode
//! reproduces the original message record (a `=` match in the driver that
//! crashes on mismatch), so the decode path is covered too.
//!
//! This is the strongest megaco-codec check: the text encoders cover the
//! grammar emitters, the BER encoder covers the asn1-over-H.248 binary path,
//! and the embedded round-trips cover the text + BER decoders.
//!
//! ## OTP source (pinned OTP)
//!
//! - `lib/megaco/src/text/megaco_pretty_text_encoder.erl`,
//!   `megaco_compact_text_encoder.erl`,
//!   `lib/megaco/src/binary/megaco_ber_encoder.erl` -- the `encode_message/2`
//!   / `decode_message/2` callbacks.
//! - `lib/megaco/include/megaco_message_v1.hrl`,
//!   `lib/megaco/include/megaco.hrl` -- the message record + macro
//!   definitions (pulled via `-include_lib`).
//!
//! ## OTP reference (how the expected hex was generated)
//!
//! `mise exec -- escript` over the identical driver, printing
//! `[io_lib:format("~2.16.0b",[B]) || <<B>> <= Bin]`.

#![cfg(feature = "beam-std")]

mod codec_diff_harness;
mod support;
use codec_diff_harness::{Probe, run_probe_hex};

const DRIVER_SRC: &str = r#"-module(megaco_codec_probe).
-export([run/1]).
-include_lib("megaco/include/megaco.hrl").
-include_lib("megaco/include/megaco_message_v1.hrl").

%% The canonical cold-boot ServiceChange transaction (one MegacoMessage).
message() ->
    SCP = #'ServiceChangeParm'{serviceChangeMethod = restart,
                               serviceChangeReason = ["901 - Cold Boot"]},
    SCR = #'ServiceChangeRequest'{
             terminationID = [#megaco_term_id{contains_wildcards=false,
                                              id=["root"]}],
             serviceChangeParms = SCP},
    CmdReq = #'CommandRequest'{command = {serviceChangeReq, SCR}},
    ActReq = #'ActionRequest'{contextId = ?megaco_null_context_id,
                              commandRequests = [CmdReq]},
    TR = #'TransactionRequest'{transactionId = 9998, actions = [ActReq]},
    Body = {transactions, [{transactionRequest, TR}]},
    Msg = #'Message'{version = 1, mId = {deviceName, "dream_mg"},
                     messageBody = Body},
    #'MegacoMessage'{mess = Msg}.

encode(Mod, MM) ->
    {ok, Enc} = Mod:encode_message([], MM),
    Bin = iolist_to_binary(Enc),
    {ok, MM} = Mod:decode_message([], Bin),
    Bin.

run(pretty)  -> encode(megaco_pretty_text_encoder, message());
run(compact) -> encode(megaco_compact_text_encoder, message());
run(ber)     -> encode(megaco_ber_encoder, message()).
"#;

// OTP 29.0.5 reference bytes (lowercase hex). Generated with the identical
// driver under `mise exec -- escript` (see module docstring).
const REFERENCE: &[(&str, &str)] = &[
    (
        "pretty",
        "4d454741434f2f3120647265616d5f6d670a5472616e73616374696f6e203d2039393938207b0a09436f6e74657874203d202d207b0a0909536572766963654368616e6765203d20726f6f74207b0a0909095365727669636573207b0a090909094d6574686f64203d20526573746172742c0a09090909526561736f6e203d2022393031202d20436f6c6420426f6f74220a0909097d0a09097d0a097d0a7d",
    ),
    (
        "compact",
        "212f3120647265616d5f6d670a543d393939387b433d2d7b53433d726f6f747b53567b4d543d52532c52453d22393031202d20436f6c6420426f6f74227d7d7d7d",
    ),
    (
        "ber",
        "3052a150800101a10a8308647265616d5f6d67a23fa13da03b8002270ea1353033800100a32e302ca02aa728a00e300ca0008108ffffffffffffffffa116800103a411040f393031202d20436f6c6420426f6f74",
    ),
];

/// The canonical megaco ServiceChange "cold boot" message encodes
/// byte-identically to the pinned OTP through the pretty-text, compact-text, and
/// BER encoders running on DREAM (and decodes back to the same record).
#[test]
fn megaco_servicechange_encodes_byte_identical_to_otp() {
    run_probe_hex(Probe {
        tag: "megaco-codec",
        module: "megaco_codec_probe",
        driver_src: DRIVER_SRC,
        codec_app_prefix: "megaco-",
        // -include_lib("megaco/include/...") resolves against the OTP lib root.
        include_lib_root: true,
        reference: REFERENCE,
        diverge_label: "megaco message codec",
    });
}
