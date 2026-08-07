%% nif_perf: the cross-VM throughput driver for the NIF-surface perf floor
%% (B7). Both DREAM and C BEAM load THIS SAME module and run the SAME entry
%% with the SAME arguments, so a row is a symmetric `erl -noshell -eval`
%% comparison of the re-authored native surface (DREAM) against the C NIF it
%% replaces (OTP) -- the perf-subsystems.sh pattern, applied to crypto / jiffy
%% / zstd.
%%
%% Each entry returns ONE deterministic differential answer that any conforming
%% implementation reproduces, so scripts/perf-nif.sh can gate the row on answer
%% equality before trusting its counters. The answers are chosen to be
%% invariant to the known-benign representation freedoms:
%%
%%   - crypto_hash  -> a fold of crc32 over SHA-256 digests (SHA is canonical).
%%   - crypto_aead  -> a fold of crc32 over AES-256-GCM tags, WITH an in-loop
%%                     round-trip assert (decrypt(encrypt(X)) =:= X); GCM tags
%%                     are canonical, so the fold matches across VMs.
%%   - jiffy_encode -> crc32 of the encoded JSON of an ORDERED EJSON document
%%   - jiffy_decode -> count of decoded top-level object members
%%   - jiffy_encdec -> both operations, retained for the historical baseline
%%                     (a `{[{K,V}]}` tuple, not a map -- map iteration order is
%%                     unspecified). The document is deliberately int/string/
%%                     bool/array/object only: float byte-exactness is a
%%                     correctness-oracle concern, kept out of this perf rig so
%%                     the differential can never spuriously trip on float
%%                     formatting. NOTE: real jiffy 2.0.1's `encode` returns
%%                     IODATA (an `[Binary]` iolist), while DREAM's returns a
%%                     flattened binary -- both are valid iodata, and `crc32` /
%%                     `iolist_size` flatten first, so the answer is invariant
%%                     to the representation. The rig therefore never calls
%%                     `byte_size` on encode output (which would badarg on OTP).
%%   - zstd_rt      -> a fold of crc32 over the RECOVERED plaintext (zstd frames
%%                     are non-canonical -- two libzstd builds emit different
%%                     compressed bytes -- so the differential is the decoded
%%                     side, matching zstd_diff.rs's contract), WITH an in-loop
%%                     round-trip assert.
%%
%% jiffy is NOT an OTP stdlib module: DREAM answers `jiffy:encode/decode`
%% natively from its BIF table (no beam needed), while the OTP run must have the
%% real jiffy 2.0.1 (beam + C NIF) on its path -- scripts/perf-nif.sh adds it
%% via `-pa` when provisioned and skips the row otherwise. crypto and zstd ship
%% in both VMs (zstd is OTP stdlib; DREAM implements its `-nifs` leaves), so
%% those rows are fully self-contained.

-module(nif_perf).
-export([
    crypto_hash/2,
    crypto_aead/2,
    jiffy_encode/2,
    jiffy_decode/2,
    jiffy_encdec/2,
    zstd_rt/2
]).

%% --- crypto: hash (crypto:hash/2 over Size bytes, Iters times) -------------

crypto_hash(Size, Iters) ->
    Data = payload(Size),
    Sum = hash_loop(Iters, Data, 0),
    {Size, Iters, Sum}.

hash_loop(0, _Data, Acc) ->
    Acc;
hash_loop(N, Data, Acc) ->
    Dig = crypto:hash(sha256, Data),
    hash_loop(N - 1, Data, Acc + erlang:crc32(Dig)).

%% --- crypto: AEAD (aes_256_gcm encrypt + decrypt round trip) ---------------
%%
%% The IV varies per iteration (never reuse a GCM nonce under one key); both VMs
%% derive it identically from the loop counter, so the folded tag stays a shared
%% differential.

crypto_aead(Size, Iters) ->
    Data = payload(Size),
    Key = <<0:256>>,
    AAD = <<"nif-perf-aad">>,
    Sum = aead_loop(Iters, Data, Key, AAD, 0),
    {Size, Iters, Sum}.

aead_loop(0, _Data, _Key, _AAD, Acc) ->
    Acc;
aead_loop(N, Data, Key, AAD, Acc) ->
    IV = <<N:96>>,
    {CT, Tag} = crypto:crypto_one_time_aead(aes_256_gcm, Key, IV, Data, AAD, true),
    case crypto:crypto_one_time_aead(aes_256_gcm, Key, IV, CT, AAD, Tag, false) of
        Data -> aead_loop(N - 1, Data, Key, AAD, Acc + erlang:crc32(Tag));
        _ -> {error, aead_roundtrip_mismatch}
    end.

%% --- jiffy: encode + decode of a realistic ordered EJSON document ----------

jiffy_encode(DocReps, Iters) ->
    Doc = json_doc(DocReps),
    Enc0 = jiffy:encode(Doc),
    Sum = jiffy_encode_loop(Iters, Doc, 0),
    {iolist_size(Enc0), Iters, Sum}.

jiffy_encode_loop(0, _Doc, Acc) ->
    Acc;
jiffy_encode_loop(N, Doc, Acc) ->
    Enc = jiffy:encode(Doc),
    jiffy_encode_loop(N - 1, Doc, Acc + erlang:crc32(Enc)).

jiffy_decode(DocReps, Iters) ->
    Enc = jiffy:encode(json_doc(DocReps)),
    Sum = jiffy_decode_loop(Iters, Enc, 0),
    {iolist_size(Enc), Iters, Sum}.

jiffy_decode_loop(0, _Enc, Acc) ->
    Acc;
jiffy_decode_loop(N, Enc, Acc) ->
    {TopPairs} = jiffy:decode(Enc),
    jiffy_decode_loop(N - 1, Enc, Acc + length(TopPairs)).

jiffy_encdec(DocReps, Iters) ->
    Doc = json_doc(DocReps),
    Enc0 = jiffy:encode(Doc),
    Sum = jiffy_loop(Iters, Doc, 0),
    {iolist_size(Enc0), Iters, Sum}.

jiffy_loop(0, _Doc, Acc) ->
    Acc;
jiffy_loop(N, Doc, Acc) ->
    Enc = jiffy:encode(Doc),
    {TopPairs} = jiffy:decode(Enc),
    jiffy_loop(N - 1, Doc, Acc + erlang:crc32(Enc) + length(TopPairs)).

%% An array of `Reps` record objects with typed fields, wrapped in a top-level
%% object. Ordered `{[{K,V}]}` EJSON, so the encoded bytes are deterministic on
%% both VMs.
json_doc(Reps) ->
    Records = [record(I) || I <- lists:seq(1, Reps)],
    {[
        {<<"total">>, Reps},
        {<<"generated">>, true},
        {<<"records">>, Records}
    ]}.

record(I) ->
    {[
        {<<"id">>, I},
        {<<"name">>, list_to_binary("user-" ++ integer_to_list(I))},
        {<<"active">>, (I rem 2) =:= 0},
        {<<"score">>, I * 3},
        {<<"tags">>, [<<"alpha">>, <<"beta">>, <<"gamma">>]},
        {<<"meta">>, {[{<<"rank">>, I rem 7}, {<<"note">>, <<"n/a">>}]}}
    ]}.

%% --- zstd: compress + decompress round trip --------------------------------

zstd_rt(Size, Iters) ->
    Data = payload(Size),
    Sum = zstd_loop(Iters, Data, 0),
    {Size, Iters, Sum}.

zstd_loop(0, _Data, Acc) ->
    Acc;
zstd_loop(N, Data, Acc) ->
    Comp = zstd:compress(Data),
    case iolist_to_binary(zstd:decompress(Comp)) of
        Data -> zstd_loop(N - 1, Data, Acc + erlang:crc32(Data));
        _ -> {error, zstd_roundtrip_mismatch}
    end.

%% --- shared payload --------------------------------------------------------
%%
%% A moderately-compressible deterministic payload: a 64-byte pattern with
%% per-byte variation, copied to `Bytes` length. Real work for zstd (not a run
%% of zeros), byte-for-byte identical on both VMs.
payload(Bytes) ->
    Block = list_to_binary([(X * 31 + 7) band 255 || X <- lists:seq(0, 63)]),
    Reps = (Bytes div 64) + 1,
    binary:part(binary:copy(Block, Reps), 0, Bytes).
