//! Semantic differential for OTP's VM-local external-term format.
//!
//! The same escript runs under pinned OTP and DREAM, but each runtime creates
//! and consumes its own `LOCAL_EXT` bytes. Those bytes intentionally contain a
//! runtime-secret hash, so comparing them across runtimes would be meaningless.
//! Instead, the probe compares the observable contract: nested internal
//! identities round-trip in their originating runtime, outer compression keeps
//! that behavior, a changed wrapper hash is rejected, and `local` cannot be
//! combined with `deterministic`.
//!
//! Foreign-runtime, stale-incarnation, terminal-runtime, and restart rejection
//! need more than one VM identity and remain covered by focused DREAM tests at
//! the ETF boundary.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const LOCAL_EXT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Port = open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]),
    Ref = make_ref(),
    PayloadBacking = binary:copy(<<"dream-local-ext-">>, 300),
    Payload = binary:part(PayloadBacking, 0, 4096),
    Term = {outer,
            [{pid, self()},
             #{nested => [{port, Port}, {reference, {deep, Ref}}]},
             {compressible, Payload}]},

    Local = term_to_binary(Term, [local]),
    Decoded = binary_to_term(Local),
    emit("local_roundtrip", Decoded =:= Term),
    emit("nested_identity_shapes", identity_shapes(Decoded)),
    %% `safe` admits this node's NIL-named identities inside `LOCAL_EXT`
    %% (`dec_sysname` with `ERTS_DIST_EXT_INTERNAL_NC`).
    emit("local_safe_roundtrip", binary_to_term(Local, [safe]) =:= Term),
    emit("local_safe_identities",
         [binary_to_term(term_to_binary(X, [local]), [safe]) =:= X
          || X <- [self(), Port, Ref]]),

    Compressed = term_to_binary(Term, [local, {compressed, 6}]),
    emit("compressed_outer", is_compressed(Compressed)),
    emit("compressed_roundtrip", binary_to_term(Compressed) =:= Term),

    Iovec = term_to_iovec(Term),
    emit("iovec_default", iolist_to_binary(Iovec) =:= term_to_binary(Term)),
    emit("iovec_default_sizes", [byte_size(Segment) || Segment <- Iovec]),
    emit("iovec_default_backing_sizes",
         [binary:referenced_byte_size(Segment) || Segment <- Iovec]),
    emit("iovec_default_source_backing",
         retains_source_backing(Iovec, Payload)),
    emit("iovec_default_source_identity",
         lists:any(fun(Segment) -> erts_debug:same(Segment, Payload) end,
                   Iovec)),
    CompressedIovec = term_to_iovec(Term, [{compressed, 6}]),
    emit("iovec_compressed",
         iolist_to_binary(CompressedIovec) =:=
             term_to_binary(Term, [{compressed, 6}])),
    LocalIovecParts = term_to_iovec(Term, [local]),
    emit("iovec_local_sizes",
         [byte_size(Segment) || Segment <- LocalIovecParts]),
    emit("iovec_local_backing_sizes",
         [binary:referenced_byte_size(Segment) || Segment <- LocalIovecParts]),
    emit("iovec_local_source_backing",
         retains_source_backing(LocalIovecParts, Payload)),
    emit("iovec_local_source_identity",
         lists:any(fun(Segment) -> erts_debug:same(Segment, Payload) end,
                   LocalIovecParts)),
    LocalIovec = iolist_to_binary(LocalIovecParts),
    emit("iovec_local_scattered_hash",
         same_local_body_different_hash(LocalIovec, Local)),
    emit("iovec_local_scattered_rejected",
         badarg(fun() -> binary_to_term(LocalIovec) end)),
    PayloadBits = bit_size(Payload),
    UnalignedBacking = <<0:1, Payload/binary, 0:7>>,
    <<_:1, Unaligned:PayloadBits/bits, _:7>> = UnalignedBacking,
    UnalignedTerm = {Unaligned, 1},
    UnalignedIovec = term_to_iovec(UnalignedTerm, [local]),
    emit("iovec_local_unaligned_sizes",
         [byte_size(Segment) || Segment <- UnalignedIovec]),
    emit("iovec_local_unaligned_backing_sizes",
         [binary:referenced_byte_size(Segment) || Segment <- UnalignedIovec]),
    emit("iovec_local_unaligned_source_backing",
         retains_source_backing(UnalignedIovec, Unaligned)),
    emit("iovec_local_unaligned_source_identity",
         lists:any(fun(Segment) -> erts_debug:same(Segment, Unaligned) end,
                   UnalignedIovec)),
    emit("iovec_local_unaligned_equal",
         iolist_to_binary(UnalignedIovec) =:=
             term_to_binary(UnalignedTerm, [local])),
    emit("iovec_bad_option",
         badarg(fun() -> term_to_iovec(Term, [bad_option]) end)),
    emit("iovec_iovec_option",
         badarg(fun() -> term_to_iovec(Term, [iovec]) end)),

    CorruptHash = corrupt_local_hash(Local),
    emit("corrupt_hash", badarg(fun() -> binary_to_term(CorruptHash) end)),
    emit("local_deterministic",
         badarg(fun() -> term_to_binary(Term, [local, deterministic]) end)),
    emit("deterministic_local",
         badarg(fun() -> term_to_binary(Term, [deterministic, local]) end)),

    port_close(Port),
    ok.

emit(Tag, Value) ->
    io:format("~s|~p~n", [Tag, Value]).

identity_shapes({outer,
                 [{pid, Pid},
                  #{nested := [{port, Port}, {reference, {deep, Ref}}]},
                  {compressible, Payload}]}) ->
    is_pid(Pid) andalso is_port(Port) andalso is_reference(Ref)
        andalso is_binary(Payload).

is_compressed(<<131, 80, _/binary>>) -> true;
is_compressed(_) -> false.

retains_source_backing(Parts, Source) ->
    BackingSize = binary:referenced_byte_size(Source),
    BackingSize > byte_size(Source) andalso
        lists:any(fun(Segment) ->
                      byte_size(Segment) =:= byte_size(Source) andalso
                          binary:referenced_byte_size(Segment) =:= BackingSize
                  end, Parts).

same_local_body_different_hash(
    <<131, 121, IovHash:32, Body/binary>>,
    <<131, 121, FlatHash:32, Body/binary>>) ->
    IovHash =/= FlatHash;
same_local_body_different_hash(_, _) -> false.

%% LOCAL_EXT is VERSION (131), LOCAL_EXT ('y' / 121), a four-byte block hash,
%% then the wrapped term. Flip only the first hash byte.
corrupt_local_hash(<<131, 121, HashByte, Rest/binary>>) ->
    <<131, 121, (HashByte bxor 1), Rest/binary>>.

badarg(Fun) ->
    try Fun() of
        _ -> accepted
    catch
        error:badarg -> badarg;
        Class:Reason -> {Class, Reason}
    end.
"#;

#[test]
fn local_ext_semantics_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("local-ext", ".escript", LOCAL_EXT_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "local_roundtrip|true",
            "nested_identity_shapes|true",
            "local_safe_roundtrip|true",
            "local_safe_identities|[true,true,true]",
            "compressed_outer|true",
            "compressed_roundtrip|true",
            "iovec_default|true",
            "iovec_default_sizes|[181,4096,1]",
            "iovec_default_backing_sizes|[182,4800,182]",
            "iovec_default_source_backing|true",
            "iovec_default_source_identity|true",
            "iovec_compressed|true",
            "iovec_local_sizes|[6,138,4096,1]",
            "iovec_local_backing_sizes|[145,145,4800,145]",
            "iovec_local_source_backing|true",
            "iovec_local_source_identity|true",
            "iovec_local_scattered_hash|true",
            "iovec_local_scattered_rejected|badarg",
            "iovec_local_unaligned_sizes|[6,4105]",
            "iovec_local_unaligned_backing_sizes|[4111,4111]",
            "iovec_local_unaligned_source_backing|false",
            "iovec_local_unaligned_source_identity|false",
            "iovec_local_unaligned_equal|true",
            "iovec_bad_option|badarg",
            "iovec_iovec_option|badarg",
            "corrupt_hash|badarg",
            "local_deterministic|badarg",
            "deterministic_local|badarg",
        ],
        "sanity: pinned OTP LOCAL_EXT baseline changed:\n{otp:#?}\n\
         --- complete OTP output ---\n{otp_out}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM same-runtime LOCAL_EXT semantics diverged from pinned OTP",
    );
}
