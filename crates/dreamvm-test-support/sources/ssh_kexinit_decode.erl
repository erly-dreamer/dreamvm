%% Reproduces OTP's `ssh_message:decode/1` for an SSH_MSG_KEXINIT packet,
%% verbatim (macros expanded) from lib/ssh/src/ssh_message.erl
%% (decode/1 clause + decode_kex_init/3) and lib/ssh/src/ssh.hrl
%% (?BYTE / ?UINT32 / ?DEC_BIN). The payload bytes in `otp_kexinit/0` were
%% captured off the wire from a real OTP 29.0.1 `ssh:daemon` first KEXINIT
%% (server -> client, cleartext rfc4253 framing, payload stripped).
%%
%% Guards DREAM's binary decode of a FOREIGN (OTP/OpenSSH) daemon's KEXINIT:
%% the long, post-quantum (`mlkem768x25519-sha256`) + strict-kex
%% (`kex-strict-s`) name-lists OTP/OpenSSH emit, the `Cookie:128`
%% integer segment, the `binary:split(.., [global])` name-list parse with
%% empty trailing language lists, and the trailing boolean + reserved uint32.
%% OTP itself decodes these exact bytes to the 14-tuple
%% `{ssh_msg_kexinit, Cookie, KexAlgs, ...}` (verified directly in `erl`).
-module(ssh_kexinit_decode).
-export([decode_otp_kexinit/0, name_list_count/0, kex_first_name/0]).

%% ?SSH_MSG_KEXINIT = 20
decode(<<20, Cookie:128, Data/binary>>) ->
    decode_kex_init(Data, [Cookie, ssh_msg_kexinit], 10).

%% decode_kex_init/3 -- verbatim from ssh_message.erl with ssh.hrl macros
%% expanded:
%%   ?BYTE(X)        => X:8/unsigned-big-integer
%%   ?UINT32(X)      => X:32/unsigned-big-integer
%%   ?DEC_BIN(X,Len) => Len:32/unsigned-big-integer, X:Len/binary
decode_kex_init(<<Bool:8/unsigned-big-integer, X:32/unsigned-big-integer>>, Acc, 0) ->
    list_to_tuple(lists:reverse([X, erl_boolean(Bool) | Acc]));
decode_kex_init(<<Bool:8/unsigned-big-integer>>, Acc, 0) ->
    X = 0,
    list_to_tuple(lists:reverse([X, erl_boolean(Bool) | Acc]));
decode_kex_init(<<Len:32/unsigned-big-integer, Data:Len/binary, Rest/binary>>, Acc, N)
  when byte_size(Data) < 200 * 64 ->
    BinParts = binary:split(Data, <<$,>>, [global]),
    AlgCount = length(BinParts),
    case AlgCount =< 200 of
        true ->
            Process =
                fun(<<>>, PAcc) ->
                        PAcc;
                   (Part, PAcc) ->
                        case byte_size(Part) =< 64 of
                            true ->
                                Name = binary:bin_to_list(Part),
                                [Name | PAcc];
                            false ->
                                PAcc
                        end
                end,
            Names = lists:foldr(Process, [], BinParts),
            decode_kex_init(Rest, [Names | Acc], N - 1);
        false ->
            throw({error, {kexinit_error, N, {alg_count, AlgCount}}})
    end;
decode_kex_init(<<Len:32/unsigned-big-integer, Data:Len/binary, _Rest/binary>>, _Acc, N) ->
    throw({error, {kexinit, N, {string_size, byte_size(Data)}}}).

erl_boolean(0) -> false;
erl_boolean(1) -> true.

decode_otp_kexinit() ->
    decode(otp_kexinit()).

%% Structural probes so a test can assert equivalence without depending on the
%% full term notation: the kex name-list (element 3) entry count and its head.
name_list_count() ->
    T = decode(otp_kexinit()),
    %% kex name-list is element 3 (1=tag, 2=cookie, 3=kex_algorithms)
    length(element(3, T)).

kex_first_name() ->
    T = decode(otp_kexinit()),
    hd(element(3, T)).

%% Real OTP 29.0.1 ssh:daemon first KEXINIT payload (898 bytes), captured
%% off a loopback socket. Begins with byte 20 (SSH_MSG_KEXINIT).
otp_kexinit() ->
    <<20,
      16#d6,16#1f,16#77,16#28,16#96,16#9b,16#59,16#07,
      16#b8,16#44,16#85,16#bb,16#76,16#82,16#b0,16#d1,
      0,0,1,16#41,
      "mlkem768x25519-sha256,curve25519-sha256,curve25519-sha256@libssh.org,"
      "curve448-sha512,ecdh-sha2-nistp521,ecdh-sha2-nistp384,ecdh-sha2-nistp256,"
      "diffie-hellman-group-exchange-sha256,diffie-hellman-group16-sha512,"
      "diffie-hellman-group18-sha512,diffie-hellman-group14-sha256,ext-info-s,"
      "kex-strict-s,kex-strict-s-v00@openssh.com",
      0,0,0,16#0b,"ssh-ed25519",
      0,0,0,16#6c,
      "aes256-gcm@openssh.com,aes256-ctr,aes192-ctr,aes128-gcm@openssh.com,"
      "aes128-ctr,chacha20-poly1305@openssh.com",
      0,0,0,16#6c,
      "aes256-gcm@openssh.com,aes256-ctr,aes192-ctr,aes128-gcm@openssh.com,"
      "aes128-ctr,chacha20-poly1305@openssh.com",
      0,0,0,16#7b,
      "hmac-sha2-512-etm@openssh.com,hmac-sha2-256-etm@openssh.com,"
      "hmac-sha2-512,hmac-sha2-256,hmac-sha1-etm@openssh.com,hmac-sha1",
      0,0,0,16#7b,
      "hmac-sha2-512-etm@openssh.com,hmac-sha2-256-etm@openssh.com,"
      "hmac-sha2-512,hmac-sha2-256,hmac-sha1-etm@openssh.com,hmac-sha1",
      0,0,0,16#15,"none,zlib@openssh.com",
      0,0,0,16#15,"none,zlib@openssh.com",
      0,0,0,0,
      0,0,0,0,
      0,
      0,0,0,0>>.
