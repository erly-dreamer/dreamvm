#!/usr/bin/env escript
%%! -noshell
%%
%% Regenerates the pkix_constraints differential fixtures (the constraint /
%% verify_fun / CRL probe DERs) using OTP's OWN test-cert generator
%% (`public_key:pkix_test_data`-style `pubkey_cert:gen_test_certs/1` +
%% hand-built CRLs over `#'TBSCertList'{}` records). OTP signs every cert
%% (`public_key:pkix_sign/2`) and encodes every CRL
%% (`public_key:der_encode/2`); the one hand-fed byte string is the pre-encoded
%% DER NULL body of `unknown_critical_ext/0`, which OTP's extension encoder
%% embeds verbatim.
%%
%% WHY THIS EXISTS: the original fixtures were generated with the
%% `pkix_test_data` default validity window (now-1d .. now+7d), so they expired
%% as the wall clock crossed their `notAfter` and the `cert_expired` check in
%% `pubkey_cert:validate_time/3` (which reads `calendar:universal_time/0`
%% directly -- there is NO validation-time option on
%% `public_key:pkix_path_validation/3`) started firing first and masking the
%% real constraint verdict. This generator pins a LONG finite validity window
%% (2020-01-01 .. 2048-12-31, both UTCTime) and a matching far-future CRL
%% `nextUpdate`, so the probes assert the REAL constraint whenever they run
%% inside that window. The window and the freshness cutoff are finite: past
%% 2048-12-31 these fixtures expire like any other cert.
%%
%% Run under the mise-pinned OTP (`mise.toml`; `mise exec -- escript
%% gen_pkix_fixtures.escript` from this directory). The committed fixtures were
%% generated when the workspace pinned OTP 29.0.1. The script writes the DERs
%% into the directory it lives in and checks each live OTP verdict against the
%% `Expected` value in its own `constraint_cases/1` and `crl_case/1` tables
%% (mirrored in this directory's PROVENANCE.md); the former
%% `crates/dreamvm/tests/pkix_*_diff.rs` consumer tables no longer exist in the
%% tree. If a verdict does not match, the fixture is unfaithful: fix the
%% generator, do not weaken the probe.

-include_lib("public_key/include/public_key.hrl").

%% Far-future validity: notBefore in the past, notAfter decades out, both within
%% the UTCTime range (year < 2049) so the on-the-wire encoding matches the
%% original fixtures' UTCTime validity.
-define(VALIDITY, {{2020, 1, 1}, {2048, 12, 31}}).
-define(P256, {1, 2, 840, 10045, 3, 1, 7}).

main(_) ->
    Dir = filename:dirname(escript:script_name()),
    StageDir = filename:join(Dir, ".staging_" ++ os:getpid()),
    ok = filelib:ensure_dir(filename:join(StageDir, "placeholder")),
    io:format("staging fixtures in ~ts~n", [StageDir]),
    try
        ConstraintFiles = constraint_cases(StageDir),
        CrlFiles = crl_case(StageDir),
        AllFiles = ConstraintFiles ++ CrlFiles,
        io:format("~npublishing ~p fixtures to ~ts~n", [length(AllFiles), Dir]),
        lists:foreach(fun(Name) ->
            ok = file:rename(filename:join(StageDir, Name), filename:join(Dir, Name))
        end, AllFiles),
        io:format("~n== done ==~n", []),
        ok
    after
        cleanup_dir(StageDir)
    end.

%% Base cert options shared by every generated cert: far-future validity, an
%% explicit P-256 key + SHA-256 digest (matches the original ECDSA-P256/SHA-256
%% provenance; the default key gen picks the first curve crypto offers, which is
%% not deterministic across builds).
base_opts() ->
    [{validity, ?VALIDITY}, {key, {namedCurve, ?P256}}, {digest, sha256}].

%% ---------------------------------------------------------------------------
%% Path-validation constraint cases. Each is a {root, chain} pair fed to
%% public_key:pkix_path_validation/3. The violating extension lives on the
%% intermediate (or leaf) exactly as the original fixtures' PROVENANCE records.
%% ---------------------------------------------------------------------------

constraint_cases(StageDir) ->
    io:format("~n-- constraint cases (pkix_path_validation/3) --~n", []),
    Cases = [
        {"baseline", ok, chain(base_opts(), [base_opts()], base_opts())},
        {"keyusage_no_certsign", {bad_cert, invalid_key_usage},
            chain(base_opts(), [base_opts() ++ [{extensions, [keyusage(no_certsign)]}]],
                base_opts())},
        {"unknown_critical_ext", {bad_cert, unknown_critical_extension},
            chain(base_opts(), [base_opts()],
                base_opts() ++ [{extensions, [unknown_critical_ext()]}])},
        {"ca_false_intermediate", {bad_cert, missing_basic_constraint},
            chain(base_opts(), [base_opts() ++ [{extensions, [basic_constraints(false, none)]}]],
                base_opts())},
        {"pathlen_violation", {bad_cert, max_path_length_reached},
            chain(base_opts(),
                [base_opts() ++ [{extensions, [basic_constraints(true, 0)]}], base_opts()],
                base_opts())},
        {"nameconstraint_excluded", {bad_cert, name_not_permitted},
            chain(base_opts(), [base_opts() ++ [{extensions, [name_constraints()]}]],
                base_opts() ++ [{extensions, [san_dns("evil.example.org")]}])},
        {"nameconstraint_permitted", ok,
            chain(base_opts(), [base_opts() ++ [{extensions, [name_constraints()]}]],
                base_opts() ++ [{extensions, [san_dns("host.example.com")]}])}
    ],
    lists:flatmap(fun({Name, Expected, {RootDer, ChainDers}}) ->
        Verdict = pkix_path_validation(RootDer, ChainDers),
        io:format("  ~-26s -> ~p~n", [Name, Verdict]),
        case Verdict =:= Expected of
            true -> ok;
            false -> error({constraint_verdict_mismatch, Name, Expected, Verdict})
        end,
        RootName = Name ++ "_root.der",
        write(StageDir, RootName, RootDer),
        [RootName | write_chain(StageDir, Name, ChainDers)]
    end, Cases).

%% Build a root->...->leaf chain via OTP's gen_test_certs, then return
%% {RootDer, [ChainDers]} ordered root->leaf (root excluded from the chain list,
%% leaf last) -- exactly the shape the probes read as <case>_root.der +
%% <case>_chainN.der. We re-derive the order from the issuer/subject linkage so
%% we never depend on gen_test_certs' internal cacerts layout.
chain(RootOpts, IntermediateOptsList, PeerOpts) ->
    Conf = pubkey_cert:gen_test_certs(#{root => RootOpts,
                                        intermediates => IntermediateOptsList,
                                        peer => PeerOpts}),
    LeafDer = proplists:get_value(cert, Conf),
    CaCerts = proplists:get_value(cacerts, Conf),
    AllCerts = lists:usort([LeafDer | CaCerts]),
    RootDer = find_root(AllCerts),
    Ordered = order_chain(RootDer, AllCerts),
    %% Ordered is root->leaf inclusive; the chain list drops the root.
    [RootDer | ChainDers] = Ordered,
    {RootDer, ChainDers}.

%% The self-issued cert (issuer == subject) is the trust anchor. This is a
%% name check within the generated roster; it verifies no signature.
find_root(Certs) ->
    [Root] = [C || C <- Certs, is_self_issued(C)],
    Root.

is_self_issued(Der) ->
    #'OTPCertificate'{tbsCertificate = #'OTPTBSCertificate'{issuer = I, subject = S}} =
        public_key:pkix_decode_cert(Der, otp),
    I =:= S.

%% Walk issuer->subject from the root down to the leaf.
order_chain(RootDer, Certs) ->
    order_chain(subject_of(RootDer), Certs -- [RootDer], [RootDer]).

order_chain(_PrevSubject, [], Acc) ->
    lists:reverse(Acc);
order_chain(PrevSubject, Remaining, Acc) ->
    case [C || C <- Remaining, issuer_of(C) =:= PrevSubject] of
        [Next] ->
            order_chain(subject_of(Next), Remaining -- [Next], [Next | Acc]);
        Other ->
            error({ambiguous_or_broken_chain, length(Other)})
    end.

subject_of(Der) ->
    #'OTPCertificate'{tbsCertificate = #'OTPTBSCertificate'{subject = S}} =
        public_key:pkix_decode_cert(Der, otp),
    S.

issuer_of(Der) ->
    #'OTPCertificate'{tbsCertificate = #'OTPTBSCertificate'{issuer = I}} =
        public_key:pkix_decode_cert(Der, otp),
    I.

pkix_path_validation(RootDer, ChainDers) ->
    case public_key:pkix_path_validation(RootDer, ChainDers, []) of
        {ok, _} -> ok;
        {error, {bad_cert, Reason}} -> {bad_cert, Reason};
        Other -> {other, Other}
    end.

%% ---------------------------------------------------------------------------
%% Extension builders (the violating extensions, byte-for-byte the constraint
%% the probe asserts on).
%% ---------------------------------------------------------------------------

%% CA keyUsage WITHOUT keyCertSign -> invalid_key_usage when it signs the leaf.
keyusage(no_certsign) ->
    #'Extension'{extnID = ?'id-ce-keyUsage',
                 extnValue = [digitalSignature, cRLSign],
                 critical = false}.

%% An unknown extension marked critical on the leaf -> unknown_critical_extension.
%% The extnValue body is the one pre-encoded DER blob in this generator (a DER
%% NULL); OTP's extension encoder embeds it verbatim in the signed cert.
unknown_critical_ext() ->
    #'Extension'{extnID = {1, 3, 6, 1, 4, 1, 99999, 1},
                 extnValue = <<5, 0>>,            %% DER NULL as the octet body
                 critical = true}.

%% basicConstraints override: cA=false (-> missing_basic_constraint) or
%% cA=true with a pathLenConstraint (-> max_path_length_reached when violated).
basic_constraints(CA, none) ->
    #'Extension'{extnID = ?'id-ce-basicConstraints',
                 extnValue = #'BasicConstraints'{cA = CA},
                 critical = true};
basic_constraints(CA, PathLen) when is_integer(PathLen) ->
    #'Extension'{extnID = ?'id-ce-basicConstraints',
                 extnValue = #'BasicConstraints'{cA = CA, pathLenConstraint = PathLen},
                 critical = true}.

%% nameConstraints permitting only dNSName:example.com (and its subtree).
name_constraints() ->
    #'Extension'{extnID = ?'id-ce-nameConstraints',
                 extnValue = #'NameConstraints'{
                     permittedSubtrees = [#'GeneralSubtree'{base = {dNSName, "example.com"}}]},
                 critical = true}.

%% A leaf subjectAltName with a single dNSName (replaces the default SAN).
san_dns(Name) ->
    #'Extension'{extnID = ?'id-ce-subjectAltName',
                 extnValue = [{dNSName, Name}],
                 critical = false}.

%% ---------------------------------------------------------------------------
%% CRL case: a root (the CRL signer), a leaf it issued, a CRL revoking the
%% leaf's serial, and an empty CRL from the same signer. The CRLs carry a
%% far-future nextUpdate so `pubkey_crl:fresh_crl/3` keeps treating them as
%% fresh, and the certs carry the far-future validity so the leaf is not
%% expired when its revocation status is checked.
%% ---------------------------------------------------------------------------

crl_case(StageDir) ->
    io:format("~n-- CRL case (pkix_crl_verify/2, pkix_crls_validate/3) --~n", []),
    %% Root WITH its private key (pkix_test_root_cert returns both); gen_test_certs
    %% accepts the pre-made root map, so the leaf is issued by this exact key and
    %% we can sign the CRLs with it.
    #{cert := RootDer, key := RootKey} =
        public_key:pkix_test_root_cert("CRL ROOT CA", base_opts()),
    Conf = pubkey_cert:gen_test_certs(#{root => #{cert => RootDer, key => RootKey},
                                        intermediates => [],
                                        peer => base_opts()}),
    LeafDer = proplists:get_value(cert, Conf),
    Serial = leaf_serial(LeafDer),
    IssuerName = plain_subject(RootDer),

    RevokedCrlDer = build_crl(IssuerName, RootKey,
        [#'TBSCertList_revokedCertificates_SEQOF'{
            userCertificate = Serial,
            revocationDate = {utcTime, "200101130000Z"},
            crlEntryExtensions = asn1_NOVALUE}]),
    EmptyCrlDer = build_crl(IssuerName, RootKey, asn1_NOVALUE),

    %% Verify live OTP verdicts before staging files for publication.
    RevokedCrl = public_key:der_decode('CertificateList', RevokedCrlDer),
    EmptyCrl = public_key:der_decode('CertificateList', EmptyCrlDer),
    Leaf = public_key:pkix_decode_cert(LeafDer, otp),
    Root = public_key:pkix_decode_cert(RootDer, otp),
    IssuerFun = {fun(_, _, _, _) -> {ok, Root, []} end, []},
    DP = #'DistributionPoint'{},

    Checks = [
        {"crl_verify_correct_signer", true,
            public_key:pkix_crl_verify(RevokedCrl, RootDer)},
        {"crl_verify_wrong_signer", false,
            public_key:pkix_crl_verify(RevokedCrl, LeafDer)},
        {"crls_validate_revoked", {bad_cert, {revoked, unspecified}},
            public_key:pkix_crls_validate(Leaf,
                [{DP, {RevokedCrlDer, RevokedCrl}}], [{issuer_fun, IssuerFun}])},
        {"crls_validate_not_revoked", valid,
            public_key:pkix_crls_validate(Leaf,
                [{DP, {EmptyCrlDer, EmptyCrl}}], [{issuer_fun, IssuerFun}])},
        {"crls_validate_no_crls", {bad_cert, revocation_status_undetermined},
            public_key:pkix_crls_validate(Leaf, [], [{issuer_fun, IssuerFun}])}
    ],
    lists:foreach(fun({Label, Expected, Actual}) ->
        io:format("  ~-26s -> ~p~n", [Label, Actual]),
        case Actual =:= Expected of
            true -> ok;
            false -> error({crl_verdict_mismatch, Label, Expected, Actual})
        end
    end, Checks),

    Files = [
        {"crl_root.der", RootDer},
        {"crl_leaf.der", LeafDer},
        {"crl_revoked.der", RevokedCrlDer},
        {"crl_empty.der", EmptyCrlDer}
    ],
    lists:map(fun({Name, Der}) ->
        write(StageDir, Name, Der),
        Name
    end, Files).

build_crl(IssuerName, RootKey, Revoked) ->
    TBS = #'TBSCertList'{
        version = v2,
        signature = #'TBSCertList_signature'{algorithm = ?'ecdsa-with-SHA256'},
        issuer = IssuerName,
        thisUpdate = {utcTime, "200101130000Z"},
        nextUpdate = {utcTime, "481231130000Z"},
        revokedCertificates = Revoked,
        crlExtensions = asn1_NOVALUE},
    TBSDer = public_key:der_encode('TBSCertList', TBS),
    Sig = public_key:sign(TBSDer, sha256, RootKey),
    CRL = #'CertificateList'{
        tbsCertList = TBS,
        signatureAlgorithm =
            #'CertificateList_algorithmIdentifier'{algorithm = ?'ecdsa-with-SHA256'},
        signature = Sig},
    public_key:der_encode('CertificateList', CRL).

leaf_serial(Der) ->
    #'OTPCertificate'{tbsCertificate = #'OTPTBSCertificate'{serialNumber = S}} =
        public_key:pkix_decode_cert(Der, otp),
    S.

%% The CRL issuer must byte-match the signer cert's subject in the PKIX (plain)
%% rdnSequence form, which is what der_encode('TBSCertList', _) expects.
plain_subject(Der) ->
    #'Certificate'{tbsCertificate = #'TBSCertificate'{subject = S}} =
        public_key:pkix_decode_cert(Der, plain),
    S.

%% ---------------------------------------------------------------------------
%% IO helpers.
%% ---------------------------------------------------------------------------

write_chain(Dir, Name, ChainDers) ->
    {Files, _} = lists:mapfoldl(fun(Der, I) ->
        Filename = Name ++ "_chain" ++ integer_to_list(I) ++ ".der",
        write(Dir, Filename, Der),
        {Filename, I + 1}
    end, 0, ChainDers),
    Files.

write(Dir, Name, Der) ->
    ok = file:write_file(filename:join(Dir, Name), Der).

cleanup_dir(Dir) ->
    case file:list_dir(Dir) of
        {ok, Names} ->
            lists:foreach(fun(N) -> _ = file:delete(filename:join(Dir, N)) end, Names),
            _ = file:del_dir(Dir);
        {error, _} ->
            ok
    end.
