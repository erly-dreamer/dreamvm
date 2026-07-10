# getopts multi-key result ORDER parity (#67) -- 2026-07-11

Lane GO (agent-slot-1, branch `agent-slot-3` -> here `agent-slot-1`). Class:
FIX-NOW / no-surprises (parity). No perf target. Correctness bar: byte-match
vs OTP 29.0.1 on multi-key `getopts`, both transports, mixed option classes.

Seeded by lane SP's follow-up in `ssl-option-parity-2026-07-11.md`: "OTP
returns entries in REVERSE request order; DREAM returns request order. A
one-line change (drop the `.rev()` in `bif_getopts_2`) would flip the order."

**The premise was half right, and the naive fix would have broken gen_tcp.**
The reverse-order behaviour is ssl-ONLY. gen_tcp returns request order. The
shared-looking `bif_getopts_2` is actually two separate functions (one per
crate); the fix belongs only in the ssl one.

## Verified OTP behaviour (OTP 29.0.1, cited + empirical)

### gen_tcp / inet: REQUEST order (both `inet` and `socket` backends)

`inet:getopts/2` -> `prim_inet:getopts/2` -> driver `INET_REQ_GETOPTS`.

- Request encode `prim_inet:enc_opts/1` (`erts/preloaded/src/prim_inet.erl:2444`)
  builds the request buffer head-first, so it is in request order.
- The C driver `inet_fill_opts` (`erts/emulator/drivers/common/inet_drv.c:9046`)
  walks that buffer front-to-back (`while(len--) { opt = *buf++; ... }`,
  line 9114) and appends each result to the reply via `PLACE_FOR`, in the same
  order -- so the reply buffer is request order.
- Decode `prim_inet:dec_opt_val/1` (`prim_inet.erl:2485`) conses head-first
  (`[{Opt,Val} | dec_opt_val(T)]`), preserving reply-buffer order.

Net: request order. Empirical (`getopts_probe.escript`):

```
gen_tcp (inet_backend=inet):
  getopts([recbuf,sndbuf])        -> [recbuf,sndbuf]
  getopts([sndbuf,recbuf])        -> [sndbuf,recbuf]
  getopts([active,nodelay,keepalive]) -> [active,nodelay,keepalive]
  getopts([recbuf,active,sndbuf,nodelay,keepalive])
                                  -> [recbuf,active,sndbuf,nodelay,keepalive]
gen_tcp (inet_backend=socket):   identical (request order)
gen_tcp LISTEN socket:           identical (request order)
```

### ssl (connected socket): REVERSE request order (clean full reverse)

`ssl:getopts/2` on a connected socket (`#sslsocket{connection_handler = Pid}`,
`lib/ssl/src/ssl.erl:3230`) calls `ssl_gen_statem:get_opts/2` ->
`{get_opts, Tags}` handled at `ssl_gen_statem.erl:821`, which calls
`get_socket_opts(Connection, Transport, Socket, Tab, OptTags, SockOpts, [])`.

`get_socket_opts/7` (`ssl_gen_statem.erl:1989`) walks the request tags
front-to-back and **head-conses** each result onto the accumulator
(`[{active, ...} | Acc]` etc.), then the empty-list base case returns
`{ok, Acc}` with **no final `lists:reverse`**:

```erlang
get_socket_opts(_, _,_,_, [], _, Acc) ->
    {ok, Acc};
get_socket_opts(..., [active | Tags], SockOpts, Acc) ->
    get_socket_opts(..., Tags, SockOpts, [{active, ...} | Acc]);
```

So the reply is the request reversed -- uniformly, whether a key is an emulated
option (mode/packet/active/header/packet_size/watermarks, answered inline) or a
socket-level option (recbuf/sndbuf/nodelay/keepalive, delegated one-at-a-time to
`Connection:getopts`). Empirical (`getopts_ssl_listen.escript`, CONNECTED):

```
  getopts([recbuf,sndbuf])              -> [{sndbuf,_},{recbuf,_}]
  getopts([active,mode,packet])         -> [{packet,0},{mode,binary},{active,false}]
  getopts([recbuf,active,sndbuf,mode,nodelay])
                                        -> [{nodelay,_},{mode,_},{sndbuf,_},{active,_},{recbuf,_}]
  getopts([mode,recbuf,packet,sndbuf,active])
                                        -> [{active,_},{sndbuf,_},{packet,_},{recbuf,_},{mode,_}]
```

Every case is a clean full reverse of the request.

### ssl (LISTEN socket): emulated-first, NOT a clean reverse (documented, not fixed)

A LISTEN `#sslsocket{}` routes to `tls_socket:getopts/3`
(`lib/ssl/src/tls_socket.erl:236`), which does
`{ok, EmulatedOpts ++ SocketOpts}`. `split_options/2` (`tls_socket.erl:464`)
partitions the request into emulated vs socket names, prepending to each
accumulator (so each subsequence comes out reversed), then the result is
`reverse(emulated-subseq) ++ reverse(socket-subseq)`. Empirical (LISTEN):

```
  getopts([recbuf,active,sndbuf,mode,nodelay])
                                        -> [{mode,_},{active,_},{nodelay,_},{sndbuf,_},{recbuf,_}]
  getopts([mode,recbuf,packet,sndbuf,active])
                                        -> [{active,_},{packet,_},{mode,_},{sndbuf,_},{recbuf,_}]
```

This is a genuinely different ordering from the connected-socket reverse. It is
left as a follow-up (see below): it is entangled with a pre-existing
value-correctness gap (DREAM's ssl getopts does not model listen sockets -- it
returns defaults for them), and fixing the interleave without the values would
be half-baked.

## Fix

`crates/dreamvm-bif-ssl/src/tls.rs` `bif_getopts_2`: drop the `.rev()` from the
final list fold. DREAM accumulates `pairs` in request order, then folded
`cons` forward yields reverse-request order -- matching the connected ssl
socket. One line + a comment citing `ssl_gen_statem:get_socket_opts/7`.

`crates/dreamvm-bif-inet/src/tcp.rs` `bif_getopts_2`: **UNCHANGED.** It already
returns request order (the `.rev()` there is correct and must stay). A
regression-lock test now asserts this so the ssl change is not mistakenly
mirrored.

## Sweep

- Grepped `getopts` across `crates/` outside the two bif crates: every hit is
  `io:getopts` (io-server option BIF, unrelated) or doc text. No DREAM-internal
  consumer indexes an inet/ssl getopts result by position or asserts its order.
- Grepped inet + ssl tests for multi-key getopts order assertions: none existed
  (existing multi-key getopts tests assert value/shape via key lookup, not
  positional order), so nothing needed rewriting. The existing
  `setopts_and_getopts_on_tls_socket` ssl test (`getopts([active, packet])`)
  asserts only `is_ok_tuple`, unaffected.

## Tests (test-first)

- `dreamvm-bif-ssl` `getopts_multi_key_returns_reverse_request_order_like_otp`
  (connected socket): RED before the fix
  (`left: [recbuf,sndbuf,nodelay]  right: [nodelay,sndbuf,recbuf]`),
  GREEN after. Covers pure socket-level keys and an emulated+socket mix.
- `dreamvm-bif-inet` `getopts_multi_key_preserves_request_order_like_otp`
  (regression lock): asserts request order is preserved; guards against
  mirroring the ssl change onto gen_tcp.

## Validation

- `dreamvm-bif-ssl`: 176 lib + all integration/doc targets -> pass.
- `dreamvm-bif-inet`: 289 lib + all integration/doc targets -> pass.
- `just gate` (fmt-check / clippy `-D warnings` / check-layers /
  fixture-provenance / trace-oracle): clean.
- `cargo test --workspace --no-run`: compiles clean (no consumer test-target
  breakage).

## Follow-ups (noted, not chased)

- **ssl LISTEN-socket getopts** (both ORDER and VALUES): OTP returns
  `reverse(emulated) ++ reverse(socket)` with real listen-time values; DREAM's
  ssl getopts does not model listen sockets (`lookup_tls_socket` misses them ->
  default values) and now returns a flat reverse for them. A dedicated item
  should model the listen socket's emulated-option tracker + socket-level fd
  reads AND the emulated-first interleave together. Rare in practice (getopts on
  an ssl listener), so lower priority than the connected-socket path fixed here.
