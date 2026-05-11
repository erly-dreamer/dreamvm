# Upstream issues

Findings worth filing against upstream projects (OTP, rebar3, etc.)
surfaced while building rizer. An entry stays here even after the
upstream issue is filed (with the link) so we keep an audit trail;
entries are pruned only when the underlying issue is fixed *and*
the fix has shipped in a release we support.

Each entry: title, project / module, found while, status, body.
Status is `noted` (not yet filed), `filed: <url>` (open upstream),
or `fixed: <release>` (merged + shipped).

---

## OTP `pg`: `which_groups` non-empty-groups invariant is local-only

- **Project / module:** `erlang/otp`, `lib/kernel/src/pg.erl`
- **Found while:** building `rizer-pg`.
- **Status:** noted
- **Body:**

  The canonical OTP reference for `pg:which_groups/0,1` says the
  function "returns a list of all known groups." The module-level
  documentation also documents "non-existing group is considered
  empty (containing no processes)" and that groups "are
  automatically created when any process joins, and are removed
  when all processes leave the group."

  The local-node update path enforces this invariant: when a
  local process leaves a group and the membership drops to
  empty, `pg.erl` lines 478-479 do `ets:delete(Scope, Group)`.

  The non-local update path (when a remote node's update arrives
  via the data-publisher exchange) does **not** perform the
  symmetric empty check. `pg.erl` lines 518-526 unconditionally
  `ets:insert(Scope, {Group, Add ++ (All -- Remove), Local})`
  for the existing-row case, and `{Group, Add, []}` for the
  new-row case. If a remote node removes its last member of a
  group it owned exclusively, the local ETS table can transiently
  carry `{Group, [], LocalPids}` (or `{Group, [], []}`) until the
  next local-side update clears it. `which_groups` then returns
  that group with empty membership.

  Either the documentation should caveat that the non-empty
  guarantee is local-update-only and that multi-node clusters
  may transiently expose empty rows, or the non-local branch
  should perform the same empty check the local branch does.
