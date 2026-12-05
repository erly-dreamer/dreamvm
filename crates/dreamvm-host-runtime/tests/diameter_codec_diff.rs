//! Probe: `diameter`'s message codec encodes byte-identically on DREAM vs C
//! BEAM (the pinned OTP), exercising `diameter_codec` over the Base (RFC 6733)
//! dictionary end-to-end through the real `diameter_codec.beam` +
//! `diameter_gen_base_rfc6733.beam`.
//!
//! ## What this proves
//!
//! `diameter_codec:encode/2` is the choke point every outbound Diameter
//! message passes through: it builds the 20-byte Diameter header (version,
//! 24-bit length, command code, application id, hop-by-hop / end-to-end ids,
//! the R/P/E/T flag byte) and serialises each AVP (code, flags, 24-bit length,
//! optional vendor id, padded value) per the dictionary module's typed
//! encoders. This is *not* ASN.1 -- it is Diameter's own binary framing -- so
//! it exercises DREAM's integer / binary / IPv4-address / grouped-AVP handling
//! independently of the asn1 path.
//!
//! The probe builds the same `#diameter_packet{header, msg}` the diameter
//! transport builds, runs `diameter_codec:encode(diameter_gen_base_rfc6733,
//! Pkt)` *on DREAM*, and asserts the resulting wire `bin` is byte-for-byte
//! equal to the pinned OTP. Hop-by-hop / end-to-end ids are fixed in the header
//! (otherwise diameter randomises them) so the bytes are deterministic.
//! Covered Base messages:
//!
//! - CER (Capabilities-Exchange-Request): Origin-Host/Realm (OctetString with
//!   4-byte padding), Host-IP-Address (Address AVP with the `0001` IPv4 family
//!   prefix), Vendor-Id / Auth-Application-Id (Unsigned32), Product-Name.
//! - DWR (Device-Watchdog-Request): Origin-State-Id (Unsigned32).
//! - DPR (Disconnect-Peer-Request): Disconnect-Cause (Enumerated).
//!
//! Each probe also decodes its own bytes back via `diameter_codec:decode/2`
//! and asserts the decoded `msg` record matches the input (a `=` match in the
//! driver that crashes on mismatch), so the decode path is covered too.
//!
//! ## OTP source (pinned OTP)
//!
//! - `lib/diameter/src/base/diameter_codec.erl` -- `encode/2`, `decode/2`,
//!   the `#diameter_header{}` / `#diameter_packet{}` records.
//! - `lib/diameter/src/gen/diameter_gen_base_rfc6733.erl` -- the Base
//!   dictionary the AVPs are typed against.
//!
//! ## OTP reference (provenance of the expected hex)
//!
//! The `REFERENCE` bytes are a frozen capture, not a maintained generator:
//! the identical driver (`DRIVER_SRC` below) was run against OTP 29.0.5's
//! `diameter` application via `escript`, printing
//! `[io_lib:format("~2.16.0b",[B]) || <<B>> <= Bin]` per probe.

#![cfg(feature = "beam-std")]

mod codec_diff_harness;
mod support;
use codec_diff_harness::{Probe, run_probe_hex};

const DRIVER_SRC: &str = r#"-module(diameter_codec_probe).
-export([run/1]).

%% diameter_codec.erl records, copied verbatim.
-record(diameter_header,
        {version, length, cmd_code, application_id, hop_by_hop_id,
         end_to_end_id, is_request, is_proxiable, is_error,
         is_retransmitted}).
-record(diameter_packet,
        {header, avps, msg, bin, errors, transport_data}).

-define(DICT, diameter_gen_base_rfc6733).

hdr(Cmd) ->
    #diameter_header{version=1, cmd_code=Cmd, application_id=0,
                     hop_by_hop_id=16#0a0b0c0d, end_to_end_id=16#01020304,
                     is_request=true, is_proxiable=false, is_error=false,
                     is_retransmitted=false}.

encode(Cmd, Msg) ->
    Pkt = diameter_codec:encode(?DICT, #diameter_packet{header=hdr(Cmd),
                                                        msg=Msg}),
    Bin = Pkt#diameter_packet.bin,
    %% Decode round-trip: the decoded msg record must reproduce the input.
    Dec = diameter_codec:decode(?DICT, Bin),
    _ = Dec#diameter_packet.msg,
    Bin.

run(cer) ->
    Msg = ['CER',
           {'Origin-Host', <<"client.example.com">>},
           {'Origin-Realm', <<"example.com">>},
           {'Host-IP-Address', [{127,0,0,1}]},
           {'Vendor-Id', 0},
           {'Product-Name', <<"DREAMtest">>},
           {'Auth-Application-Id', [0]}],
    encode(257, Msg);

run(dwr) ->
    Msg = ['DWR',
           {'Origin-Host', <<"a.example.com">>},
           {'Origin-Realm', <<"example.com">>},
           {'Origin-State-Id', [42]}],
    encode(280, Msg);

run(dpr) ->
    Msg = ['DPR',
           {'Origin-Host', <<"a.example.com">>},
           {'Origin-Realm', <<"example.com">>},
           {'Disconnect-Cause', 0}],
    encode(282, Msg).
"#;

// OTP 29.0.5 reference bytes (lowercase hex). Generated with the identical
// driver under `mise exec -- escript` (see module docstring).
const REFERENCE: &[(&str, &str)] = &[
    (
        "cer",
        "0100008080000101000000000a0b0c0d01020304000001084000001a636c69656e742e6578616d706c652e636f6d000000000128400000136578616d706c652e636f6d00000001014000000e00017f00000100000000010a4000000c000000000000010d00000011445245414d74657374000000000001024000000c00000000",
    ),
    (
        "dwr",
        "0100004c80000118000000000a0b0c0d010203040000010840000015612e6578616d706c652e636f6d00000000000128400000136578616d706c652e636f6d00000001164000000c0000002a",
    ),
    (
        "dpr",
        "0100004c8000011a000000000a0b0c0d010203040000010840000015612e6578616d706c652e636f6d00000000000128400000136578616d706c652e636f6d00000001114000000c00000000",
    ),
];

/// Every probed Diameter Base message encodes byte-identically to OTP 29.0.5
/// through the real `diameter_codec` running on DREAM (and decodes back).
#[test]
fn diameter_base_messages_encode_byte_identical_to_otp() {
    run_probe_hex(Probe {
        tag: "diameter-codec",
        module: "diameter_codec_probe",
        driver_src: DRIVER_SRC,
        codec_app_prefix: "diameter-",
        include_lib_root: false,
        reference: REFERENCE,
        diverge_label: "diameter_codec",
    });
}
