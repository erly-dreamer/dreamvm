//! Probe: `snmp`'s SNMP message + PDU codec round-trips byte-identically on
//! DREAM vs C BEAM (the pinned OTP), exercising `snmp_pdus` (BER over the SNMP
//! protocol grammar) end-to-end through the real `snmp_pdus.beam`.
//!
//! ## What this proves
//!
//! `snmp_pdus` is the wire codec at the bottom of both the SNMP agent and the
//! SNMP manager: every inbound/outbound SNMP message funnels through
//! `snmp_pdus:enc_message/1` / `dec_message/1` (and the v3 scoped-PDU + USM
//! security-parameter encoders). It is hand-rolled BER (`snmp_pdus.erl`), so
//! it does not lean on the asn1 compiler; instead it exercises DREAM's integer
//! / octet-string / OID / tagged-SEQUENCE term handling under the SNMP
//! application-specific tags (`Counter32 = 0x41`, `TimeTicks = 0x43`, ...).
//!
//! The probe builds the same `#message{}` / `#pdu{}` / `#scopedPdu{}` /
//! `#usmSecurityParameters{}` records the SNMP stack builds, runs the encoder
//! *on DREAM* through the real `snmp_pdus.beam`, and asserts the bytes are
//! byte-for-byte equal to the pinned OTP. Covered:
//!
//! - v1 `get-request` message (community framing).
//! - v2c `get-bulk-request` message (the bulk-specific non-repeaters /
//!   max-repetitions integer fields).
//! - v2c `snmpv2-trap` carrying typed varbinds: `TimeTicks`,
//!   `OBJECT IDENTIFIER`, a large `Counter32` (4_000_000_000, exercising the
//!   unsigned 32-bit edge), and an `OCTET STRING`.
//! - v3 scoped PDU (`enc_scoped_pdu/1`) with a contextEngineID + contextName.
//! - v3 USM security parameters (`enc_usm_security_parameters/1`).
//!
//! Each probe also round-trips through the matching decoder and asserts the
//! decode reproduces the original record (`=:=` in the driver), so the decode
//! path is covered too.
//!
//! ## OTP source (pinned OTP)
//!
//! - `lib/snmp/src/misc/snmp_pdus.erl` -- `enc_message/1`, `dec_message/1`,
//!   `enc_scoped_pdu/1`, `dec_scoped_pdu_data/1`,
//!   `enc_usm_security_parameters/1`, `dec_usm_security_parameters/1`.
//! - `lib/snmp/include/snmp_types.hrl` -- the record definitions (copied
//!   verbatim into the driver below so DREAM and OTP share one definition).
//!
//! ## OTP reference (how the expected hex was generated)
//!
//! `mise exec -- escript` over the identical driver records, printing
//! `[io_lib:format("~2.16.0b",[B]) || <<B>> <= Bin]`.

#![cfg(feature = "beam-std")]

mod codec_diff_harness;
mod support;
use codec_diff_harness::{Probe, run_probe_hex};

// ---------------------------------------------------------------------------
// The driver. `run(Sel)` builds the record for `Sel`, encodes it through the
// real snmp_pdus codec, round-trips it through the decoder (a `=:=` match that
// crashes on mismatch -- so a green run also proves decode), and returns the
// encoded bytes as a flat binary.
// ---------------------------------------------------------------------------
const DRIVER_SRC: &str = r#"-module(snmp_codec_probe).
-export([run/1]).

%% snmp_types.hrl (v3 message form), copied verbatim.
-record(message, {version, vsn_hdr, data}).
-record(pdu, {type, request_id, error_status, error_index, varbinds}).
-record(varbind, {oid, variabletype, value, org_index}).
-record(scopedPdu, {contextEngineID, contextName, data}).
-record(usmSecurityParameters,
        {msgAuthoritativeEngineID, msgAuthoritativeEngineBoots,
         msgAuthoritativeEngineTime, msgUserName,
         msgAuthenticationParameters, msgPrivacyParameters}).

%% snmp_pdus encoders return a byte LIST and the decoders consume a byte LIST
%% (`dec_message([48|_])`); keep the list for decode, return a binary for the
%% byte-level hex compare.
run(v1_get) ->
    VB = #varbind{oid=[1,3,6,1,2,1,1,1,0], variabletype='NULL',
                  value='NULL', org_index=1},
    Pdu = #pdu{type='get-request', request_id=1234, error_status=noError,
               error_index=0, varbinds=[VB]},
    Msg = #message{version='version-1', vsn_hdr="public", data=Pdu},
    Enc = snmp_pdus:enc_message(Msg),
    Msg = snmp_pdus:dec_message(Enc),
    list_to_binary(Enc);

run(v2c_bulk) ->
    VB = #varbind{oid=[1,3,6,1,2,1,1,1,0], variabletype='NULL',
                  value='NULL', org_index=1},
    Pdu = #pdu{type='get-bulk-request', request_id=99, error_status=0,
               error_index=10, varbinds=[VB]},
    Msg = #message{version='version-2', vsn_hdr="community2", data=Pdu},
    Enc = snmp_pdus:enc_message(Msg),
    Msg = snmp_pdus:dec_message(Enc),
    list_to_binary(Enc);

run(v2c_trap) ->
    VBs = [#varbind{oid=[1,3,6,1,2,1,1,3,0], variabletype='TimeTicks',
                    value=12345, org_index=1},
           #varbind{oid=[1,3,6,1,6,3,1,1,4,1,0],
                    variabletype='OBJECT IDENTIFIER',
                    value=[1,3,6,1,4,1,9999], org_index=2},
           #varbind{oid=[1,3,6,1,2,1,2,2,1,10,1], variabletype='Counter32',
                    value=4000000000, org_index=3},
           #varbind{oid=[1,3,6,1,2,1,1,5,0], variabletype='OCTET STRING',
                    value="host42", org_index=4}],
    Pdu = #pdu{type='snmpv2-trap', request_id=7, error_status=noError,
               error_index=0, varbinds=VBs},
    Msg = #message{version='version-2', vsn_hdr="trapcomm", data=Pdu},
    Enc = snmp_pdus:enc_message(Msg),
    Msg = snmp_pdus:dec_message(Enc),
    list_to_binary(Enc);

run(v3_scoped) ->
    VB = #varbind{oid=[1,3,6,1,2,1,1,1,0], variabletype='NULL',
                  value='NULL', org_index=1},
    Pdu = #pdu{type='get-request', request_id=55, error_status=noError,
               error_index=0, varbinds=[VB]},
    Scoped = #scopedPdu{contextEngineID="engineABC", contextName="ctx",
                        data=Pdu},
    Enc = snmp_pdus:enc_scoped_pdu(Scoped),
    Scoped = snmp_pdus:dec_scoped_pdu_data(Enc),
    list_to_binary(Enc);

run(v3_usm) ->
    Usm = #usmSecurityParameters{
            msgAuthoritativeEngineID="engineABC",
            msgAuthoritativeEngineBoots=3,
            msgAuthoritativeEngineTime=999,
            msgUserName="bert",
            msgAuthenticationParameters=[0,0,0,0,0,0,0,0,0,0,0,0],
            msgPrivacyParameters="prv12345"},
    Enc = snmp_pdus:enc_usm_security_parameters(Usm),
    Usm = snmp_pdus:dec_usm_security_parameters(lists:flatten(Enc)),
    list_to_binary(Enc).
"#;

// OTP 29.0.5 reference bytes (lowercase hex). Generated with the identical
// driver under `mise exec -- escript` (see module docstring).
const REFERENCE: &[(&str, &str)] = &[
    (
        "v1_get",
        "302702010004067075626c6963a01a020204d2020100020100300e300c06082b060102010101000500",
    ),
    (
        "v2c_bulk",
        "302a020101040a636f6d6d756e69747932a51902016302010002010a300e300c06082b060102010101000500",
    ),
    (
        "v2c_trap",
        "3069020101040874726170636f6d6da75a020107020100020100304f300e06082b06010201010300430230393015060a2b06010603010104010006072b06010401ce0f3012060a2b060102010202010a014104ee6b2800301206082b060102010105000406686f73743432",
    ),
    (
        "v3_scoped",
        "302b0409656e67696e654142430403637478a019020137020100020100300e300c06082b060102010101000500",
    ),
    (
        "v3_usm",
        "30300409656e67696e65414243020103020203e7040462657274040c00000000000000000000000004087072763132333435",
    ),
];

/// Every probed SNMP message / scoped-PDU / USM record encodes
/// byte-identically to the pinned OTP through the real `snmp_pdus` codec running on
/// DREAM (and decodes back to the same record).
#[test]
fn snmp_pdus_codec_byte_identical_to_otp() {
    run_probe_hex(Probe {
        tag: "snmp-pdus",
        module: "snmp_codec_probe",
        driver_src: DRIVER_SRC,
        codec_app_prefix: "snmp-",
        include_lib_root: false,
        reference: REFERENCE,
        diverge_label: "snmp_pdus codec",
    });
}
