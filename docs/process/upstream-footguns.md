# Upstream footguns

This is the maintainer checklist for OTP and ecosystem behavior that is easy
to reproduce incorrectly. It complements
[Upstream issues](upstream-issues.md): an issue describes what DREAM should
report outward, while a footgun records what DREAM contributors must remember
even when upstream behavior is intentional or cannot change yet.

Keep this list selective. Add behavior that would plausibly mislead another
implementer, and include the audit question, mechanism, mitigation, and test.

## Phoenix rapid navigation with a server canonical patch

**Upstream issue candidate; not reported.** Ordinary stock HEEx reproduces a
LiveView 1.1.33 browser exception when a server canonical URL patch overlaps two
client navigation patches. The failure requires no DREAM descriptor or callback.
Keep the historical LiveView 1.1.30 oracle unchanged; this observation qualifies
only the graph below.

- **Audit:** does a successful serial navigation test hide a failure when a
  user follows another link before the previous patch reply arrives?
- **Mechanism:** `View.update` queues the first detail diff while a newer client
  link is pending. A server `live_patch` calls `onLivePatch`, whose
  `historyPatch` creates and commits a fresh link reference, clearing that pending
  link. The newer reply can then clear the optional Activity subtree before
  `pushLinkPatch` calls `applyPendingUpdates`. The older queued detail diff has
  no statics because it describes the former subtree. Applying it after the
  clear produces `Rendered.toOutputBuffer`'s
  `Cannot read properties of undefined (reading '0')` at `statics[0]`.
- **Mitigation:** qualify overlapping links as well as serial navigation.
  Applications can generate exact observation links and resolve unqualified
  destinations internally without an additional server canonical patch. Keep
  explicit latest selection meaningful even when its URL is unchanged. Changing
  SDK fingerprints, fragment root flags or the dynamic protocol does not address
  the demonstrated stock-client ordering defect.
- **Authority:** LiveView 1.1.33
  [View.update, pushWithReply, onLivePatch and pushLinkPatch](https://github.com/phoenixframework/phoenix_live_view/blob/v1.1.33/assets/js/phoenix_live_view/view.js),
  [LiveSocket.historyPatch](https://github.com/phoenixframework/phoenix_live_view/blob/v1.1.33/assets/js/phoenix_live_view/live_socket.js)
  and [Rendered.doMutableMerge/toOutputBuffer](https://github.com/phoenixframework/phoenix_live_view/blob/v1.1.33/assets/js/phoenix_live_view/rendered.js).
  The server's [Channel.handle_changed](https://github.com/phoenixframework/phoenix_live_view/blob/v1.1.33/lib/phoenix_live_view/channel.ex)
  sends the canonical `live_patch` before the reply diff.

### Portable ordinary HEEx reproduction

Use an ordinary Phoenix endpoint, root layout, LiveSocket and route `/` to a
LiveView with these callbacks. Render no Rust components or handcrafted diffs.
The delay keeps both client patches outstanding; it is fixture control only.

```elixir
def mount(_, _, socket),
  do: {:ok, assign(socket, page: "activity", detail: "", canonical: true)}

def handle_params(params, _, socket) do
  page = Map.get(params, "view", "activity")
  detail = Map.get(params, "operation", "")
  canonical = Map.get(params, "canonical", "on") == "on"
  if detail != "", do: Process.sleep(100)
  socket = assign(socket, page: page, detail: detail, canonical: canonical)
  if page == "overview" and canonical and !Map.has_key?(params, "at") do
    {:noreply, push_patch(socket, to: "/?view=overview&at=0&canonical=on", replace: true)}
  else
    {:noreply, socket}
  end
end

defp activity(assigns) do
  ~H|<section id="activity"><p>Retained operations</p><.link id="detail" patch={"/?view=activity&operation=8&canonical=" <> @policy}>Inspect operation</.link><p id="selected">{@detail}</p></section><span>Activity footer</span>|
end

def render(assigns) do
  ~H|<main><.link id="source" patch={"/?view=overview&canonical=" <> if(@canonical, do: "on", else: "off")}>Source</.link><.link id="activity-link" patch={"/?view=activity&canonical=" <> if(@canonical, do: "on", else: "off")}>Activity</.link><.activity :if={@page == "activity"} detail={@detail} policy={if(@canonical, do: "on", else: "off")}/><section :if={@page == "overview"} id="overview">Overview</section></main>|
end
```

Open `/?view=activity&canonical=on` and wait for the normal LiveSocket connection.
Click `#detail` and `#source` in the same browser task without awaiting a patch
between them. For the serial control, wait until `#selected` displays `8` before
clicking `#source`. Repeat both cases with `canonical=off`. Use the same framework
browser assets as the server; repeat with WebSocket unavailable to force long
polling. The observed control matrix is:

| Clicks | Server canonical patch | WebSocket | Long polling |
| --- | --- | --- | --- |
| Serial | Off | Pass | Pass |
| Serial | On | Pass | Pass |
| Rapid | Off | Pass | Pass |
| Rapid | On | Missing-statics exception | Missing-statics exception |

The exercised graph was stock OTP 29.0.1, Elixir 1.20.5, Phoenix 1.8.9,
LiveView 1.1.33, phoenix_html 4.4.0, phoenix_template 1.1.0,
phoenix_pubsub 2.2.0, Plug 1.20.3, plug_crypto 2.2.1, Bandit 1.14.1,
ThousandIsland 1.6.0, websock 0.5.3, websock_adapter 0.7.2, HPAX 1.1.0,
MIME 2.0.7, telemetry 1.4.2 and Jason 1.4.5. Both browser transports reproduced
the exception with ordinary HEEx and all six control cases passed. This is a
specific rendering-order reproduction, not a claim about other releases or
all navigation races.

## Phoenix long-poll channel leave acknowledgement

- **Audit:** does a test treat `Channel.leave().receive("ok", ...)` as proof that
  the server consumed `phx_leave` before disconnecting the socket?
- **Mechanism:** Phoenix 1.8.9's client marks the channel as leaving, sends its
  leave push, then synthesizes local `ok` when `canPush()` is false. LongPoll
  batches sends on a deferred timer; immediate socket disconnect can cancel that
  batch before any leave POST reaches the server. The root remains until normal
  transport inactivity or application teardown.
- **Mitigation:** keep the transport open through actual dispatch. Qualification
  can observe the normal LP POST containing `phx_leave` and its successful
  response, then disconnect and independently confirm server channel retirement.
  Do not increase teardown deadlines to hide an unsent leave.
- **Authority:** pinned Phoenix `assets/js/phoenix/channel.js::leave` and
  `assets/js/phoenix/longpoll.js::send/close`.
- **Test:** Tokenboard's `structural_browser.cjs` uses real browser transports on
  independent stock HEEx and DREAM; `liveview_wire.rs` checks actual final channel
  retirement and preserves the five-second complete Quit assertion.

## Graph traversal order

- **Audit:** does a graph example require one exact topological sequence when
  its API permits several valid orderings?
- **Mechanism:** OTP 29.0.5's `sofs:family_to_digraph/2` documentation example
  prints `[1,a,b,2,c,3,d]` from `digraph_utils:topsort/1`; DREAM prints
  `[2,c,3,1,a,b,d]`. Both include every vertex once and respect every edge.
  `topsort/1` promises a topological ordering, and its `revpostorder/1`
  traversal starts from `digraph:vertices/1`. That function uses `ets:select`
  and explicitly documents its order as unspecified.
- **Mitigation:** validate vertices and edge precedence in graph
  differentials. Preserve the upstream doctest's original recorded verdict
  and oracle, but classify this exact-sequence dependency under the existing
  undefined map and ETS order boundary.
- **Authority:** pinned `lib/stdlib/src/sofs.erl`'s `family_to_digraph/2`
  example, `digraph_utils.erl`'s `topsort/1` and `revpostorder/1`, and
  `digraph.erl`'s `vertices/1`.
- **Test:** `dream_digraph_sofs_diff` checks topology structurally instead of
  requiring OTP's ETS traversal sequence.

## Native-record atom order

- **Audit:** are native-record hashes or printed fields assumed to be
  independent of field-atom creation order, even when the ETF bytes agree?
- **Mechanism:** OTP 29.0.5 decodes definition-order fields into atom-index
  order, hashes every stored value and prints that internal order. ETF
  encoding restores definition order. With module `m`, record `r`, fields
  `[G,F,G,F]`, values `[11,22,33,44]` and unexported flags, fresh VMs give
  `phash2(T, 1 bsl 32)` values `3214062798` for F-before-G and `1653857239`
  for G-before-F, where F/G are `dream_native_record_dup_f` and
  `dream_native_record_dup_g`. Printing reverses the field groups; both
  engines preserve the original wire values and agree numerically.
- **Mitigation:** retain actual atom-conversion results and verify the calls
  remain in the compiled probe. Ignored `binary_to_atom/2` calls can disappear.
  Do not turn this OTP behavior into an excuse for cross-engine disagreement.
  Equal-key `qsort` order remains a pinned-build observation, not a C guarantee.
- **Authority:** pinned `external.c::record_compare` and `RECORD_EXT` decoding,
  `erl_utils.h::erts_cmp_flatmap_keys`, and
  `erl_term_hashing.c::make_hash2_helper`'s `RECORD_SUBTAG` walk.
- **Test:** `dream_portable_hash_diff` retains the controlled forward-order
  regression across GC, exact ETF bytes and printing. The reverse-order
  observation is separate manual qualification on identical record bytes.

## ETS match-spec compaction

### A global source rewrite can invalidate map invariants

- **Audit:** does a match-spec implementation treat numbered variables as
  syntax only where they bind, or reproduce OTP's conditional rewrite of the
  complete copied source term?
- **What bit us:** OTP 29.0.5 enters `match_compact` only when a recognized
  numbered variable in a match head has a final signed-wrapped index of at
  least 25. Once triggered, it builds one sorted dense mapping and recursively
  rewrites matching variable atoms across every clause's head, guards, and
  body. The rewrite reaches `{const, T}` payloads and map keys and values even
  though those locations do not bind a variable. OTP performs the rewrite in
  place. In a sufficiently large HAMT, OTP can retain the pre-rewrite hash
  after `select_replace` rewrites a key. A small flatmap can also retain
  duplicate keys when distinct source atoms normalize to the same label.
  Under head `'$25'`, the constant map
  `#{'$0' => zero, '$4294967296' => wrapped}` produces a map whose
  `map_size/1` is 2 and whose `maps:to_list/1` contains both
  `{'$0', zero}` and `{'$0', wrapped}`. Its ETF likewise contains the
  duplicate keys. This is an observable malformed-map result, not merely
  a formatting order difference.
- **Mitigation:** do not approximate this with a binding-only AST remap, and do
  not copy the stale-hash result as an ordinary parity target. Keep DREAM's
  compaction difference explicit until a bounded source-wide transformation
  can reproduce the grammar, trigger, aliases, and recursive rewrite while
  preserving DREAM's map invariants.
- **Authority:** OTP 29.0.5 `erts/emulator/beam/erl_db_util.c`, especially
  `db_is_variable`, `DMC_DEFAULT_SIZE`, `db_match_compile`, and the single
  `match_compact` implementation. A decisive probe uses head
  `'$2147483647'` and body `{const, '$4294967296'}`: compaction rewrites the
  body atom to `'$0'`. The large-HAMT observation is mechanism evidence, not a
  precise result contract or a DREAM target. The small-map control additionally
  checks `map_size/1`, `maps:to_list/1`, `maps:find/2`, and the complete ETF;
  a canonical map must not silently collapse those entries and claim parity.

## Tracing a function that OTP's own trace plumbing calls

### `lists:keyfind/3` reports calls made by trace control

- **Audit:** when a trace differential counts events for a `lists` function,
  does it distinguish workload calls from calls made by trace setup?
- **What bit us:** OTP's public `erlang:trace/3` and
  `erlang:trace_pattern/3` execute `ensure_tracer_module_loaded/2`, whose body
  calls `lists:keyfind(Flag, 1, FlagList)`. These are real Erlang calls, visible
  to tracing and call counting. With a `keyfind` pattern armed, enabling and
  disabling the process flag without a workload `keyfind` call produces one
  call event and a count of two. Adding a public `trace_pattern/3` call while
  tracing is enabled adds the `meta` lookup event and increments the count.
  Both events report `{erlang, ensure_tracer_module_loaded, 2}` as caller.
  DREAM runs the original public wrappers and preserves these observations.
- **Mitigation:** use `{message, {caller}}` to distinguish the wrapper's calls
  from the workload before interpreting event counts. Do not infer a second
  BIF dispatch from these events, and do not synthesize extra calls in a
  native control path to imitate them. The actual public wrapper owns them.
- **Authority:** OTP 29.0.5 `erts/preloaded/src/erlang.erl`,
  `ensure_tracer_module_loaded/2` and its public trace control call sites.
  `keysearch/3`, `keymember/3`, `member/2` and `reverse/2` do not gain events
  from this helper because it calls none of them. The committed
  `trace_events:trace_wrapper_calls/0` control observes the wrapper calls
  without invoking `keyfind/3` in its workload.

## Counting `send` trace events on a port

### The event count is per `do_send` ATTEMPT, and a dead port produces none

- **Audit:** when a trace differential counts `send` events for a port writer,
  does it assume one event per command, and does it know the port was still
  alive for all of them?
- **What bit us:** two independent surprises inside one probe, which together
  made a flood of 64 commands report 11 events and look like a DREAM defect
  in both directions at once. First, `do_send`'s whole port branch,
  `trace_send` included, sits under `if (pt)`, the `erts_port_lookup` result.
  A send to a port that has already exited takes neither the trace nor the
  command and still returns normally, so a probe whose port dies part-way
  through under-counts silently rather than raising. A port opened
  `{spawn, "cat > /dev/null"}` WITHOUT `out` does exactly that: it also reads
  the spawned shell's stdout, which reaches EOF part-way through a large
  flood, and the port exits `normal` mid-probe. Second, the surviving commands
  can report MORE events than commands, because `ERTS_PORT_OP_BUSY` means
  "nothing has been sent": `do_send` suspends the sender and returns
  `SEND_YIELD`, `erl_send` turns that
  into `ERTS_BIF_PREP_YIELD2(BIF_send_2, p, to, msg)`, and the resumed process
  re-enters `send_2` at the top, reaching `trace_send` again for the same
  command. The count is `commands + suspensions`, and the suspension count is
  load-dependent.
- **Mitigation:** open the port `out` when the child produces no output, and
  assert the port is still connected at the end of the flood rather than
  trusting the command count. Compare the invariant `events == commands +
  suspensions` (reading suspensions from a `system_monitor` `busy_port`
  subscription) rather than an absolute event count, and do not build back
  pressure out of a child that drains from the first byte: with a fast reader
  the driver queue may never clear its high watermark at all, so the probe
  measures the non-busy path while appearing to measure the busy one. A child
  that sleeps before it starts reading suspends the writer deterministically.
- **Authority:** OTP 29.0.5 `erts/emulator/beam/bif.c`, `do_send`'s
  `port_common` label (the `if (pt)` guard, the `trace_send(p, portid, msg)`
  call above `erts_port_command`, and the `ERTS_PORT_OP_BUSY` versus
  `ERTS_PORT_OP_BUSY_SCHEDULED` arms) and `erl_send`'s `SEND_YIELD` case.
  `ERTS_PORT_OP_BUSY_SCHEDULED` yields WITHOUT re-running `do_send`
  (`SEND_YIELD_RETURN` -> `ERTS_BIF_PREP_YIELD_RETURN`), so only the
  nothing-was-sent answer duplicates the event.

## Classic TCP descriptor replacement and CONNECT

- **Audit:** does an output-ready callback after FDOPEN belong to the current
  descriptor, and does a successful CONNECT reply prove it has a peer?
- **Mechanism:** OTP 29.0.5 FDOPEN replaces the current descriptor without
  withdrawing previously selected events. In Connecting state, ready_output
  checks SO_ERROR on the current descriptor without comparing the event's
  descriptor or requiring peername to succeed. An old writable event can
  therefore complete the original CONNECT token with `ok` while peername on
  the current descriptor still returns `enotconn`. The same current-role
  dispatch applies to the one driver alarm. CONNECT infinity leaves an earlier
  finite busy-send alarm intact; its expiry in Connecting completes the
  CONNECT reference with timeout instead of replying to the old send caller.
  For a borrowed PREBOUND descriptor, `tcp_desc_close` clears logical input and
  output, while `erl_inet_close` withdraws current interest but retains the
  descriptor and Connected state. A passive timeout-close can therefore be
  followed by another send on the same Port.
  LINGER_ZERO also belongs to the original driver lifetime. SETOPTS authors
  that flag independently of the kernel option, and FDOPEN preserves it. A
  replacement donor can report zero SO_LINGER while the wrapper still flushes
  its accepted queue according to its earlier normal flush disposition.
  Original `kill` also bypasses flushing even though both link and monitor
  fanout receive `killed`. Supplying literal `killed` does not bypass it.
  The driver disposition must retain the original cause separately from the
  visible reason; DOWN still precedes completion of ordinary flushing.
  The Closing Port remains in `ports/0` and answers scheduled `port_info`
  while that queue is pending, although new commands fail. Scheduler EXITING
  forces the query onto its original Port task; the callback can read Closing
  until actual termination removes the descriptor.
- **Mitigation:** retain actual selected events across replacement and dispatch
  their callbacks through the current driver state. Do not reinterpret a
  successful callback by adding a peername check. A queued TCP write alone is
  not a stable unready witness: acknowledgements can make it writable before
  the remote application reads.
- **Authority:** pinned OTP 29.0.5 `inet_drv.c`, `inet_ctl_fdopen`,
  `tcp_inet_output`'s Connecting branch, `TCP_REQ_CONNECT`,
  `tcp_inet_timeout`, `add_multi_timer`, `tcp_inet_send_timeout`,
  `tcp_desc_close`, `erl_inet_close`, `inet_set_opts`'s LINGER option,
  `tcp_inet_copy`, and `tcp_inet_flush`; `io.c`'s `erts_deliver_port_exit`
  retains original `kill` for its flush/terminate decision after fanout.
  `erl_port_task.h` includes scheduler EXITING in forced operation scheduling,
  and `io.c::port_sig_info` retains the scheduled Closing observation.
- **Test:** `classic_descriptor_lifecycle:connect_output/0` uses a bounded Unix
  stream write and varies only whether its peer drains it. A fresh IPv4
  CONNECT on the same Port times out with the old event unready, but returns
  `ok` with peername still `enotconn` when that old event becomes writable.
  Cleanup restores the donor before retiring the Port and checks donor
  survival independently of queued-output flushing. The same fixture's
  `connect_inherited_alarm/0` establishes a real busy-send alarm before FDOPEN
  and infinite CONNECT, then checks the exact CONNECT ref, pending former
  send ref, cleared queue and donor survival through teardown. Its
  `timeout_close/0` control checks the retained descriptor and status, then
  same-Port reuse with an exact physical prefix and marker that excludes the
  discarded logical tail, followed by donor reuse after wrapper close.
  Its `linger_flush/0` control authors normal flush before replacement with
  a zero-linger donor, requires every accepted byte after wrapper close, and
  checks both donors independently.
  The owned `kill_flush/0` control compares original `kill` and literal
  `killed`, requiring physical-prefix versus full-output EOF while both link
  and monitor reasons remain `killed`.
  Its `closing_flush/0` control checks pending listing, metadata and exact
  queue size after those messages, command refusal, then complete accepted
  output and peer EOF before final listing and info absence.

## Modern socket counters

### AF_LOCAL descriptors appear under `num_dinet6` in OTP 29.0.1

- **Audit:** when implementing or interpreting `socket:info()` counters, does
  AF_LOCAL change `num_dlocal`, or the counter the pinned OTP actually changes?
- **What bit us:** the obvious implementation increments `num_dlocal`, but
  OTP 29.0.1's `esock_inc_socket` and `esock_dec_socket` AF_LOCAL branches both
  target `data.numDomainInet6`. The renderer maps the named fields correctly;
  the typo is in descriptor lifecycle accounting.
- **Mitigation:** preserve the pinned `{num_dlocal, num_dinet6}` delta of
  `{0, 1}` while a local descriptor is live, and `{0, 0}` after close. Keep the
  behavior linked to the upstream issue register and revisit it only with a
  deliberate supported-OTP bump or an upstream fix.
- **Test:** the modern Unix-stream differential measures counter deltas around
  a single local open/close instead of asserting process-global absolute
  values.

## Modern socket string-valued options

### A binary value for `bindtodevice` or `congestion` is measured past its end

- **Audit:** when an option takes a string, does the runtime you are matching
  bound the value by the binary's length or by a NUL scan? If it scans, a
  binary value has no stable answer and cannot be an oracle.
- **What bit us:** OTP 29.0.5's `esock_setopt_str_opt` measures a binary value
  with `esock_strnlen(bin.data, max - 1)` and never reads `bin.size`. An
  `ErlNifBinary` is not NUL-terminated, so
  `socket:setopt(S, {socket, bindtodevice}, <<"lo">>)` answers `ok` on one run
  and `{error, enodev}` on another, and `<<"">>` answers `{error, enodev}`
  where `""` answers `ok`. The charlist branch is bounded and correct.
- **Mitigation:** DREAM truncates at the first NUL inside the binary's own
  bytes and at `max - 1`, matching what the charlist branch produces for the
  same characters. Binary-valued string options are therefore left out of the
  option-table differential; the charlist form and the getter are locked. See
  the [upstream issue](upstream-issues.md#otp-esock-setopt-str-opt-binary-overread).
- **Test:** the option-table differential writes `bindtodevice` and
  `congestion` as charlists only, and reads both back.

### `SO_BINDTODEVICE` needs `CAP_NET_RAW` only to *re*bind

- **Audit:** an option whose first write succeeds and whose second fails is not
  necessarily flaky. Check whether the kernel's permission test is conditional
  on current state.
- **What bit us:** Linux's `sock_bindtoindex_locked` tests
  `sk->sk_bound_dev_if && !ns_capable(..., CAP_NET_RAW)`, so an unprivileged
  process may bind an unbound socket to a device once and gets `EPERM` for
  every write after that. A probe that writes the option twice therefore reads
  `[ok, {error, eperm}]` and is stable, not intermittent.
- **Mitigation:** none needed; both engines take the same syscall path and
  agree. Worth knowing before deleting the second write as "flaky".
- **Test:** the option-table differential writes it twice deliberately.

## Modern socket ancillary data read back as an option

### `getopt({ip, pktoptions})` reports a numeric control-message level where `recvmsg` reports an atom

- **Audit:** are you matching `#{level := ip}` on the control messages
  `socket:getopt(S, {ip, pktoptions})` returns, because that is what
  `socket:recvmsg/1,2,3,4,5` gives you for the same messages? It will not
  match.
- **What bit us:** the two results are built by different code.
  `esock_getopt_pktoptions` encodes the level with `esock_encode_level`, which
  names only `SOL_SOCKET` and returns the raw protocol number otherwise, and
  the result is handed back without the
  `prim_socket:decode_control_messages/1` pass that maps a `recvmsg` result's
  numeric levels to atoms. The same `IP_PKTINFO` message is
  `#{level => ip, type => pktinfo, ...}` out of `recvmsg` and
  `#{level => 0, type => pktinfo, ...}` out of `getopt`. `cmsg_recv()`
  declares the atom for both.
- **Mitigation:** DREAM reproduces the numeric level, because it is the
  observable behaviour on the pinned OTP. Match on `type` and treat `level` as
  `level() | integer()`, which is what `msg_data_recv()`'s own `ctrl` type
  already allows for an unrecognised level.
- **Test:** the structured IPv4 option differential compares the whole
  `getopt({ip, pktoptions})` result against live OTP, levels included. See the
  [upstream issue](upstream-issues.md#otp-ip-pktoptions-type-and-level), which
  also covers `{ip, pktoptions}` being missing from the `socket_option()` type
  that names the unsupported `{ipv6, pktoptions}` instead.

### An IPv4 multicast filter is refused until the socket has joined the group

- **Audit:** is a `{ip, msfilter}` write answering `{error, einval}` and being
  read as a malformed request?
- **What bit us:** `IP_MSFILTER` updates the source filter *of an existing
  membership*. On a socket that has not run `{ip, add_membership}` for the
  group, the kernel has no filter to update and refuses every well-formed
  request with `EINVAL`, which is the same answer a decoded-but-invalid struct
  would get. The atom `null` is refused for a different reason: OTP passes
  `NULL` with length zero, which is shorter than `IP_MSFILTER_SIZE(0)`.
- **Mitigation:** none needed; both engines take the same syscall path. Bind,
  join, then filter when you want to see it succeed.
- **Test:** the structured IPv4 option differential probes both the unjoined
  and the bound-and-joined socket, because the unjoined answer is the one a
  caller meets first.

## Modern socket address validation

### `socket:connect/2,3` reports `einval` where every other entry point reports `{invalid, sockaddr}`

- **Audit:** when a `sockaddr()` map is malformed in its *address* rather than
  in its keys, does the entry point you are matching report the structured
  error or the syscall's errno? The answer is not the same for all of them.
- **What bit us:** OTP 29.0.5's `nif_connect` sets the structured error on a
  decode failure and then overwrites it, connecting with the address the failed
  decode left behind, so `socket:connect(S, #{family => inet, addr =>
  not_an_addr, port => 9})` answers `{error, einval}` while `bind/2`,
  `sendto/4`, and the multi-address `connectx` branch all answer
  `{error, {invalid, {sockaddr, SockAddr}}}` for the same map. Reading any one
  of those as the general rule gets the others wrong.
- **Mitigation:** DREAM reports the structured error from every entry point,
  including `connect`, which is the shape `prim_socket:do_connect/4` is written
  to render and the only self-consistent answer. Recorded as a deliberate
  deviation on a malformed input rather than matched, because the pinned
  behavior comes from reading an address the decoder did not fill in. See the
  [upstream issue](upstream-issues.md#otp-nif-connect-sockaddr-decode-fallthrough).
- **Test:** the sockaddr validation differential asserts the structured error
  for `bind`, `sendto`, `sendmsg`, and `sendmmsg`, and leaves `connect`'s
  malformed-address row out of the oracle rather than locking the upstream
  defect.

## Receiving an `AF_UNIX` source address through `nix`

### `nix`'s `SockaddrStorage` silently loses a `recvmsg` `msg_name`

- **Audit:** when a `recvmsg(2)` wrapper hands back an address type that can
  hold any family, does that type's length bookkeeping survive being received
  into? On `AF_UNIX` the answer decides whether a datagram's sender is
  reported at all.
- **What bit us:** `nix::sys::socket::recvmsg::<SockaddrStorage>` receives the
  address into a `MaybeUninit` and then calls `SockaddrLike::set_length` with
  the kernel's `msg_namelen`. `SockaddrStorage::set_length` reaches the
  `AF_UNIX` length field through `as_unix_addr_mut`, whose sanity check *reads*
  the very length it is about to write, which is still uninitialised. The check
  usually fails, `set_length` returns an error the caller ignores, and the
  later `as_unix_addr()` refuses the address for the same reason. The result
  is that a `msg_name` the kernel really did fill (`strace` shows
  `msg_namelen=128 => 17` with the sender's `sun_path`) decodes as "no source
  address". The inet families are unaffected: their lengths are static.
- **Mitigation:** choose the concrete address type per family.
  `recvmsg::<UnixAddr>` writes `sun_len` directly and decodes correctly, so
  DREAM's modern datagram receive picks `UnixAddr` for the local domain and
  `SockaddrStorage` otherwise.
- **Test:** `dream_socket_local_datagram_diff` reads a local datagram's source
  address back and compares it to OTP's; the failure mode is an
  address-less receive reported as `{error, einval}`, not a wrong address.
- **Real upstream bug?** Yes, in `nix` rather than OTP: reading an
  uninitialised field to validate the write that initialises it. Worth
  reporting if it survives a check against `nix` main.

## Mutable local identity and ordered collections

### Starting distribution can invalidate retained pid key order

- **Audit:** does an internal pid's order relative to retained External pids
  stay cached in a flat map, tree, registry, or range index while
  `net_kernel:start` or `net_kernel:stop` changes the internal pid's resolved
  node name?
- **What bit us:** OTP internal pids follow mutable `erts_this_node`. A
  pinned-OTP probe built a two-key flat map and ETS `ordered_set` while a local
  `nonode@nohost` pid sorted after a retained external `mnode` pid, then started
  distribution as `anode`, reversing the live comparison. The flat map kept
  its old `maps:to_list/1` order and both lookups worked, but rebuilding those
  same pairs produced a map unequal to the original. The `ordered_set` kept its
  old traversal order; lookup of the internal key worked, while lookup of the
  still-enumerated external key returned `[]`.
- **Exact flat-map observations:** before activation the stored order is
  `[External, Internal]`, both `maps:find/2` calls succeed, and reconstruction
  is both `=:=` and `==`. After the live comparison reverses, the stored order
  and both finds remain unchanged, while reconstruction is neither `=:=` nor
  `==`. `maps:update/3` and `maps:put/3` still update either retained key
  without reordering it, and `maps:remove/2` removes either key. A full
  `net_kernel:stop/0` restores the original comparison and reconstruction
  results; restarting restores the activated results.
- **Exact `ordered_set` observations:** before activation the traversal is
  `[External, Internal]`; both lookups succeed; `first/1` and `last/1` return
  External and Internal; `next(Internal)` is end-of-table,
  `next(External)` is Internal, `prev(Internal)` is External, and
  `prev(External)` is end-of-table. After activation the stored traversal and
  endpoints remain, but External lookup fails, both `next` calls return
  end-of-table, and only `prev(Internal)` still reaches External. Updating the
  Internal row succeeds; updating External returns `false`. Deleting Internal
  removes it. Deleting External returns `true`, as `ets:delete/2` ordinarily
  does, but leaves its row in the table because the changed comparison cannot
  route to it. A chunked select of one object leaves the table's traversal
  cursor on the object after the one it returned, so after a forward chunk
  `prev(External)` reaches Internal, a continuation after External reaches
  Internal only once `prev(Internal)` has moved the cursor back onto External,
  and reverse continuations alternate between the two keys indefinitely. A
  full stop restores the preactivation behavior.
- **Exact `global` observations:** `global` is the relevant OTP registry here,
  because its public name type is an arbitrary Erlang term. Its `global_names`
  table is an ETS `set`, not an ordered collection, and
  `registered_names/0` uses an unordered select. The probe therefore sorts
  only its own semantic name labels instead of pinning enumeration order. Its
  retained Internal- and External-pid names remain enumerable and findable
  through activation, stop, and restart; re-registration changes the expected
  owner and unregistering either name removes it. Use a distinct owner pid for
  every name because `global` normally rejects registering one pid under
  multiple names.
- **Exact Mnesia observation:** a disc-less Mnesia RAM `ordered_set` created at
  `nonode@nohost` is an ETS `ordered_set` underneath, but public Mnesia access
  records that node atom in `{Table, where_to_read}`. Activation changes
  `node()` without rebinding the stored read location. Public lookup and
  traversal therefore abort as `no_exists`, while dirty writes and deletes do
  not return within the probe's one-second operation bound because commit
  routing still targets the stale node. Stop restores the original
  `nonode@nohost` location and access; restart loses access again. Do not
  bypass this boundary with the named ETS table or `mnesia:ets/1` and describe
  the result as Mnesia behavior.
- **Restart observation:** every distributed creation in the pinned probe is
  at least `4`; stop returns creation to `0`; and a same-name restart while an
  encoded pid from the prior incarnation remains live chooses a different
  creation. The retained Internal pid keeps the same `phash2` across all
  transitions. After restart it has the same visible node name as the old
  External pid but remains unequal under both `=:=` and `==`; the old External
  pid sorts first.
- **DREAM behavior:** DREAM's flat maps preserve their physical enumeration
  across identity changes, and equality, ordering, and hashing consume those
  retained slots. Rebuilding under the new visible order is therefore neither
  `=:=` nor `==` to the retained map, matching OTP. Its ETS `ordered_set` uses
  a private AVL that retains physical topology and the observable traversal
  cursor across identity lifecycle changes. Neither structure silently
  rebuilds its observable storage. Focused flat-map and ordered-set lifecycle
  regressions are active.
- **Related activation rule:** OTP `setnode_2` raises creations below `4` and
  increments past every referenced external `(node, creation)`. That prevents
  activation from changing equality as well as order. DREAM must hold the same
  live external-node lease across retained pid, port, and reference carriers as
  well as live distribution peer/node entries. DREAM's `FunClosure` retains a
  normalized init-pid provenance anchor, so that anchor must not release a
  lease prematurely. Do not infer the retained numbers from OTP's
  `NEW_FUN_EXT` decoder: as described below, OTP validates and discards that
  wire field.
- **Mitigation and proof:**
  `dream_identity_order_lifecycle_diff` runs one compiled escript against the
  pinned runtime with a private EPMD and projects runtime identities and
  registry owners to stable labels. Its active OTP characterization pins the
  flat-map, ETS, `global`, Mnesia, stop, and restart observations above. The
  Mnesia schema is RAM-only, its configured directory is isolated in
  harness-owned scratch, and every access has a hard bound so stale routing
  cannot wedge the oracle. Dynamic `net_kernel:start/1` now works through the
  VM-owned lifecycle bridge, including stop/reset and same-name restart.
  Focused DREAM regressions actively cover lifecycle-stale flat maps and ETS
  ordered sets. The strict aggregate remains ignored because its original
  one-second Mnesia operation bounds exceed the outer DREAM runtime bound. A
  shorter diagnostic bound completes and confirms the projected `global` and
  Mnesia results match OTP; the remaining timing/runtime path must be fixed
  without weakening the oracle. Repeated creation collisions and last-carrier
  release remain required before selecting a DREAM data structure.
  Keep known-source cross-VM values External even on an exact visible match.
  Run the characterization and the pending direct comparison with:

  ```bash
  cargo test -p dreamvm-cli --test dream_identity_order_lifecycle_diff \
    pinned_otp_29_mutable_identity_ordering_characterization -- --exact
  cargo test -p dreamvm-cli --test dream_identity_order_lifecycle_diff \
    dream_identity_ordering_aggregate_replay_requires_global_and_mnesia_support \
    -- --ignored --exact
  ```
- **Upstream status:** [reduced for reporting](upstream-issues.md#otp-internal-identity-ordered-collections).
- **Authority:** exact installed OTP 29.0.1 probes. Source reading used the
  local OTP-29.0 checkout and cross-checked the identity-relevant paths against
  official OTP-29.0.1 source. OTP-29.0.1 does change
  `utils.c::erts_cmp_compound` for an unrelated `RECORD_VALUE_PAIR` stack-pop
  fix; the identity comparison path used here is unchanged. The relevant
  authority is `erl_term.h`'s internal/external identity representation;
  `utils.c::erts_cmp_compound`'s pid comparison path;
  `erl_map.c::{erts_maps_get,erts_maps_update,erts_maps_take,erts_maps_put}`;
  `erl_db_tree.c::{find_node,find_next,find_prev}`; `dist.c::setnode_2`;
  `erl_node_tables.c::erts_set_this_node`; `global.erl`'s `global_names`
  lifecycle and public name operations; `mnesia_loader.erl`'s RAM table
  construction; and `mnesia.erl`'s `dirty_rpc/4` and `do_dirty_rpc/5`
  read-location routing.

### `NEW_FUN_EXT`'s creator pid is validated and discarded

- **Audit:** does a decoder treat the creator pid inside `NEW_FUN_EXT` as a
  retained OTP fun-identity field, or assume it is the process that formed the
  closure?
- **What bit us:** OTP 29's encoder writes `erts_init_process_id`, not the
  calling process, into every local `NEW_FUN_EXT`. Its decoder recursively
  decodes the creator, requires it to be a pid, and then discards it.
  `fun_info(Fun, pid)` likewise reports `erts_init_process_id` for every local
  fun. Consequently, changing a valid encoded creator to a stale or
  foreign-node pid does not change the decoded fun or its reported pid. An
  oversized exact-current creator still makes `binary_to_term/1` raise
  `badarg`, because `dec_pid` applies internal pid bounds before the field is
  discarded.
- **DREAM behavior:** ADR 0040's Internal/External pid, port, and reference
  wrappers and exact-current classification are implemented. Local closures
  retain only a provenance-bearing init-pid anchor. Direct and generic
  encoders normalize its numbers to `(0, 0)`; VM-bound decoders validate the
  supplied pid before replacing it with the receiving VM's init identity.
  `fun_info(Fun, pid)` reports the same init pid. The discarded wire field does
  not participate in fun equality, ordering, or hashing.
- **Mitigation and proof:** `dream_identity_provenance_lifecycle_diff` runs a
  compiled companion escript against pinned OTP 29.0.1. Alongside pid, port,
  and reference exact-current/stale/foreign cases, it proves creator erasure and
  oversized exact-current rejection without reporting raw identities, node
  names, creations, host names, hashes, or port IDs. A focused active DREAM
  replay covers pid/reference exact-current decode, stop, stale decode, and
  same-name restart against pinned OTP. The active aggregate replay owns one
  harmless `/bin/cat` port, retains it through stop and same-name restart, and
  certifies the complete pid/port/reference/local-fun report unchanged on
  pinned OTP and DREAM.
- **Authority:** OTP 29
  `erts/emulator/beam/external.c::{enc_term,dec_term}` (`FUN_DEF` and
  `NEW_FUN_EXT`) and
  `erts/emulator/beam/erl_bif_info.c::fun_info_2`.
- **Test:**

  ```bash
  cargo test -p dreamvm-cli \
    --test dream_identity_provenance_lifecycle_diff \
    pinned_otp_29_identity_provenance_lifecycle_characterization -- --exact
  cargo test -p dreamvm-cli \
    --test dream_identity_provenance_lifecycle_diff \
    dream_identity_provenance_core_lifecycle_matches_pinned_otp -- --exact
  cargo test -p dreamvm-cli \
    --test dream_identity_provenance_lifecycle_diff \
    dream_identity_provenance_aggregate_lifecycle_matches_pinned_otp -- --exact
  ```

## Native APIs with status and output values

### Rustler's subbinary "view" copies through OTP's small-binary threshold

- **Audit:** does a Rustler-compatible `Binary::make_subbinary` implementation
  share every checked slice because Rustler describes the method as a
  non-copying view?
- **What bit us:** Rustler 0.37.4 checks `offset + length`, then delegates to
  `enif_make_sub_binary`. ERTS routes that call through
  `erts_build_sub_bitstring`, which copies values through
  `ERL_ONHEAP_BINARY_LIMIT` (64 bytes) into heap storage and retains the
  original `BinRef` only for larger values. The source-level method is a view,
  but its observable backing retention has a size threshold.
- **DREAM behavior:** checked whole-byte subranges use independent storage at
  `0..=64` bytes and a private rooted `Arc<[u8]>` window above 64. Nested large
  views retain the original root. A whole-byte value at an unaligned bit offset
  is still a binary: DREAM exposes repacked canonical bytes but retains its
  original root above 64, matching ERTS's otherwise easy-to-miss behavior.
  Rustler's checked subbinary helper and `erlang:binary_part/{2,3}` both use
  this path. Partial-byte extraction uses the same threshold in bits:
  `0..=512` copies, while larger values retain their root.
  `erlang:split_binary/2` accepts those partial bitstrings and applies the rule
  independently to each half.
  `binary:referenced_byte_size/1` exposes the choice; `binary:copy/1` releases a
  retained parent deliberately. Despite its public `binary()` spec,
  `referenced_byte_size/1` accepts partial bitstrings too, flooring the
  complete-byte count for a small value. The unsafe unchecked Rustler method
  remains declined.
- **Mitigation and proof:** keep same-source stock/shim coverage at
  `0/1/64/65/128`, including nested and unaligned whole-byte views plus the copy
  escape. Keep the BEAM differential projection `{64,1024}` for 64- and
  65-byte `binary_part` results from a 1024-byte parent, plus the bit-precise
  ownership projection
  `{63,1024,0,1024,1,505,63,1024,1024,64,1024}`. Test patterned
  content, overflow/bounds errors, source drop, destination copy, matching,
  and ETF separately so representation parity does not hide a value or
  lifetime bug.
- **Authority:** Rustler 0.37.4
  `src/types/binary.rs::Binary::make_subbinary`; pinned OTP
  `erl_nif.c::enif_make_sub_binary`, `erl_bits.c::erts_build_sub_bitstring`,
  and `erl_bits.h::ERL_ONHEAP_BINARY_LIMIT`.

### Rustler's safe resource-binary selector lifetime is too weak

- **Audit:** can a closure passed to a safe
  `ResourceArc::make_binary` return unrelated captured storage instead of a
  slice borrowed from the resource?
- **What bit us:** Rustler 0.37.4 declares separate method lifetime `'a` and
  requires only `F: FnOnce(&'a T) -> &'a [u8]`. The caller can select a short
  `'a`, so the closure may ignore `T` and return a captured local slice that
  lives for that call. ERTS then builds a resource binary whose pointer is
  retained with the resource allocation even though the pointed-to storage is
  not owned by that resource. The signature therefore does not enforce the
  safety property claimed by the method.
- **DREAM behavior:** the shim strengthens the safe method to
  `F: for<'a> FnOnce(&'a T) -> &'a [u8]`. The selector must produce a valid
  slice for every possible borrow lifetime, which admits fields, interior
  ranges, empty ranges, and static bytes while rejecting unrelated captured
  locals. `make_binary_unsafe` remains absent under DREAM's safe-Rust policy.
- **Mitigation and proof:** keep the external compile-pass coverage for
  resource fields and the compile-fail case for an unrelated captured slice.
  Retain runtime coverage for selected windows, owner lifetime, selector panic,
  exact VM/generation decoding, and copied versus retained derived views.
  Portable Rustler code should select bytes owned by the resource even when
  compiling against an upstream version whose signature accepts more.
- **Authority:** Rustler 0.37.4
  `src/resource/arc.rs::ResourceArc::make_binary` and
  `make_binary_unsafe`; pinned OTP
  `erts/emulator/beam/erl_nif.c::enif_make_resource_binary`.

### `ResourceArc::new` has no supported initialization behavior

- **Audit:** does a Rustler compatibility layer let a module initialization
  callback inherit ordinary-call resource allocation authority?
- **What bit us:** Rustler 0.37.4's `ResourceArc::new` unconditionally calls
  `enif_alloc_resource`. OTP's ERTS source has an internal checked-build
  assertion that the resource type already has its committed owner links and
  marks the call "not allowed in load/upgrade"; upstream defines no supported
  result. The safe-looking Rust constructor does not guard this context itself,
  and Rustler 0.37 exposes no upgrade callback.
- **DREAM behavior:** its load callback may register resource types but may not
  allocate them. The shim masks any outer normal-call capability; an attempted
  constructor marks a sticky initialization violation before panicking, so user
  `catch_unwind` cannot bypass the load veto. The rejection publishes no
  candidate set and drops the payload once.
- **Mitigation and proof:** keep allocation authority exclusive to normal calls
  for an exact committed generation. Use the focused shim rejection test and
  source verification rather than running undefined, assertion-protected
  behavior as a stock-runtime oracle. Same-VM abort/retry remains covered by
  `aborted_resource_registration_does_not_leak_a_searchable_type` in the code
  server lifecycle tests.
- **Authority:** Rustler 0.37.4 `src/resource/arc.rs::ResourceArc::new`; pinned
  OTP `erts/emulator/beam/erl_nif.c::enif_alloc_resource`; OTP ERTS NIF
  reference, resource-object lifecycle section.

### `erts_active_export_entry` does not mean "currently loaded function"

- **Audit:** does a safe `EXPORT_EXT` decoder treat OTP's
  `erts_active_export_entry(M,F,A)` as a simple loaded/exported-function test?
- **What bit us:** the function delegates to `erts_find_export_entry` at the
  active code index. That export table can contain an inactive error-handler
  entry introduced by imports or code staging, even when
  `function_exported(M,F,A)` is false. A trusted NIF decode can build a staging
  stub, but pinned OTP does not make that stub immediately visible to the next
  safe decode.
- **DREAM behavior:** the safe ETF path reads a separate per-VM active
  export-entry table. Trusted decode stages in wire order; successful
  code-index flips promote, while callability stays in the ordinary export
  registry. Imports, `on_load`, delete, purge, and late semantic failure follow
  the probed OTP lifecycle.
- **Mitigation and proof:** pre-admit unique module/function atoms separately,
  then pin safe-before `None`, trusted success, and immediate safe-after `None`
  in the stock-Rustler/DREAM oracle. Test loaded-import and staging entries
  separately; the same-source load-callback probe confirms post-commit
  visibility.
- **Authority:** pinned OTP `external.c:4985-5022`, `export.h:175-183`, and
  `export.c::erts_find_export_entry`.

### `EXPORT_EXT` has two observable arities after a wide decode

- **Audit:** does an ETF implementation assume `EXPORT_EXT` must carry an
  integer in `0..=255`, or use one arity field for both MFA identity and the
  callable fun header?
- **What bit us:** pinned 64-bit OTP accepts any decoded non-negative small
  integer, truncates it to `u32` in the stored MFA, and stores only that
  value's low byte in the fun header. Decoding arity 256 therefore displays
  and re-encodes `m:f/256`, while `fun_info(F, arity)`, `fun_info_mfa(F)`, and
  `is_function(F, 0)` report or match arity zero.
- **DREAM behavior:** keep the retained MFA arity as `u32` and derive the
  callable low byte at introspection and arity-test boundaries. The direct ETF
  encoder preserves the retained MFA. The generic `erly_etf::Export` bridge is
  narrower (`u8`) and rejects this edge instead of silently changing it.
- **Mitigation and proof:** the direct codec covers the small-integer boundary,
  truncation, re-encoding, and low-byte introspection. The same-source ported
  Rustler probe decodes arity 256 on stock OTP and DREAM.
- **Precise limitation:** invoking such a malformed high-arity fun is not a
  supported execution contract. The pinned checked OTP build itself emitted
  an internal `size_object: bad tag` failure while calling one; DREAM should
  fail gracefully, not build special execution machinery around that result.
- **Authority:** pinned OTP `external.c` `EXPORT_EXT` decode/encode and
  `erl_fun.h` fun-header arity accessors, verified with the checked OTP oracle.

### Fixed-length digest contexts reach both crypto XOF finalizers

- **Audit:** does an XOF finalization path assume the algorithm must be a XOF
  (`shake128` / `shake256`) and reject every fixed-length digest context?
- **What bit us:** DREAM raised `error:badarg` for every non-XOF atom, with a
  comment calling OTP's behaviour undefined. It is not. `hash_xof_nif` resolves
  the atom through the same `get_digest_type` table `crypto:hash/2` uses, so
  `crypto:hash_xof(sha256, <<"abc">>, 256)` returns exactly
  `crypto:hash(sha256, <<"abc">>)`. Confirmed on the pinned OTP for `sha`,
  `sha256`, `sha512`, `sha3_256`, `md5`, `ripemd160`, `sm3`, and `blake2b`. A
  program that calls it that way worked on OTP and crashed on DREAM. A state
  created by `crypto:hash_init/1` reaches the same provider behavior through
  the streaming `hash_final_xof_nif` path.
- **The other two lengths:** below the digest length the call fails with
  `error:{error, #{...}, "Low-level call EVP_DigestFinalXOF failed"}`. Above
  it, OTP succeeds and returns the digest followed by uninitialized heap
  memory, which is a real upstream bug and is
  [in the issue register](upstream-issues.md#otp-crypto-hash-xof-uninitialized-tail).
- **Mitigation:** accept a fixed-length context at exactly its own digest
  length. Preserve the provider's structured low-level failure below that
  width, and use the same failure as the safe over-length refusal rather than
  reproducing the memory exposure.
- **Real upstream bug?** Yes, for the over-length case only.
- **Test:** `hash_xof_accepts_a_fixed_length_digest_at_its_own_length` and
  `hash_xof_refuses_a_fixed_length_digest_at_any_other_length` in
  `crates/dreamvm-bif-crypto/src/hash.rs`, plus the `hash_xof_sha256_abc_256bits`,
  `hash_xof_md5_abc_128bits`, and `hash_xof_sha3_256_abc_256bits` entries in the
  committed crypto oracle.

### OTP zstd boolean parameter reads return the status, not the value

- **Audit:** when mirroring a native API that returns status and writes through
  an output pointer, are the public result and the status being kept separate?
- **What bit us:** OTP's `get_compress_parameter_nif` returns the successful
  libzstd status code for boolean parameters. Zero becomes `false`, regardless
  of the value written through the output pointer.
- **DREAM behavior:** match OTP 29 at the BEAM-visible boundary so existing
  `zstd.beam` observes `false`. Keep the reason next to the implementation; do
  not "simplify" it into returning DREAM's tracked value until the supported
  OTP contract changes.
- **Mitigation and proof:** `dreamvm-bif-zstd` tracks set values for the other
  parameter kinds and deliberately returns `false` for flags.
  `dream_get_parameter_matches_otp_29` pins the behavior.
- **Upstream status:** [noted for reporting](upstream-issues.md#otp-zstd-boolean-parameter-readback).

## Classic inet driver options

### A successful IPv6 `multicast_if` call does not prove the descriptor changed

- **Audit:** are you treating `inet:setopts(Socket, [{multicast_if, Index}])`
  returning `ok` as evidence that `IPV6_MULTICAST_IF` changed?
- **What bit us:** pinned `inet_drv` converts the interface index with
  `htonl`, although the IPv6 socket option takes a host-order integer, and does
  not propagate the resulting host error. The public call can succeed while
  the descriptor remains on interface zero.
- **DREAM behavior:** preserve the pinned BEAM-visible result, but use the raw
  socket option to test descriptor state. Do not reuse the IPv4 address
  conversion for IPv6 interface indices.
- **Mitigation and proof:** the IPv6 multicast differential compares the
  public results and raw `{raw, 41, 17, 4}` read on little-endian Linux. The
  direct resource test verifies the same descriptor contract.
- **Upstream status:** [noted for reporting](upstream-issues.md#otp-inet-ipv6-multicast-if-write).

### The named IPv4/IPv6 `multicast_if` getter is not usable as an oracle

- **Audit:** are you using `inet:getopts(Socket, [multicast_if])` to establish
  expected IPv4/IPv6 descriptor state or to generate a stable fixture?
- **What bit us:** the classic driver's special result shape needs both a
  family and an interface value. Its buffer-growth macro resets the write
  pointer, leaving the returned value slot untouched and writing the interface
  beyond the returned range.
- **DREAM behavior:** do not fabricate the resulting bytes or freeze them into
  a differential fixture. Query raw `IPV6_MULTICAST_IF` when the descriptor is
  the subject of the test; keep malformed public input behavior covered
  separately.
- **Mitigation and proof:** `dream_inet_udp_ipv6_multicast_diff` uses the raw
  getter, and the inet crate scope states why the named getter is excluded.
- **Upstream status:** [noted for reporting](upstream-issues.md#otp-inet-ipv6-multicast-if-read).

### `gen_tcp:recv/2,3` length wraps as a signed 32-bit integer

- **Audit:** does a test or caller pass a `Length` of 2^31 or larger to `gen_tcp:recv/2,3`
  expecting validation to reject it or treat it as a 64-bit byte count?
- **What bit us:** in OTP (`prim_inet.erl` line 821 and `inet_drv.c` line 12289),
  `Length` is encoded as `?int32(Length)` and parsed in C with `get_int32(buf)` as
  a signed 32-bit `int n`. Non-negative values with bit 31 set wrap to negative
  integers (`n <= 0`), which raw mode treats as `0` (read any available bytes) while
  framed packet mode rejects with `{error, einval}`. Values `2^32 + K` wrap modulo
  `2^32` to `K`.
- **DREAM behavior:** match OTP by decoding the low 32 bits as a signed `i32` for
  non-negative integer inputs (negative inputs fail the `Length >= 0` guard with `badarg`).
  Values with wrapped `n <= 0` map to length 0 in raw mode and `{error, einval}` in
  framed mode; positive wrapped `n > TCP_MAX_PACKET_SIZE` fail with `{error, enomem}`.
- **Mitigation and proof:** `decode_tcp_recv_length_i32` unit tests verify small and
  bignum inputs at 2^31, 2^32 + 5, 2^32 + 0x4000001, and (1 << 64) + 3.
- **Upstream status:** intentional C driver int32 wire encoding; documented as footgun.

## Distribution cookie resolution

### Two `-setcookie` flags are worth less than one

- **Audit:** can the node you are starting receive `-setcookie` from more than
  one source at once (such as an inherited `ERL_FLAGS` and its own argv, or an
  args file and a command line), and if it can, are you assuming the first one
  wins?
- **What bit us:** `auth:init_setcookie/3` collects every arity-0 and arity-1
  `-setcookie` occurrence and honours the result only for the exact shape
  `[[Cookie]]`: one occurrence carrying one value. Any other combination
  (even two occurrences with identical values) takes the
  `_ when is_list(OurCookies)` arm, which OTP's own comment calls legacy
  behaviour, and falls through to `init_no_setcookie()` and
  `$HOME/.erlang.cookie`. Nothing is logged. The node comes up with the
  developer's home cookie, and the failure surfaces one layer away as
  `Invalid challenge reply` on whichever side rejects the handshake.
- **Why it is not a contrived input:** `peer` puts `-setcookie` in the child
  node's argv while the child inherits the parent's `ERL_FLAGS`, so a peer
  started under any harness that sets the cookie through the environment sees
  two. That is the ordinary case, not an edge case. It reached DREAM as an
  *inverted* conformance baseline: `ref_SUITE:external_size` failed on C BEAM
  and passed on DREAM, which reads as a win and was the opposite.
- **DREAM behavior:** match the multiplicity rule rather than taking the first
  occurrence. `CliOverrides::from_vm_args` resolves the node's own cookie
  through `our_cookie`, which honours exactly one arity-1 occurrence and
  otherwise reports none; arity-2 occurrences name another node's cookie and
  are excluded from the count, as OTP excludes them. Accepting a handshake
  C BEAM rejects is the wrong direction for a divergence to run, which is what
  first-wins produced.
- **Mitigation and proof:** four unit tests in `dreamvm-config`'s `vm_args`
  cover the duplicate, the differing duplicate, the bare arity-0 occurrence,
  and the per-node cookie that must *not* cancel our own. The corpus driver
  clears `ERL_FLAGS` in `main/1`: the emulator has already consumed it, so
  the origin keeps its cookie and no child inherits a second copy.
- **Upstream status:** intentional legacy behaviour with a comment saying so;
  the reportable part is that it is silent, not that it exists.

## Distribution sequential-trace tokens

### The `_TT` opcode set does not tell you which signals carry a token

- **Audit:** are you deciding whether a distribution signal carries a
  sequential-trace token from the presence of a `_TT` opcode for it, or from
  the sending function that actually builds the frame?
- **What bit us:** the opcode table advertises `DOP_EXIT2_TT` and
  `DOP_PAYLOAD_EXIT2_TT`, so an `exit/2` over distribution looks like it
  should carry the caller's token. It never does. `erts_dsig_send_exit2` has
  no token parameter at all and emits only the plain forms or an
  alternative-action signal whose flag word never sets the token bit. Across
  the whole emulator exactly one function sets that bit, and it is the message
  path. The `_TT` exit opcodes are reachable only through the
  alternative-action fallback rewriter, which downgrades a signal that already
  had the flag set, which an exit never does. Token-carrying exits do exist,
  but they are the separate *link-death* propagation, a different sender
  reached from the exit walk.
- **DREAM behavior:** decide per sending function, not per opcode. Read the
  emitter and confirm it takes a token argument before threading one to it;
  decode every `_TT` opcode on the receiving side regardless, because a peer
  is free to emit what the protocol allows.
- **Mitigation and proof:** the alias-signal token change threads tokens on
  the message senders and deliberately leaves the `exit/2` senders tokenless;
  the reasoning is recorded as a rejected finding so it is not re-opened.
- **Real upstream bug?** No. The asymmetry is intentional: an `exit/2` signal
  is not part of a traced message flow, whereas a link death propagating a
  traced process's exit is.

### One control message carries one token for every target form it can address

- **Audit:** when decoding OTP 28's alternative-action signal, are you reading
  the token per target shape, or once for the whole control message?
- **What bit us:** the flag word selects whether `To` is a pid, a registered
  name, or an alias, and separately whether the signal is a message or an
  exit. It is tempting to treat those as separate signals with separate
  decoding. The emulator reads the token once, before it inspects any of the
  target bits, and hands the same value to whichever delivery function the
  flags select. Implementing the token for the pid target only, the obvious
  first case, silently drops it for every other shape, and the omission is
  invisible until someone traces a `gen_server:call` across a node boundary,
  because an alias send is how the reply comes back.
- **DREAM behavior:** decode the token at the opcode level and pass it to
  every target arm. The same discipline applies to the legacy alias send: op
  34 carries a token in the control tuple that op 33 does not.
- **Mitigation and proof:** the router decode test drives the name-exit,
  alias-exit and alias-message arms through one loop and asserts the token on
  all three; a loopback test proves the outbound direction against a real peer
  connection.
- **Real upstream bug?** No.

### The token's `Serial` and `LastCnt` are process state, not token state

- **Audit:** are you advancing a sequential-trace token's counters by reading
  and writing the token's own fields, the way its wire shape invites?
- **What bit us:** the token is a 5-tuple `{Flags, Label, Serial, Sender,
  LastCnt}`, so both counters look like they belong to it and the update rule
  looks like "lastcnt takes the old serial, serial goes up by one." Neither
  number lives there. Both are process fields (`p->seq_trace_clock` and
  `p->seq_trace_lastcnt`, `erl_process.h:1113`), and the tuple only carries
  a snapshot. `seq_trace_update_serial` (`erl_trace.c:920`) writes
  `SERIAL = ++clock` and copies `LASTCNT` from `p->seq_trace_lastcnt`
  *unchanged*; lastcnt moves only on receive, where `msg_instrs.tab:195-198`
  sets it to the arriving serial and raises the clock to at most that. So a
  process that sends three times without receiving emits the SAME lastcnt
  three times with three different serials, and a tracer reconstructs a star
  rather than a chain. The obvious token-local rule produces a chain and looks
  right in every single-send test.
  `seq_trace:set_token(serial, {Prev, Curr})` writes the two process fields
  too, and `seq_trace:reset_trace/0` zeroes them for every process on the
  node, which is also not obvious from a per-process-looking API.
- **DREAM behavior:** `ProcessRareState` owns the process-local clock and
  last-count; `SeqTraceToken` is only the event/wire snapshot. Send, receive,
  spawn inheritance, explicit serial updates, token clearing, VM-wide reset,
  and process migration preserve that split.
- **Mitigation and proof:** the committed real-BEAM
  `seq_trace_serial_state` differential covers consecutive sends,
  receive-then-send, token inheritance, explicit serial updates, token-only
  clearing, and VM-wide reset. Focused process tests additionally pin an older
  arrival not lowering the clock and migration retaining both counters.
- **Real upstream bug?** No. Keeping the counters on the process is what makes
  a fan-out render as a fan-out; the tuple is a wire snapshot, not the state.

## Distribution spawn options

### The spawn-request sender forwards what it does not understand; the receiver refuses it

- **Audit:** does your `DOP_SPAWN_REQUEST` sender rebuild the wire option list
  out of the options it recognises, and does your receiver skip the ones it
  does not?
- **What bit us:** both halves read backwards from the intuition. The SENDER
  (`erts_internal_dist_spawn_request_4`) intercepts exactly six forms (the
  bare `link` and `monitor` atoms, and the `{reply_tag,_}` / `{reply,_}` /
  `{monitor,_}` / `{link,_}` tuples), strips the four tuples, and forwards
  everything else to the peer **verbatim**, including options it has no model
  for. The RECEIVER (`erts_parse_spawn_opts` with `tag = NULL,
  message_opt = 0`) then validates against a **closed** set and answers
  `badopt` for anything outside it. So the permissive end is the one that
  never inspects the option and the strict end is the one that does, which is
  the opposite of the usual "validate at the edge, be liberal inside"
  reflex. Two consequences that are easy to get wrong on their own:
  `{reply,_}` and `{reply_tag,_}` are perfectly valid at `spawn_request/5`
  and are *rejected* over the wire, which is precisely why the sender strips
  them; and a valid `{link, LinkOpts}` / `{monitor, MonOpts}` is replaced by
  the bare atom rather than forwarded as the tuple.
- **The dead guard:** `dist.c` reads
  `if (opts_error > 1) goto invalid_message` right after the parser call,
  which reads exactly like "a malformed option list kills the connection."
  It cannot happen. `erts_parse_spawn_opts` returns `<0` for a bad option and
  exactly `1` for an improper list, and has no path to a larger value, so
  every failure folds into `error = am_badopt`. An improper `Opts` list is a
  `badopt` REPLY on a live connection. `invalid_message` is reserved for
  structural faults: wrong control-tuple arity, a non-external ref or pid, a
  non-pid group leader, a malformed MFA.
- **...but the improper-list arm is unreachable from a conforming sender.**
  The receiver's `1` return code exists for a peer that does not follow the
  protocol. A released VM never emits such a frame: the sender's own option
  walk ends with `if (!is_nil(list)) goto badarg;` (`dist.c:5971`), so an
  improper-tail or non-list `Opts` raises `badarg` in the CALLER of
  `spawn_request/5` before a `DOP_SPAWN_REQUEST` is built. Reading the
  receiver code alone suggests an end-to-end test can drive it; it cannot,
  and treating that as a coverage failure sends you looking for a bug that
  is not there.
- **DREAM behavior:** the sender forwards unintercepted options untouched and
  `badopt`s a malformed `{reply,_}` / `{link,_}` / `{monitor,_}` locally
  without reaching the wire; the receiver validates the closed set in
  `ProcessTable::parse_dist_spawn_opts` and answers
  `DistSpawnOutcome::BadOpt` -> `SPAWN_REPLY(flags 0, badopt)` with the
  connection untouched.
- **Mitigation and proof:** `dream_dist_spawn_opts_diff.rs` drives both
  directions against a live OTP peer and checks the peer is still in `nodes()`
  after the refusal, without sending anything that could re-establish it. The
  same battery drives the improper-tail and non-list shapes and pins that they
  raise `badarg` in the caller and leave the connection up, which is the whole
  of what a conforming sender can produce; the accepted/rejected matrix and
  the receiver's improper-list arm are table-driven unit tests in
  `dreamvm-process/src/table.rs`.
- **Real upstream bug?** No, except that the dead `opts_error > 1` guard
  actively misleads a reader into implementing a connection kill.

## Map term ordering

### `erts_internal:cmp_term/2` disagrees with `<` on maps

- **Audit:** when pinning a map-ordering expectation, does the oracle call
  `erts_internal:cmp_term/2` or the comparison operators? On maps the two can
  return opposite signs for the same pair, and only the operators describe
  what `lists:sort/1`, `ordsets`, `gb_trees`, `gb_sets`, and ETS
  `ordered_set` do.
- **What bit us:** `cmp_term/2` is `CMP_TERM`, i.e. `erts_cmp(A, B, 1, 0)`, the
  *exact* mode. `erts_cmp_compound`'s flat-map arm short-circuits that
  mode ("We only care about equality so we can compare the maps as two term
  arrays") and compares the stored key tuple and the stored value array
  positionally. A flat map stores its atom run sorted by atom-table index, so
  the resulting sign depends on the VM's intern history. A pinned-OTP probe
  built `#{A => 1, Z => 9}` and `#{A => 2, Z => 1}` from two fresh atoms; with
  the name-late atom interned first, `cmp_term/2` returned `1` while `<`,
  `lists:sort/1`, `gb_trees`, `ordsets`, and ETS `ordered_set` all ordered the
  first map lower. Interning in the other order flipped `cmp_term/2` to `-1`
  and left every other surface unchanged. The arithmetic path (`exact == 0`,
  what the operators use) never leaks the index: `compare_flatmap_atom_keys`
  walks the index-sorted runs only to find the atoms unique to one map and
  then decides with `erts_cmp_atoms`, which is atom *name* order.
- **Why it cannot be reproduced:** an atom-table index is a per-VM intern
  artifact. No second implementation can reproduce OTP's, so an ordering that
  consulted it would be untestable by construction, and it would contradict
  OTP's own `<` on the same pair.
- **DREAM behavior:** one comparator for both modes (size, then the key sets
  in ascending term order, then the values in ascending key order), so
  DREAM's `erts_internal:cmp_term/2` agrees with DREAM's `<` always, and with
  OTP's `<` always. It therefore differs from OTP's `cmp_term/2` on exactly
  the inputs where OTP's `cmp_term/2` differs from OTP's `<`.
- **Where it leaks upstream:** `maps:iterator(Map, ordered)` sorts with
  `erts_internal:cmp_term/2` (`lib/stdlib/src/maps.erl`), so an ordered
  iterator over a map whose keys are themselves maps inherits the quirk;
  `beam_types` and `beam_core_to_ssa` also use it as a sort key.
- **Test:** `map_term_order_diff.erl` builds its `cmp/2` from the operators,
  states why in a comment, and keeps `cmp_term/2` only for the numeric-key
  probes where no atom run exists and the exact tie-break is the point.
- **Real upstream bug?** Arguably yes: `cmp_term/2` is specified as a total
  ordering and returns an intern-order-dependent sign for maps.
- **Upstream status:** [reduced for reporting](upstream-issues.md#otp-cmp-term-map-order).

### A rendered small map is not reproducible across OTP VM starts

- **Audit:** does an oracle expectation contain the printed form of a map with
  more than one atom key? If so it is a coin flip, not a value, and it will
  fail intermittently against OTP alone, with no second implementation
  involved.
- **What bit us:** the same atom-table index that the entry above leaks
  through `cmp_term/2` is also the map's own stored order.
  `erts_cmp_flatmap_keys` short-circuits atom/atom to `key_a - key_b`, so
  `~p`, `maps:to_list/1`, `maps:keys/1`, and a `K := V <- Map` comprehension
  all report intern order. Preloaded atoms (`erts/emulator/beam/atom.names`)
  have fixed indices, so `#{ok => 1, error => 2}` renders identically every
  run and the effect stays hidden; `a` and `b` are interned by the boot's
  concurrent module loading instead, and the pinned OTP 29 prints
  `#{a => 1,b => 2}` on one run and `#{b => 2,a => 1}` on the next for the
  identical literal, in 10% to 40% of VM starts depending on machine load. The
  flip belongs to the atom table, not to a map: inside one VM the compiled
  literal, a run-time `maps:from_list/1`, and the same expression in `-eval`
  always agree and flip together. A map differential that asserted the
  rendered `maps:merge(#{a => 1}, #{b => 2})` failed on the ORACLE's own
  drift check in 2 of 4 group runs before this was understood.
- **Mitigation:** never compare a rendered map. Canonicalise with
  `lists:sort(maps:to_list(M))`, whose order is `lists:sort/1`'s arithmetic
  term order over atom names, or assert the properties the case is about. Do
  not relax the assertion to accept both renderings; that keeps the test
  running while it no longer pins anything. This is not a divergence for DREAM
  to close: the manual specifies no map order, so OTP is free to render either
  way, and neither engine can be held to the other's choice.
- **Test:** the map-semantics differential compares the merged map's sorted
  pair list, and its module doc carries the mechanism.
- **Known remaining instance:** the host-options socket differential asserts
  the rendered `#{linger => 2,onoff => true}`. It is stable today because
  `linger` and `onoff` are first interned in chunk order when the `socket`
  module loads, well after the boot race, and 10 pinned-OTP runs agree. It is
  the same shape though, so treat a sudden intermittent failure there as this
  footgun rather than as a socket regression. `erl_pp`-based probes are not
  exposed: they render a parsed abstract form in source order, never a map
  term.

## Probing a binary accumulator through a fun

### UTF-8 sizing differs between OTP's JIT and emulator loops

- **Audit:** when a binary-construction differential puts an invalid UTF value
  after a leading append, does the reference engine use the ordinary JIT, and
  does the test pin whether the append happened before the error? Disassembling
  the BEAM is necessary: a source expression can otherwise be prevalidated or
  lowered to another instruction and make the capacity observation
  meaningless.
- **What bit us:** the pinned OTP 29 x86 JIT validates a UTF-8 operand while it
  sizes `bs_create_bin`. A non-small value, surrogate, negative integer, or
  codepoint above `16#10ffff` jumps to the error path before the leading append
  retires or grows its writable source
  (`erts/emulator/beam/jit/x86/instr_bs.cpp`, `size utf8`). The emulator loop
  instead compares the unsigned raw `Eterm`, deliberately computes a nonsense
  width for an invalid operand, performs the append, and rejects the value in
  the put pass (`erts/emulator/beam/emu/bs_instrs.tab`, `BSC_UTF8`). UTF-16
  retains that raw-word sizing behavior in both paths. A probe containing a
  leading append, a fixed pad, and an invalid UTF segment therefore leaves the
  source capacity unchanged for UTF-8 under the JIT, while UTF-16 can expose a
  two-byte or four-byte growth bucket before raising `badarg`.
- **Mitigation:** pin the runtime actually shipped by the supported OTP. The
  binary-append differential disassembles its probe and requires genuine
  leading-append `bs_create_bin` functions before comparing capacity. It
  asserts pre-append rejection for invalid UTF-8 and raw-word phase-one effects
  for invalid UTF-16 under explicit process and port table limits. Do not infer
  one UTF instruction's ordering from another, and do not inspect DREAM's raw
  tag bits to emulate OTP sizing.
- **Test:** `dream_binary_append_growth_diff` carries the structural opcode
  check, the invalid UTF matrix, and the pinned capacity verdicts.

### A binary-accumulator function reached via a fun stalls `erl -eval`

- **Audit:** when a differential probe measures a
  `<<Acc/binary, Chunk/binary>>` loop, does it call the accumulator function
  directly, or hand it to a helper as a fun? On the pinned OTP the second
  shape produces no output and never exits, which reads exactly like DREAM
  hanging.
- **What bit us:** a probe wrote `sizes(F, N) -> B = F(N, <<>>), byte_size(B).`
  and called `sizes(fun local_app/2, 10)` from a function running under
  `erl -noshell -eval`, where `local_app/2` is the ordinary tail-recursive
  binary accumulator. Ten appends of sixteen bytes. Everything printed before
  the call appears; nothing after it does, `halt/1` never runs, and the VM sits
  at a few percent CPU until it is killed. A crash dump taken at that point
  shows `init` back in `init:loop/1` with no process running user code. The
  same call is instant when `local_app/2` is called directly, when the fun call
  happens inside a spawned process, when the same source runs as an `escript`,
  and when the accumulator builds a list instead of a binary. Reproduced on
  every attempt against the `mise.toml`-pinned OTP 29.0.5.
- **Mitigation:** in a probe, give each measured shape its own named function
  and call it directly. Passing the function value is the only thing the
  working and stalling versions differ by, and nothing about the measurement
  needs it. Treat an `-eval` probe that stops printing partway as this before
  suspecting the engine under test.
- **Test:** the binary-append growth differential names each shape
  (`local_app/2`, `exported_app/2`) and its own timing and size helpers, with
  no fun anywhere, and its module doc carries the reason.

## Running an upstream shell suite

### `shell_test_lib:start_tmux/1` kills the tmux session it is launched from

- **Audit:** when a harness runs an upstream suite that shells out, does the
  child inherit the developer's `TMUX`? Two OTP suites drive a real terminal
  through tmux (`interactive_shell_SUITE` and `io_ansi_SUITE`, both via
  `shell_test_lib`), and one of them will take the terminal you are sitting in
  with it.
- **What bit us:** `shell_test_lib:start_tmux/1`
  (`lib/kernel/test/shell_test_lib.erl:58`) opens with
  `shell_test_lib:tmux("kill-session")`, which is `os:cmd(["tmux ",
  "kill-session"])`: a bare `kill-session` with **no `-t` target**. With no
  target tmux kills the CURRENT session, and `TMUX` inherited from whatever
  launched the harness is what makes "current" mean the developer's terminal.
  It then creates a replacement with `tmux -u new-session ... -d`, so the
  visible symptom is the session dying and a differently-named one appearing in
  its place. The same suite also runs
  `ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null localhost
  -p 8989 -l foo` (`:193`) and drives escape sequences and shell break
  handling, so a bystander sees a password prompt for `foo@localhost` and
  stray terminal control output before the session disappears. This killed a
  development session three times before it was diagnosed, and it presented as
  an out-of-memory kill: the process group dies at once, which looks exactly
  like one.
- **Mitigation:** give the child a private tmux server. Unsetting `TMUX` is
  **not** sufficient, because a bare `kill-session` still resolves against the
  default socket, which is the developer's server. Set `TMUX_TMPDIR` to a
  dedicated directory so the socket itself moves, and clear `TMUX` and
  `TMUX_PANE` as well. Keep that directory SHORT: a tmux socket is a UNIX
  domain socket capped at 108 bytes including tmux's own
  `/tmux-<uid>/default` suffix, and an over-long path fails with "File name too
  long", which makes `start_tmux/1` badmatch and skip the suite, turning one
  silent failure into another.
- **Test:** the corpus runner sets `TMUX_TMPDIR` to `~/.cache/dvm-tmux/<pid>`
  and removes `TMUX`/`TMUX_PANE` for both the Erlang and Elixir children.
  Verified by creating a session on such a server, running the exact bare
  `kill-session` the suite runs, and confirming the private server exits while
  the developer's sessions remain.

## Debugger breakpoint line conversion

- **Audit:** does line validation and lookup use OTP's narrowed C `int`, while
  an unsuccessful line lookup returns the original Small term?
- **Mechanism:** OTP 29.0.5 `erts/emulator/beam/erl_debugger.c`,
  `erl_debugger_breakpoint_3`, requires a Small, assigns `signed_val` to `int`,
  then rejects nonpositive narrowed values. A positive wrapped line searches
  the actual instrumented line. A missing line reports `{badkey, Line}` with
  the original argument. A wide Small can therefore arm line 36 after wrapping
  while a different wide Small remains intact in the error result.
- **Mitigation:** preserve the original argument for result construction and
  use its signed 32-bit conversion only for validation and line search. Do not
  replace Small qualification with arbitrary integer conversion.
- **Test:** `debugger_breakpoint_narrowed_line_preserves_original_error_term`
  uses the existing instrumented fixture and pinned OTP with `+D`.

## Persistent writes copy literal occurrences separately

- **Mechanism:** OTP 29.0.5 `erl_bif_persistent.c` selects `copy_literals=1`
  for the new key/value area. In `copy.c`, `copy_shared_calculate` excludes
  literal edges from its shared-object table and adds their flat size per
  occurrence. `copy_shared_perform` uses `copy_struct_x` on each such edge.
  Runtime objects keep their original sharing. A fresh binding can therefore
  contain distinct copies of two fields that referred to the same literal.
- **Test:** a compiled function returning a tuple literal supplies an
  actual module literal; an input obtained from `unique_integer/1` supplies a
  runtime DAG. The committed persistent-write control checks both, plus a
  repeated value obtained from `persistent_term:get/1`. Its binary headers
  copy separately while retaining the complete original payload.
- **Mitigation:** keep the copy purpose on the original traversal. Do not
  infer the result from a globally unique source-locus count or an `erl_eval`
  expression whose values are runtime-built. The observed behavior is the
  source-backed copy contract, not an OTP defect.

## Custom NIF tracer meta callback resolution

- **Audit:** does a custom NIF tracer implementation assume OTP invokes
  `enabled_call/3` when probing whether a meta call trace is enabled?
- **Mechanism:** in OTP 29.0.5 `erts/emulator/beam/erl_trace.c::erts_call_trace`
  (line 1234), `call_enabled_tracer` is invoked with `TRACE_FUN_T_CALL`
  (`trace_call/5`) instead of `TRACE_FUN_E_CALL` (`enabled_call/3`), while
  passing a 3-element stack array `argv = {tag, ERTS_TRACER_STATE(tracer), t_p_id}`.
  If the custom tracer NIF module exports `trace_call/5`, `erts_tracer_nif`
  executes `trace_call/5` with `argc = 5`, reading two uninitialized stack words
  past `argv[3]`. If the module does not export `trace_call/5`, `erts_tracer_nif`
  falls back to `TRACE_FUN_ENABLED` (`enabled/3`). As a result, OTP 29.0.5 never
  calls `enabled_call/3`. A similar defect in `erl_trace.c:3405`
  (`erts_is_tracer_ref_proc_enabled_send`) passes `TRACE_FUN_T_SEND`
  (`trace_send/5`) instead of `TRACE_FUN_E_SEND` (`enabled_send/3`).
- **Mitigation:** DREAM diverges intentionally for memory safety: the enable
  probe queries `enabled_call/3` (falling back to `enabled/3`) with 3 arguments,
  and event delivery queries `trace_call/5` (falling back to `trace/5`) with 5
  arguments. Custom NIF tracer authors targeting OTP must export `enabled/3`
  as fallback and be aware of OTP's stack over-read if exporting `trace_call/5`.
- **Authority:** pinned OTP 29.0.5 `erts/emulator/beam/erl_trace.c`, lines
  1226-1240 (`erts_call_trace`), lines 3280-3303 (`call_enabled_tracer`), and
  line 3405 (`erts_is_tracer_ref_proc_enabled_send`).
- **Test:** `crates/dreamvm-cli/tests/dream_trace_meta_diff.rs` and
  `crates/dreamvm-cli/tests/dream_native_call_trace_and_profile_diff.rs`.


## Partial writes from a multi-key `get_map_elements`

- **Audit:** does a hand-assembled multi-key `get_map_elements` that misses a
  key rely on which earlier destinations were already written?
- **Mechanism:** OTP writes each destination as soon as its key is found and
  branches to the fail label at the first missing key, so the destinations of
  keys found before the miss stay written. The loader first sorts the keys
  (`map_key_sort`), and the walk order then depends on the engine: the
  emulator (`i_get_map_elements` in `map_instrs.tab`) and the JIT's generic
  path (`beam_jit_get_map_elements`) walk the sorted keys forward, while the
  x86 JIT's inline path (a flat map and fewer than eight immediate keys) walks
  them backward. Which keys count as "before the miss" can therefore differ
  between OTP flavors. The OTP compiler emits one key per instruction, so
  only hand-assembled `.S` code can observe this.
- **Mitigation:** DREAM's engines read the map and keys once, walk the keys in
  instruction order, and publish every destination found before the first
  miss. The pinned x86 JIT `erl` is the oracle for the differential case.
- **Authority:** pinned OTP 29.0.5 `erts/emulator/beam/emu/map_instrs.tab`,
  `beam/jit/beam_jit_common.cpp` (`beam_jit_get_map_elements`),
  `beam/jit/x86/instr_map.cpp` (`emit_i_get_map_elements`), and
  `beam/beam_transform_helpers.c` (`beam_load_map_key_sort`).
- **Test:** `partial_get_map_elements_publication_matches_otp29` in
  `crates/dreamvm-core-jit/tests/opcode_shapes_otp29.rs`.

## Atom-keyed map order follows atom creation order

- **Audit:** does a map keyed by atoms print or iterate its keys in the same
  order as OTP?
- **Mechanism:** a flat map orders atom keys by atom-table index
  (`erts_cmp_flatmap_keys` in `erl_utils.h`), including literal maps the
  decoder builds. Indices follow creation order: the emulator's static atoms
  (`erl_atom_table.c`), then the atoms of each preloaded module in `preload.c`
  order and of the static NIF libraries, then whatever boot creates. `group.erl`
  builds `#{stdin, stdout, stderr}` for `io:getopts/0`; OTP lists `stdout`,
  `stderr`, `stdin` because `init` creates `stdout` and `erlang` creates `stderr`
  while they preload, and `stdin` comes later.
- **Mitigation:** DREAM's `AtomTable` is seeded with OTP's whole post-preload
  table in OTP's order, generated from the pinned OTP. Atoms first created later
  in boot can still be ordered differently, because DREAM's boot creates them in
  its own order.
- **Authority:** pinned OTP 29.0.5 `erts/emulator/beam/erl_utils.h`
  (`erts_cmp_flatmap_keys`), `external.c` (literal map decoding),
  `beam_file.c` (atom chunk loading), and the generated `erl_atom_table.c`,
  `preload.c` and `driver_tab.c`.
- **Test:** `dream_preloaded_atom_keyed_maps_match_pinned_otp` in
  `crates/dreamvm-cli/tests/dream_preloaded_atom_order_diff.rs`.

## System monitor limits are exclusive

- **Audit:** does a `system_monitor` emitter fire when a collection's time or
  heap size, or a turn's time, equals its limit?
- **Mechanism:** the `erlang:system_monitor/2` documentation says an event is
  sent when a collection or a schedule "takes at least" the limit, or a heap
  "is at least" the limit. OTP 29.0.5 checks each session with
  `time-1 > limit-1` and `size-1 > limit-1` (`monitor_long_gc`,
  `monitor_large_heap`, `monitor_long_schedule_proc` in erl_trace.c), so a
  value equal to the limit sends nothing: a process spawned with
  `{min_heap_size, 17731}` reports `large_heap` under a limit of 17730 and not
  under 17731. `long_message_queue` is inclusive at both ends: `true` when the
  queue length reaches `On`, `false` when it falls to `Off`.
- **Mitigation:** compare strictly above the limit, and keep a probe's sleep
  or work clear of the limit, since a collection or turn that lands on it
  passes on one run and not the next.
- **Authority:** pinned `erts/emulator/beam/erl_trace.c` and `erl_gc.c`
  (`garbage_collect`).
- **Test:** `dream_system_monitor_events_diff`'s `limit` rows.

## rustix Unix-domain addresses that fill `sun_path`

- **Audit:** does code turn a kernel-reported `AF_UNIX` address into a rustix
  `SocketAddrUnix` (`getsockname`, `getpeername`, `SocketAddrUnix::try_from`)?
- **Mechanism:** rustix's `read_sockaddr_unix` (1.1.4, still in 1.1.6)
  expects a NUL inside `sun_path`. For a 108-byte path, which has none, Linux
  reports an address length one past `sockaddr_un`, and rustix indexes past
  `sun_path` and panics. For a 107-byte path, `SocketAddrUnix::path_bytes`
  returns the terminating NUL as part of the path. A `SocketAddrUnix` that
  rustix itself built from a 108-byte path panics the same way when converted
  back from `SocketAddrAny`.
- **Mitigation:** the classic inet driver never reads an address back out of
  rustix. It reads `getsockname`, `getpeername` and a datagram's source as raw
  `struct sockaddr` bytes through `dreamvm-bif-inet`'s FFI seam
  (`socket_name`, `peer_name`, `recv_datagram_with_controls`) and keeps them in
  its own `Addr`; rustix sees an address only on its way into `bind`,
  `connect` or `sendto`. A reported path ends at its first NUL within the
  reported length, as in `inet_get_address`, so a peer bound to a full path by
  a non-BEAM program is named with all 108 bytes. `accept` needs no change:
  rustix's `accept_with` passes no address buffer. The driver still refuses to
  bind or connect a 108-byte path, as `inet_set_address` does. The socket NIF
  reads addresses through socket2's `SockAddr`, which keeps the raw storage.
- **Upstream:** worth reporting; see the rustix entry in
  [Upstream issues](upstream-issues.md).
- **Authority:** pinned `inet_drv.c`'s `inet_set_address` and
  `inet_get_address`; rustix `backend/linux_raw/net/read_sockaddr.rs`.
- **Test:** `inet::addr::tests::a_local_path_must_leave_room_for_its_nul`,
  `inet::tcp::tests::a_peer_path_that_fills_sun_path_is_reported_whole` and
  `inet::udp::tests::a_source_path_that_fills_sun_path_is_reported_whole` in
  `dreamvm-port`; `crates/dreamvm-cli/tests/dream_inet_local_full_path_diff.rs`
  against the pinned OTP.

## Elixir compiler scaffolding and static `.beam` import audits

### Module-wide `ImpT` scanning trips on Elixir `__info__/1` and macro helpers

- **Audit:** does a static `.beam` capability analyzer reject an entire module
  because its `ImpT` import chunk lists disallowed MFAs (for example
  `erlang:apply/3` or `Code` helpers), even though the audited operation
  entrypoints never reach them?
- **What bit us:** `elixirc` emits compiler scaffolding (notably `__info__/1`)
  and `use` / macro helper functions into real Elixir `.beam` modules. Those
  synthetic or non-operation functions routinely import functions that
  pure-subset operations never call, causing naive module-wide `ImpT` scans to
  false-positive on valid Elixir modules.
- **Mitigation:** audit reachability per exported operation entrypoint (`op/2`)
  rather than scanning `ImpT` module-wide: traverse local call edges
  (`call`, `call_only`, `call_last`), `Lambda` (`FunT`) closure bodies, and
  intra-module `ExtFunc` edges from each operation entrypoint, and report
  disallowed imports or escape opcodes (`apply`, `send`, `receive`,
  process-dictionary mutations) with `Line`-chunk source locations.
- **Test:** validate `.beam` capability checkers against real `elixirc`-compiled
  modules containing `__info__/1` and `FunT` closures, not synthetic minimal
  chunks.

### Elixir `Plug.init/1` compile-time `Macro.escape/1` rejects private function captures

- **Audit:** does a Plug or Phoenix integration store a private function
  capture (`&default_helper/1`) in default options returned or processed by
  `Plug.init/1`?
- **What bit us:** Phoenix evaluates `plug MyPlug, ...` options at compile time
  and injects the resulting map via `Macro.escape/1`. `Macro.escape/1` rejects
  local/private function captures (`&default_principal/1`), failing compilation
  even though `&Module.default_principal/1` works.
- **Mitigation:** default callbacks stored in `Plug.init/1` option maps must be
  public remote captures (`&MyPlug.default_principal/1`), never private local
  captures (`&default_principal/1`).
