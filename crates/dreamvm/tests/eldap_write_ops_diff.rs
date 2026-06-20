//! Deep differential battery: every `eldap` write op, filter, search option,
//! and control BER-encodes byte-identically on DREAM vs C BEAM (OTP 29.0.1)
//! through the real `ELDAPv3` codec `.beam`.
//!
//! ## Relationship to `eldap_ber_encode_probe.rs`
//!
//! `eldap_ber_encode_probe.rs` proved the *bind + a few search filters + add +
//! del* encode path is BEAM-faithful, plus a live `simple_bind` round-trip over
//! gen_tcp. This battery goes wide on the rest of the LDAP protocol surface --
//! the operations and filter / control encodings that probe never touched:
//!
//! - WRITE ops: `add` (multi-attr), `delete`, `modify` (replace / add / delete /
//!   multi-op), `modify_dn` (with and without `newSuperior`), the
//!   `modify_password` extended op, `compare`, `unbind`.
//! - FILTERS: the full `Filter` CHOICE -- present, equality, greater-or-equal,
//!   less-or-equal, approx, the three substring positions (initial / any /
//!   final) plus all-three, extensibleMatch (full / rule-only / type-only /
//!   dnAttributes false), and the recursive boolean filters (`not` / `and` /
//!   `or`, plus a nested composite).
//! - SEARCH options: every `scope` (base / single / whole), every `deref`,
//!   `types_only`, size + time limits, an empty attribute list.
//! - CONTROLS: the paged-results control (with its nested
//!   `RealSearchControlValue`) and a non-critical control with no value.
//!
//! ## What this proves
//!
//! Every outbound `eldap` request funnels through one encode choke point
//! (`'ELDAPv3':encode('LDAPMessage', _)`, `eldap.erl:1518`). The driver below
//! assembles the exact `LDAPMessage` record `send_request/4` assembles for each
//! op -- including the `{control,F1,F2,F3} -> #'Control'{}` translation
//! (`eldap.erl:1507-1513`) and the same filter / modification records eldap's
//! public constructors produce (`eldap:mod_*`, `eldap:present`,
//! `eldap:equalityMatch`, `eldap:substrings`, `eldap:extensibleMatch`,
//! `eldap:'and'`/`'or'`/`'not'`). It runs the encode *on DREAM* through the real
//! codec `.beam` and asserts the bytes are byte-for-byte equal to OTP 29.0.1's.
//!
//! The likeliest real divergences this battery would surface are the
//! ModifyRequest modification-list encoding (nested SET OF + the enumerated
//! operation), the recursive boolean Filter encoding, and the extensibleMatch
//! context-tagged optional fields ([1] matchingRule, [2] type, [3] matchValue,
//! [4] dnAttributes).
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `eldap.erl:1501-1518` -- `send_request/4` assembles the `LDAPMessage`
//!   (protocolOp tuple + the `#'Control'{}` list) and encodes it.
//! - `eldap.erl:575-580` -- `m/3` builds `#'ModifyRequest_changes_SEQOF'{}`
//!   (the `mod_add`/`mod_delete`/`mod_replace` modification record).
//! - `eldap.erl:1374-1382` / `1455-1464` -- `do_modify_0` / `do_modify_dn_0`.
//! - `eldap.erl:1400-1411` -- `do_passwd_modify_0` (the PasswdModifyRequestValue
//!   nested encode + the ExtendedRequest wrapper, OID 1.3.6.1.4.1.4203.1.11.1).
//! - `eldap.erl:1149-1152` -- `exec_start_tls` (OID 1.3.6.1.4.1.1466.20037).
//! - `eldap.erl:793-907` -- the filter constructors.
//! - `eldap.erl:1995-1999` -- `paged_result_control/2` (OID
//!   1.2.840.113556.1.4.319, the nested `RealSearchControlValue`).
//!
//! ## OTP reference (how the expected hex was generated)
//!
//! An escript over the pinned OTP built the identical records (the same
//! `msg/2` + case bodies as `DRIVER_SRC` below) and printed each encode's hex.
//! The DREAM and OTP encodes share one record definition by construction.
//!
//! Skips clean when the pinned OTP toolchain / eldap app is absent.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// The driver. `run/1` takes a selector atom and returns the BER bytes of the
// LDAPMessage `eldap`'s send_request/4 assembles for that op, as a flat binary.
//
// `msg/2` mirrors eldap.erl:1501-1513: a `{Tag,Record}` protocolOp, or a
// `{Tag,Record,Controls0}` triple whose `{control,F1,F2,F3}` tuples become
// `#'Control'{}` records. The filter / modification records come straight from
// eldap's public constructors, so the DREAM-side and OTP-side records are one
// definition.
// ---------------------------------------------------------------------------
const DRIVER_SRC: &str = r#"-module(eldap_write_probe).
-export([run/1]).
-include_lib("eldap/ebin/ELDAPv3.hrl").

run(Sel) -> iolist_to_binary(enc(msg_for(Sel))).

enc(M) -> {ok, Bytes} = 'ELDAPv3':encode('LDAPMessage', M), Bytes.

%% eldap.erl:1501-1513 send_request/4: protocolOp + #'Control'{} assembly.
msg(Id, {T, P}) ->
    #'LDAPMessage'{messageID = Id, protocolOp = {T, P}};
msg(Id, {T, P, Controls0}) ->
    Controls = [#'Control'{controlType=F1, criticality=F2, controlValue=F3}
                || {control,F1,F2,F3} <- Controls0],
    #'LDAPMessage'{messageID = Id, protocolOp = {T, P}, controls = Controls}.

%% do_search_0 the way eldap.erl:1259-1267 builds it, with overridable opts.
search(Id, Filter) -> search(Id, Filter, []).
search(Id, Filter, Opts) ->
    Req = #'SearchRequest'{
        baseObject  = proplists:get_value(base, Opts, "dc=example,dc=com"),
        scope       = proplists:get_value(scope, Opts, wholeSubtree),
        derefAliases= proplists:get_value(deref, Opts, neverDerefAliases),
        sizeLimit   = proplists:get_value(size_limit, Opts, 0),
        timeLimit   = proplists:get_value(timeout, Opts, 0),
        typesOnly   = proplists:get_value(types_only, Opts, false),
        filter      = Filter,
        attributes  = proplists:get_value(attributes, Opts, ["cn","mail"])},
    case proplists:get_value(controls, Opts, []) of
        [] -> msg(Id, {searchRequest, Req});
        C  -> msg(Id, {searchRequest, Req, C})
    end.

passwd_value() ->
    R = #'PasswdModifyRequestValue'{userIdentity="cn=jdoe,dc=example,dc=com",
                                    oldPasswd="oldpw", newPasswd="newpw"},
    {ok, B} = 'ELDAPv3':encode('PasswdModifyRequestValue', R),
    B.

paged_value() ->
    R = #'RealSearchControlValue'{size=100, cookie=""},
    {ok, B} = 'ELDAPv3':encode('RealSearchControlValue', R),
    B.

%% ---- WRITE ops -------------------------------------------------------------
msg_for(add) ->
    msg(6, {addRequest,
      #'AddRequest'{entry="cn=jdoe,dc=example,dc=com",
        attributes=[{'AddRequest_attributes',"objectClass",["person","top"]},
                    {'AddRequest_attributes',"cn",["jdoe"]},
                    {'AddRequest_attributes',"sn",["Doe"]}]}});
msg_for(del) ->
    msg(7, {delRequest, "cn=jdoe,dc=example,dc=com"});
msg_for(modify_replace) ->
    msg(8, {modifyRequest,
      #'ModifyRequest'{object="cn=jdoe,dc=example,dc=com",
        changes=[eldap:mod_replace("telephoneNumber", ["555 555 00"])]}});
msg_for(modify_add) ->
    msg(9, {modifyRequest,
      #'ModifyRequest'{object="cn=jdoe,dc=example,dc=com",
        changes=[eldap:mod_add("description", ["LDAP hacker"])]}});
msg_for(modify_delete) ->
    msg(10, {modifyRequest,
      #'ModifyRequest'{object="cn=jdoe,dc=example,dc=com",
        changes=[eldap:mod_delete("mail", [])]}});
msg_for(modify_multi) ->
    msg(11, {modifyRequest,
      #'ModifyRequest'{object="cn=jdoe,dc=example,dc=com",
        changes=[eldap:mod_replace("telephoneNumber", ["555 555 00"]),
                 eldap:mod_add("description", ["LDAP Hacker","admin"]),
                 eldap:mod_delete("mail", [])]}});
msg_for(modify_dn) ->
    msg(12, {modDNRequest,
      #'ModifyDNRequest'{entry="cn=jdoe,ou=people,dc=example,dc=com",
                         newrdn="cn=jrdoe", deleteoldrdn=true,
                         newSuperior="ou=staff,dc=example,dc=com"}});
msg_for(modify_dn_no_superior) ->
    msg(13, {modDNRequest,
      #'ModifyDNRequest'{entry="cn=jdoe,ou=people,dc=example,dc=com",
                         newrdn="cn=jrdoe", deleteoldrdn=false,
                         newSuperior=asn1_NOVALUE}});
msg_for(passwd_modify) ->
    msg(14, {extendedReq,
      #'ExtendedRequest'{requestName="1.3.6.1.4.1.4203.1.11.1",
                         requestValue=passwd_value()}});
msg_for(start_tls) ->
    msg(15, {extendedReq,
      #'ExtendedRequest'{requestName="1.3.6.1.4.1.1466.20037"}});
msg_for(compare) ->
    msg(16, {compareRequest,
      #'CompareRequest'{entry="cn=jdoe,dc=example,dc=com",
        ava=#'AttributeValueAssertion'{attributeDesc="cn",assertionValue="jdoe"}}});
msg_for(unbind) ->
    msg(17, {unbindRequest, ""});

%% ---- FILTERS ---------------------------------------------------------------
msg_for(filter_present)        -> search(20, eldap:present("objectClass"));
msg_for(filter_equality)       -> search(21, eldap:equalityMatch("cn","jdoe"));
msg_for(filter_greater)        -> search(22, eldap:greaterOrEqual("age","18"));
msg_for(filter_less)           -> search(23, eldap:lessOrEqual("age","65"));
msg_for(filter_approx)         -> search(24, eldap:approxMatch("sn","Doe"));
msg_for(filter_substr_initial) -> search(25, eldap:substrings("cn",[{initial,"To"}]));
msg_for(filter_substr_any)     -> search(26, eldap:substrings("cn",[{any,"kv"}]));
msg_for(filter_substr_final)   -> search(27, eldap:substrings("cn",[{final,"st"}]));
msg_for(filter_substr_all)     -> search(28, eldap:substrings("cn",
                                      [{initial,"To"},{any,"kv"},{final,"st"}]));
msg_for(filter_ext_full)       -> search(29, eldap:extensibleMatch("Bar",
                                      [{matchingRule,"caseExactMatch"},{type,"sn"},
                                       {dnAttributes,true}]));
msg_for(filter_ext_rule_only)  -> search(30, eldap:extensibleMatch("Bar",
                                      [{matchingRule,"2.5.13.5"}]));
msg_for(filter_ext_type_only)  -> search(31, eldap:extensibleMatch("Bar",[{type,"sn"}]));
msg_for(filter_ext_dnattr_false) -> search(32, eldap:extensibleMatch("Bar",
                                      [{type,"sn"},{dnAttributes,false}]));
msg_for(filter_not)            -> search(33, eldap:'not'(eldap:present("telephoneNumber")));
msg_for(filter_and)            -> search(34, eldap:'and'([eldap:present("objectClass"),
                                      eldap:equalityMatch("cn","jdoe")]));
msg_for(filter_or)             -> search(35, eldap:'or'([eldap:present("mail"),
                                      eldap:present("telephoneNumber")]));
msg_for(filter_nested)         -> search(36, eldap:'and'([
                                      eldap:equalityMatch("objectClass","person"),
                                      eldap:'or'([eldap:present("mail"),
                                          eldap:'not'(eldap:present("telephoneNumber"))])]));

%% ---- SEARCH options --------------------------------------------------------
msg_for(search_scope_base)     -> search(40, eldap:present("objectClass"), [{scope, baseObject}]);
msg_for(search_scope_single)   -> search(41, eldap:present("objectClass"), [{scope, singleLevel}]);
msg_for(search_deref_always)   -> search(42, eldap:present("objectClass"), [{deref, derefAlways}]);
msg_for(search_deref_finding)  -> search(43, eldap:present("objectClass"), [{deref, derefFindingBaseObj}]);
msg_for(search_deref_searching)-> search(44, eldap:present("objectClass"), [{deref, derefInSearching}]);
msg_for(search_types_only)     -> search(45, eldap:present("objectClass"), [{types_only, true}]);
msg_for(search_size_time)      -> search(46, eldap:present("objectClass"),
                                      [{size_limit, 100}, {timeout, 30}]);
msg_for(search_no_attrs)       -> search(47, eldap:present("objectClass"), [{attributes, []}]);

%% ---- CONTROLS --------------------------------------------------------------
msg_for(search_paged)          -> search(48, eldap:present("objectClass"),
                                      [{controls, [{control, "1.2.840.113556.1.4.319", true,
                                                    paged_value()}]}]);
msg_for(search_ctrl_noncrit)   -> search(49, eldap:present("objectClass"),
                                      [{controls, [{control, "1.2.840.113556.1.4.473", false,
                                                    asn1_NOVALUE}]}]).
"#;

// OTP 29.0.1 reference bytes (lowercase hex), captured by driving the identical
// `msg/2` + case bodies on the pinned OTP. Keyed by the `run/1` selector atom.
const REFERENCE: &[(&str, &str)] = &[
    (
        "add",
        "305b02010668560419636e3d6a646f652c64633d6578616d706c652c64633d636f6d3039301c040b6f626a656374436c617373310d0406706572736f6e0403746f70300c0402636e310604046a646f65300b0402736e31050403446f65",
    ),
    (
        "del",
        "301e0201074a19636e3d6a646f652c64633d6578616d706c652c64633d636f6d",
    ),
    (
        "modify_replace",
        "304802010866430419636e3d6a646f652c64633d6578616d706c652c64633d636f6d302630240a0102301f040f74656c6570686f6e654e756d626572310c040a35353520353535203030",
    ),
    (
        "modify_add",
        "304502010966400419636e3d6a646f652c64633d6578616d706c652c64633d636f6d302330210a0100301c040b6465736372697074696f6e310d040b4c444150206861636b6572",
    ),
    (
        "modify_delete",
        "303102010a662c0419636e3d6a646f652c64633d6578616d706c652c64633d636f6d300f300d0a0101300804046d61696c3100",
    ),
    (
        "modify_multi",
        "30818102010b667c0419636e3d6a646f652c64633d6578616d706c652c64633d636f6d305f30240a0102301f040f74656c6570686f6e654e756d626572310c040a3535352035353520303030280a01003023040b6465736372697074696f6e3114040b4c444150204861636b6572040561646d696e300d0a0101300804046d61696c3100",
    ),
    (
        "modify_dn",
        "305302010c6c4e0423636e3d6a646f652c6f753d70656f706c652c64633d6578616d706c652c64633d636f6d0408636e3d6a72646f650101ff801a6f753d73746166662c64633d6578616d706c652c64633d636f6d",
    ),
    (
        "modify_dn_no_superior",
        "303702010d6c320423636e3d6a646f652c6f753d70656f706c652c64633d6578616d706c652c64633d636f6d0408636e3d6a72646f65010100",
    ),
    (
        "passwd_modify",
        "304b02010e77468017312e332e362e312e342e312e343230332e312e31312e31812b30298019636e3d6a646f652c64633d6578616d706c652c64633d636f6d81056f6c64707782056e65777077",
    ),
    (
        "start_tls",
        "301d02010f77188016312e332e362e312e342e312e313436362e3230303337",
    ),
    (
        "compare",
        "302c0201106e270419636e3d6a646f652c64633d6578616d706c652c64633d636f6d300a0402636e04046a646f65",
    ),
    ("unbind", "30050201114200"),
    (
        "filter_present",
        "3040020114633b041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100870b6f626a656374436c617373300a0402636e04046d61696c",
    ),
    (
        "filter_equality",
        "303f020115633a041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a30a0402636e04046a646f65300a0402636e04046d61696c",
    ),
    (
        "filter_greater",
        "303e0201166339041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a509040361676504023138300a0402636e04046d61696c",
    ),
    (
        "filter_less",
        "303e0201176339041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a609040361676504023635300a0402636e04046d61696c",
    ),
    (
        "filter_approx",
        "303e0201186339041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a8090402736e0403446f65300a0402636e04046d61696c",
    ),
    (
        "filter_substr_initial",
        "303f020119633a041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a40a0402636e30048002546f300a0402636e04046d61696c",
    ),
    (
        "filter_substr_any",
        "303f02011a633a041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a40a0402636e300481026b76300a0402636e04046d61696c",
    ),
    (
        "filter_substr_final",
        "303f02011b633a041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a40a0402636e300482027374300a0402636e04046d61696c",
    ),
    (
        "filter_substr_all",
        "304702011c6342041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a4120402636e300c8002546f81026b7682027374300a0402636e04046d61696c",
    ),
    (
        "filter_ext_full",
        "305102011d634c041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a91c810e6361736545786163744d617463688202736e83034261728401ff300a0402636e04046d61696c",
    ),
    (
        "filter_ext_rule_only",
        "304402011e633f041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a90f8108322e352e31332e358303426172300a0402636e04046d61696c",
    ),
    (
        "filter_ext_type_only",
        "303e02011f6339041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a9098202736e8303426172300a0402636e04046d61696c",
    ),
    (
        "filter_ext_dnattr_false",
        "303e0201206339041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a9098202736e8303426172300a0402636e04046d61696c",
    ),
    (
        "filter_not",
        "30460201216341041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a211870f74656c6570686f6e654e756d626572300a0402636e04046d61696c",
    ),
    (
        "filter_and",
        "304e0201226349041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a019870b6f626a656374436c617373a30a0402636e04046a646f65300a0402636e04046d61696c",
    ),
    (
        "filter_or",
        "304c0201236347041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a11787046d61696c870f74656c6570686f6e654e756d626572300a0402636e04046d61696c",
    ),
    (
        "filter_nested",
        "30670201246362041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a032a315040b6f626a656374436c6173730406706572736f6ea11987046d61696ca211870f74656c6570686f6e654e756d626572300a0402636e04046d61696c",
    ),
    (
        "search_scope_base",
        "3040020128633b041164633d6578616d706c652c64633d636f6d0a01000a0100020100020100010100870b6f626a656374436c617373300a0402636e04046d61696c",
    ),
    (
        "search_scope_single",
        "3040020129633b041164633d6578616d706c652c64633d636f6d0a01010a0100020100020100010100870b6f626a656374436c617373300a0402636e04046d61696c",
    ),
    (
        "search_deref_always",
        "304002012a633b041164633d6578616d706c652c64633d636f6d0a01020a0103020100020100010100870b6f626a656374436c617373300a0402636e04046d61696c",
    ),
    (
        "search_deref_finding",
        "304002012b633b041164633d6578616d706c652c64633d636f6d0a01020a0102020100020100010100870b6f626a656374436c617373300a0402636e04046d61696c",
    ),
    (
        "search_deref_searching",
        "304002012c633b041164633d6578616d706c652c64633d636f6d0a01020a0101020100020100010100870b6f626a656374436c617373300a0402636e04046d61696c",
    ),
    (
        "search_types_only",
        "304002012d633b041164633d6578616d706c652c64633d636f6d0a01020a01000201000201000101ff870b6f626a656374436c617373300a0402636e04046d61696c",
    ),
    (
        "search_size_time",
        "304002012e633b041164633d6578616d706c652c64633d636f6d0a01020a010002016402011e010100870b6f626a656374436c617373300a0402636e04046d61696c",
    ),
    (
        "search_no_attrs",
        "303602012f6331041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100870b6f626a656374436c6173733000",
    ),
    (
        "search_paged",
        "3068020130633b041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100870b6f626a656374436c617373300a0402636e04046d61696ca02630240416312e322e3834302e3131333535362e312e342e3331390101ff040730050201640400",
    ),
    (
        "search_ctrl_noncrit",
        "305c020131633b041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100870b6f626a656374436c617373300a0402636e04046d61696ca01a30180416312e322e3834302e3131333535362e312e342e343733",
    ),
];

// ---------------------------------------------------------------------------
// Harness helpers (same shape as eldap_ber_encode_probe.rs).
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn eldap_ebin(otp_root: &Path) -> Option<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let read = std::fs::read_dir(&lib_dir).ok()?;
    read.filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("eldap-"))
        })
        .map(|p| p.join("ebin"))
        .filter(|p| p.is_dir())
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str, extra_args: &[&Path]) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let mut cmd = Command::new(erlc);
    cmd.arg("-o").arg(dir);
    for a in extra_args {
        cmd.arg("-I").arg(a);
    }
    cmd.arg(&erl);
    let status = cmd.status().expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "eldap_write_probe_kernel_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    }
}

fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 50 {
                    return Err("scheduler drained repeatedly; encode did not complete".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 2000000 slots".into())
}

fn encode_pdu(
    sched: &mut Scheduler,
    module: &DreamModule,
    selector: &str,
) -> Result<Vec<u8>, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let sel_atom = sched
        .atom_table()
        .intern(selector)
        .expect("intern selector");
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![Term::atom_indexed(sel_atom)],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(sched, &entry)?;
    match result.view() {
        ReprView::Binary(bytes) => Ok(bytes.to_vec()),
        other => Err(format!(
            "eldap_write_probe:run({selector}) must return a binary; got {other:?}"
        )),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Every probed eldap write op / filter / search option / control BER-encodes
/// byte-identically to OTP 29.0.1 through the real `ELDAPv3` codec on DREAM.
#[test]
fn eldap_write_ops_and_filters_ber_encode_byte_identical_to_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }
    let Some(eldap_ebin) = eldap_ebin(&otp_root) else {
        eprintln!("SKIP: eldap app ebin (with ELDAPv3.beam) not found");
        return;
    };

    let dir = unique_tmpdir("eldap-write");

    let lib_root = otp_root.join("lib");
    compile(
        &erlc,
        &dir,
        "eldap_write_probe",
        DRIVER_SRC,
        &[lib_root.as_path()],
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(eldap_ebin.clone());
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before eldap write probe");

    let probe_bytes = std::fs::read(dir.join("eldap_write_probe.beam")).expect("read driver .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse driver .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower driver module");
    sched.register_module(Arc::new(module.clone()));

    let mut failures = Vec::new();
    for (selector, expected_hex) in REFERENCE {
        match encode_pdu(&mut sched, &module, selector) {
            Ok(bytes) => {
                let got = hex(&bytes);
                if &got.as_str() != expected_hex {
                    failures.push(format!(
                        "  {selector}:\n    DREAM: {got}\n    OTP:   {expected_hex}"
                    ));
                }
            }
            Err(e) => failures.push(format!("  {selector}: encode failed: {e}")),
        }
    }

    assert!(
        failures.is_empty(),
        "eldap write-op / filter / control BER encode diverged from OTP 29.0.1:\n{}",
        failures.join("\n")
    );
}
