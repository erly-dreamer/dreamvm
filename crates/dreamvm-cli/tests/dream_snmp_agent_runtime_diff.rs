//! Differential test: a **live SNMP agent + manager** over loopback UDP on
//! DREAM (`dream escript`) produces byte-identical GET / GETNEXT / GETBULK /
//! SET results to OTP-29's own `escript`.
//!
//! ## Why this is a deeper snmp surface than the codec
//!
//! The committed `snmp_pdus` codec diff and the `snmpc` MIB-compiler diff prove
//! the SNMP *wire format* and *MIB compile pipeline* are byte-faithful. This
//! test exercises the layer above: the **agent runtime**. It boots a real
//! master agent (`snmpa`) with a compiled MIB (`SNMPv2-MIB` / `STANDARD-MIB`
//! loaded from the agent's standard config), boots a real manager (`snmpm`),
//! and drives manager -> agent operations over loopback UDP:
//!
//! - `snmpm:sync_get2/4`     -- GET of `sysDescr.0` / `sysObjectID.0`.
//! - `snmpm:sync_get_next2/4` -- a GETNEXT walk down the `system` subtree
//!   (exercises the agent's lexicographic MIB-walk ordering).
//! - `snmpm:sync_get_bulk2/6` -- GETBULK (non-repeaters split + max-repetitions).
//! - `snmpm:sync_set2/4`     -- SET of the writable `sysName.0` + read-back.
//! - the `noSuchInstance` / `noSuchObject` / `endOfMibView` v2c exception
//!   varbinds and the v1 `noSuchName` / `wrongType` / `badValue` / `notWritable`
//!   `error_status` + `error_index` mapping (the agent's error semantics --
//!   the surface where v1 and v2c legitimately diverge from each other, and
//!   DREAM must reproduce each exactly).
//! - the agent-side direct API (`snmpa:get/2`, `snmpa:get_next/2`).
//!
//! This drives the whole agent stack on DREAM: `gen_udp` loopback transport,
//! the `asn1`/BER message codec on the live socket, the agent's MIB server +
//! VACM access control, and the manager's request/response correlation -- all
//! as OTP bytecode running on the DREAM VM.
//!
//! ## Determinism note
//!
//! The only values that legitimately differ between two runs are the SNMP
//! `TimeTicks` (`sysUpTime.0` and the GETBULK `sysUpTime` varbind): they count
//! hundredths of a second since the agent booted, which is wall-clock and
//! inherently non-deterministic. The probe masks those integer values before
//! comparison; every other byte must match.
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/snmp/src/agent/snmpa.erl`, `snmpa_net_if.erl` -- the master agent.
//! - `lib/snmp/src/manager/snmpm.erl` -- the manager sync API.
//! - `lib/snmp/src/agent/snmpa_conf.erl`, `manager/snmpm_conf.erl` -- the
//!   config-file writers used to set the agent + manager up programmatically.
//!
//! Skips clean when the pinned OTP toolchain (or the snmp app) is absent.

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// `lib/snmp-*` (versioned) directory in the pinned tree.
fn snmp_app_dir(otp_root: &Path) -> Option<PathBuf> {
    let lib = otp_root.join("lib");
    std::fs::read_dir(&lib)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("snmp-"))
        })
}

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-snmp-agent-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// The escript driver. Args: `AgentPort` `MgrPort` `BaseDir`.
///
/// Boots a master agent + manager configured under `BaseDir`, runs the
/// manager -> agent operation suite, and prints one normalized line per
/// operation. Both VMs must print identical lines (the `TimeTicks` values are
/// masked by the Rust harness, since they are wall-clock).
const AGENT_ESCRIPT: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([AgentPortS, MgrPortS, Base]) ->
    AgentPort = list_to_integer(AgentPortS),
    MgrPort   = list_to_integer(MgrPortS),
    DbDir   = filename:join(Base, "db"),
    ConfDir = filename:join(Base, "agent_conf"),
    MgrConf = filename:join(Base, "mgr_conf"),
    MgrDb   = filename:join(Base, "mgr_db"),
    [ ok = filelib:ensure_dir(filename:join(D,"x")) ||
        D <- [DbDir, ConfDir, MgrConf, MgrDb] ],
    EngineId = "agentEngine",
    LoopIP   = {127,0,0,1},

    write_agent_conf(ConfDir, LoopIP, AgentPort, EngineId),
    write_mgr_conf(MgrConf, LoopIP, MgrPort, "mgrEngine"),

    application:set_env(snmp, agent, [
        {db_dir, DbDir},
        {config, [{dir, ConfDir}, {force_load, true}]},
        {agent_type, master},
        {versions, [v1, v2]}
    ]),
    application:set_env(snmp, manager, [
        {config, [{dir, MgrConf}, {db_dir, MgrDb}, {verbosity, silence}]},
        {versions, [v1, v2]}
    ]),
    {ok, _} = application:ensure_all_started(snmp),
    timer:sleep(300),

    io:format("which_mibs_count: ~p~n", [length(snmpa:which_mibs())]),
    io:format("whereis SNMPv2-MIB: ~p~n",
              [element(1, snmpa:whereis_mib(snmp_master_agent, 'SNMPv2-MIB'))]),

    ok = snmpm:register_user(me, snmpm_user_default, undefined),
    ok = snmpm:register_agent(me, "v2agent",
        [{engine_id, EngineId}, {address, LoopIP}, {port, AgentPort},
         {version, v2}, {community, "public"}, {sec_model, v2c}]),
    ok = snmpm:register_agent(me, "v1agent",
        [{engine_id, EngineId}, {address, LoopIP}, {port, AgentPort},
         {version, v1}, {community, "public"}, {sec_model, v1}]),
    timer:sleep(200),

    Opts = [{timeout, 5000}],
    SysDescr  = [1,3,6,1,2,1,1,1,0],
    SysObjID  = [1,3,6,1,2,1,1,2,0],
    SysUpTime = [1,3,6,1,2,1,1,3,0],
    SysName   = [1,3,6,1,2,1,1,5,0],
    SysDescrC = [1,3,6,1,2,1,1,1],
    SystemRt  = [1,3,6,1,2,1,1],
    BadInst   = [1,3,6,1,2,1,1,1,99],
    BadObj    = [1,3,6,1,2,1,99,1,0],
    HighOid   = [1,3,6,1,6,3,99,99,99],

    %% --- GET ---
    io:format("GET sysDescr.0: ~p~n", [norm(snmpm:sync_get2(me,"v2agent",[SysDescr],Opts))]),
    io:format("GET sysObjectID.0: ~p~n", [norm(snmpm:sync_get2(me,"v2agent",[SysObjID],Opts))]),

    %% --- GETNEXT + a bounded MIB walk (ordering) ---
    io:format("GETNEXT sysDescr-col: ~p~n", [norm(snmpm:sync_get_next2(me,"v2agent",[SysDescrC],Opts))]),
    walk(me, "v2agent", [SystemRt], 10),

    %% --- GETBULK ---
    io:format("GETBULK system nr=0 mr=5: ~p~n", [norm(snmpm:sync_get_bulk2(me,"v2agent",0,5,[SystemRt],Opts))]),
    io:format("GETBULK nr=1 mr=3: ~p~n", [norm(snmpm:sync_get_bulk2(me,"v2agent",1,3,[SysName,SystemRt],Opts))]),

    %% --- v2c exception varbinds ---
    io:format("v2 GET badInstance: ~p~n", [norm(snmpm:sync_get2(me,"v2agent",[BadInst],Opts))]),
    io:format("v2 GET badObject: ~p~n", [norm(snmpm:sync_get2(me,"v2agent",[BadObj],Opts))]),
    io:format("v2 GETNEXT highoid: ~p~n", [norm(snmpm:sync_get_next2(me,"v2agent",[HighOid],Opts))]),
    io:format("v2 GET multi(good,bad): ~p~n", [norm(snmpm:sync_get2(me,"v2agent",[SysDescr,BadInst],Opts))]),

    %% --- v1 error_status / error_index mapping ---
    io:format("v1 GET bad: ~p~n", [norm(snmpm:sync_get2(me,"v1agent",[BadInst],Opts))]),
    io:format("v1 GET multi(good,bad): ~p~n", [norm(snmpm:sync_get2(me,"v1agent",[SysDescr,BadInst],Opts))]),
    io:format("v1 GETNEXT highoid: ~p~n", [norm(snmpm:sync_get_next2(me,"v1agent",[HighOid],Opts))]),

    %% --- SET writable + read-back ---
    io:format("v2 SET sysName: ~p~n", [norm(snmpm:sync_set2(me,"v2agent",[{SysName,s,"dream-test-host"}],Opts))]),
    io:format("v2 GET sysName after: ~p~n", [norm(snmpm:sync_get2(me,"v2agent",[SysName],Opts))]),

    %% --- SET error cases ---
    io:format("v2 SET wrongType: ~p~n", [norm(snmpm:sync_set2(me,"v2agent",[{SysName,i,42}],Opts))]),
    io:format("v1 SET wrongType: ~p~n", [norm(snmpm:sync_set2(me,"v1agent",[{SysName,i,42}],Opts))]),
    io:format("v2 SET readonly: ~p~n", [norm(snmpm:sync_set2(me,"v2agent",[{SysUpTime,i,1}],Opts))]),
    io:format("v1 SET readonly: ~p~n", [norm(snmpm:sync_set2(me,"v1agent",[{SysUpTime,i,1}],Opts))]),

    %% --- agent-side direct API ---
    io:format("snmpa:get sysDescr.0: ~p~n", [snmpa:get(snmp_master_agent,[SysDescr])]),
    io:format("snmpa:get_next sysDescr: ~p~n", [snmpa:get_next(snmp_master_agent,[SysDescrC])]),

    application:stop(snmp),
    halt(0).

walk(_,_,_,0) -> ok;
walk(User, Agent, Oids, N) ->
    case snmpm:sync_get_next2(User, Agent, Oids, [{timeout,5000}]) of
        {ok, {noError, 0, [{varbind, Oid, _T, Val, _}]}, _} ->
            io:format("WALK: ~p = ~p~n", [Oid, Val]),
            walk(User, Agent, [Oid], N-1);
        Other ->
            io:format("WALK stop: ~p~n", [norm(Other)]),
            ok
    end.

norm({ok, {ES, EI, VBs}, _Remaining}) -> {ok, ES, EI, [norm_vb(V) || V <- VBs]};
norm({error, R}) -> {error, simplify_err(R)};
norm(Other) -> Other.
norm_vb({varbind, Oid, Type, Value, _Org}) -> {Oid, Type, Value};
norm_vb(Other) -> Other.
simplify_err({timeout, _}) -> timeout;
simplify_err(R) -> R.

write_agent_conf(Dir, IP, Port, EngineId) ->
    ok = snmpa_conf:write_agent_config(Dir, [
        {intAgentUDPPort, Port},
        {intAgentIpAddress, tuple_to_list(IP)},
        {snmpEngineID, EngineId},
        {snmpEngineMaxMessageSize, 484}]),
    ok = snmpa_conf:write_community_config(Dir, [{"public","public","initial","",""}]),
    ok = snmpa_conf:write_standard_config(Dir, [
        {sysName,"dream-agent"}, {sysDescr,"DREAM test agent"},
        {sysContact,"test"}, {sysLocation,"loopback"},
        {sysObjectID,[1,2,3]}, {sysServices,72},
        {snmpEnableAuthenTraps,disabled}]),
    ok = snmpa_conf:write_vacm_config(Dir, [
        {vacmSecurityToGroup, usm, "initial", "initial"},
        {vacmSecurityToGroup, v2c, "initial", "initial"},
        {vacmSecurityToGroup, v1,  "initial", "initial"},
        {vacmAccess, "initial", "", any, noAuthNoPriv, exact,
                     "internet", "internet", "internet"},
        {vacmViewTreeFamily, "internet", [1,3,6,1], included, null}]),
    ok = snmpa_conf:write_context_config(Dir, [""]),
    ok = snmpa_conf:write_notify_config(Dir, []),
    ok = snmpa_conf:write_target_addr_config(Dir, []),
    ok = snmpa_conf:write_target_params_config(Dir, []),
    ok.

write_mgr_conf(Dir, IP, Port, EngineId) ->
    ok = snmpm_conf:write_manager_config(Dir, [
        {address, tuple_to_list(IP)}, {port, Port},
        {engine_id, EngineId}, {max_message_size, 484}]),
    ok = snmpm_conf:write_users_config(Dir, []),
    ok = snmpm_conf:write_agents_config(Dir, []),
    ok = snmpm_conf:write_usm_config(Dir, []),
    ok.
"#;

struct Run {
    stdout: String,
    code: i32,
}

fn run_otp(otp_root: &Path, script: &Path, args: &[&str]) -> Run {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .args(args)
        .output()
        .expect("spawn OTP escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

fn run_dream(otp_root: &Path, script: &Path, args: &[&str]) -> Run {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .args(args)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

/// Drop the SASL/info report noise and mask the non-deterministic `TimeTicks`
/// integer values (`sysUpTime.0`) so two runs of the same suite are comparable.
fn normalize(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        let l = line.trim_end();
        if l.is_empty() {
            continue;
        }
        // SASL/application report scaffolding -- not part of the operation results.
        if l.contains("INFO REPORT")
            || l.trim_start().starts_with("application:")
            || l.trim_start().starts_with("exited:")
            || l.trim_start().starts_with("type:")
        {
            continue;
        }
        out.push_str(&mask_uptime(&mask_after(l, "'TimeTicks',")));
        out.push('\n');
    }
    out
}

/// Replace the integer after each occurrence of `tag` with the sentinel `TT`.
/// The `sysUpTime` value counts hundredths of a second since the agent booted,
/// so it is wall-clock and differs run to run; everything else is stable.
///
/// Two render paths expose it: the manager reply varbind (`'TimeTicks',N`) and
/// the WALK line that prints `Oid = N` directly for `sysUpTime.0`.
fn mask_after(line: &str, tag: &str) -> String {
    let mut result = String::new();
    let mut rest = line;
    while let Some(idx) = rest.find(tag) {
        let (before, after) = rest.split_at(idx + tag.len());
        result.push_str(before);
        result.push_str("TT");
        rest = after.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    result.push_str(rest);
    result
}

/// Mask the bare `sysUpTime.0` value in the WALK line, which renders the
/// varbind as `[1,3,6,1,2,1,1,3,0] = <int>` (no `'TimeTicks'` type tag).
fn mask_uptime(line: &str) -> String {
    mask_after(line, "[1,3,6,1,2,1,1,3,0] = ")
}

/// A live SNMP agent + manager over loopback UDP produces byte-identical
/// GET / GETNEXT / GETBULK / SET results (and v1/v2c error_status mapping, and
/// MIB-walk ordering) on DREAM and OTP-29, modulo the wall-clock `TimeTicks`.
#[test]
fn dream_snmp_agent_get_getnext_getbulk_set_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_snmp_agent_get_getnext_getbulk_set_matches_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let Some(snmp_dir) = snmp_app_dir(&otp_root) else {
        eprintln!("skip: snmp app not found in the pinned OTP tree");
        return;
    };
    if !snmp_dir.join("priv/mibs/SNMPv2-MIB.bin").is_file() {
        eprintln!("skip: SNMPv2-MIB.bin not present in the pinned snmp app");
        return;
    }

    let dir = tempdir("driver");
    let script = dir.join("snmp_agent.escript");
    std::fs::write(&script, AGENT_ESCRIPT).expect("write agent escript");

    let otp_base = tempdir("otp-base");
    let dream_base = tempdir("dream-base");

    // Distinct UDP ports per VM so the two agents never collide on loopback,
    // and offset by the pid to avoid clashing with a concurrent test run.
    let base_port = 14000 + (std::process::id() % 1000);
    let otp_ag = base_port.to_string();
    let otp_mgr = (base_port + 1).to_string();
    let dr_ag = (base_port + 2).to_string();
    let dr_mgr = (base_port + 3).to_string();

    let otp = run_otp(
        &otp_root,
        &script,
        &[&otp_ag, &otp_mgr, otp_base.to_str().unwrap()],
    );
    let dream = run_dream(
        &otp_root,
        &script,
        &[&dr_ag, &dr_mgr, dream_base.to_str().unwrap()],
    );

    let otp_norm = normalize(&otp.stdout);
    let dream_norm = normalize(&dream.stdout);

    // Sanity: OTP must actually have run the agent (the GET line is the spine).
    assert!(
        otp_norm.contains("GET sysDescr.0: {ok,noError,0,"),
        "sanity: OTP agent did not return the expected sysDescr GET; \
         stdout was:\n{}",
        otp.stdout
    );

    assert_eq!(
        dream_norm, otp_norm,
        "live SNMP agent runtime diverged from C BEAM.\n\
         === DREAM ===\n{}\n=== OTP ===\n{}\n\
         (raw DREAM stdout for debugging:\n{}\n)",
        dream_norm, otp_norm, dream.stdout
    );
    assert_eq!(
        dream.code, otp.code,
        "snmp agent escript exit code diverged: dream={} otp={}",
        dream.code, otp.code
    );
}
