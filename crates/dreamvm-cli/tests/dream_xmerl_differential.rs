//! Differential sweep of `xmerl` (XML parsing / XPath / export / SAX) vs
//! OTP 29.0.1.
//!
//! `xmerl` is pure OTP stdlib bytecode -- there are no Rust xmerl BIFs. The
//! scanner (`xmerl_scan`), XPath engine (`xmerl_xpath`), exporters
//! (`xmerl_xml` / `xmerl_html`), and the SAX parser (`xmerl_sax_parser`) all
//! run as `.beam` over DREAM's `unicode` / `string` / `lists` / `binary`
//! machinery. Any divergence in a parse tree, an XPath result, an exported
//! document, or a SAX event therefore routes into DREAM's loader / interp /
//! string-BIF layer, never into an xmerl BIF. xmerl backs SOAP, SAML, RSS, and
//! config parsing, so a missed namespace, a wrong entity expansion, or a wrong
//! XPath axis result is a real, load-bearing bug.
//!
//! ## Surface covered
//!
//! Scan / document model (`xmerl_scan:string/2`): the `#xmlElement{}` /
//! `#xmlText{}` / `#xmlAttribute{}` / `#xmlComment{}` / `#xmlPI{}` tree.
//! Built-in entities (`&amp; &lt; &gt; &quot; &apos;`), numeric char refs
//! (decimal `&#65;` + hex `&#x41;` + supplementary), CDATA sections (incl.
//! adjacency to text), comments, processing instructions, mixed content, the
//! `space` option (`preserve` / `normalize`), attribute value normalization
//! (tab / newline -> space), the `#xmlDecl{}`, and a custom-DTD-entity document
//! (xmerl's default `entities_not_allowed` rejection). Namespaces: default-ns
//! inheritance through nesting + override + un-declaration, prefixed elements +
//! attributes, the `nsinfo` / `namespace` / `expanded_name` fields under
//! `namespace_conformant` true / false, and a real SOAP envelope.
//!
//! XPath (`xmerl_xpath:string/2`): `//e`, `/r/c`, `@attr`, `text()`, `node()`,
//! `*`, `[predicate]` (attribute, numeric, comparison), `[position()]` / `[n]`
//! / `last()`, the `descendant::` / `following-sibling::` / `preceding-sibling::`
//! / `ancestor::` axes, and the `count()` / `name()` / `local-name()` /
//! `string()` / `contains()` / `starts-with()` functions.
//!
//! Export (`xmerl:export/2`): round-trip a parsed tree back to XML
//! (`xmerl_xml`) and HTML (`xmerl_html`), incl. entity re-escaping and
//! namespace declarations.
//!
//! SAX (`xmerl_sax_parser:stream/2`): the `startDocument` / `startElement` /
//! `characters` / `endElement` / `endDocument` event stream with the
//! namespace-resolved `{Uri, Local, {Prefix, Qualified}, Attrs}` shape, plus
//! `comment` / `processingInstruction` events and entity / CDATA expansion in
//! `characters`.
//!
//! ## Findings
//!
//! Clean sweep: every probe is byte-identical to OTP 29.0.1 across all four
//! surfaces. Namespace resolution (default-ns inheritance + override +
//! un-declaration, prefixed names, the `{Uri, Local}` expanded tuples a SOAP /
//! SAML router keys on), entity / char-ref expansion (built-in, decimal, hex,
//! supplementary), CDATA, the XPath axis + predicate + function results, the
//! export round-trip (XML + HTML), and the SAX event sequence all match. No
//! DREAM string / unicode / list BIF divergence surfaced.
//!
//! One pair of cases is intentionally ill-formed and asserts xmerl's *error*
//! path: a mismatched end tag (`<a:root>...</root>`) and a custom-DTD-entity
//! document (rejected `entities_not_allowed` by default). Both VMs raise the
//! identical `{fatal, _}` -- but xmerl logs the fatal via `error_logger` to the
//! group leader, and the stdout / group-leader interleaving is not deterministic
//! across VMs, so the driver catches the exception and prints a reduced
//! `tag|reason` line rather than relying on log ordering.
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|value` line per probe, where `value` is a
//! deterministic, node-independent projection of the result (a tree walk that
//! emits element names + expanded names + nsinfo + attrs + text; an XPath
//! result reduced to a tagged shape; the exported string; the SAX event list).
//! OTP runs live as a sanity gate (a baseline shift fails loudly) and DREAM
//! must emit the identical lines.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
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

/// The xmerl battery escript. `main/1` prints exactly one `<tag>|<value>` line
/// per probe, where `<value>` is a deterministic projection. The harness
/// compares DREAM's lines to OTP's line-for-line. Every probe reduces its
/// result to a node-independent shape (a tree walk; an XPath result tagged by
/// node kind; the exported string; the SAX event list); exceptions are caught
/// to a `tag|reason` line so the (non-deterministic across VMs) `error_logger`
/// fatal-report ordering never leaks in.
const BATTERY: &str = r##"#!/usr/bin/env escript
%%! -noshell
-include_lib("xmerl/include/xmerl.hrl").

main(_) ->
    scan_cases(),
    xpath_cases(),
    export_cases(),
    sax_cases(),
    halt(0).

%% ---------------------------------------------------------------------------
%% Scan / document-model probes. Each emits a flattened tree projection.
%% ---------------------------------------------------------------------------

scan_cases() ->
    scan("basic", "<root a=\"1\" b=\"2\"><child>hello</child></root>", []),
    scan("entity_builtin", "<r>&amp;&lt;&gt;&quot;&apos;</r>", []),
    scan("entity_dec", "<r>&#65;&#66;&#67;</r>", []),
    scan("entity_hex", "<r>&#x41;&#x42;&#x43;</r>", []),
    scan("entity_supp", "<r>&#256;&#1234;</r>", []),
    scan("cdata", "<r><![CDATA[<not> & parsed]]></r>", []),
    scan("cdata_adj", "<r>pre<![CDATA[mid&raw]]>post</r>", []),
    scan("comment", "<r><!-- a comment --><c/></r>", []),
    scan("pi", "<r><?target instruction?><c/></r>", []),
    scan("mixed", "<r>t1<b>bold</b>t2</r>", []),
    scan("empty_elem", "<r><e/></r>", []),
    scan("attr_entities", "<r a=\"&amp;&lt;v&gt;\"/>", []),
    scan("attr_charref", "<r a=\"&#65;&#x42;\"/>", []),
    scan("attr_norm", "<r a=\"x\ty\nz\"/>", []),
    scan("space_normalize", "<r>  a   b  </r>", [{space, normalize}]),
    scan("space_preserve", "<r>  a   b  </r>", [{space, preserve}]),
    scan("xmldecl", "<?xml version=\"1.0\" encoding=\"UTF-8\"?><r/>", []),
    scan("decl_standalone",
         "<?xml version=\"1.0\" encoding=\"utf-8\" standalone=\"yes\"?><r/>", []),
    scan("ns_default",
         "<root xmlns=\"http://example.com/ns\"><child>x</child></root>", []),
    scan("ns_prefix",
         "<a:root xmlns:a=\"http://ex.com/a\"><a:child>x</a:child></a:root>", []),
    scan("ns_mixed",
         "<root xmlns=\"http://def\" xmlns:p=\"http://p\">"
         "<p:child>x</p:child><plain/></root>", []),
    scan("ns_attr",
         "<root xmlns:p=\"http://p\" p:attr=\"v\" plain=\"w\"/>", []),
    scan("ns_inherit",
         "<root xmlns=\"http://a\"><mid><leaf/></mid>"
         "<other xmlns=\"http://b\"><x/></other></root>", []),
    scan("ns_undeclare",
         "<root xmlns=\"http://a\"><child xmlns=\"\"><leaf/></child></root>", []),
    scan("ns_conformant",
         "<root xmlns=\"http://a\" xmlns:p=\"http://p\">"
         "<p:c d=\"1\" p:e=\"2\">x</p:c><plain/></root>",
         [{namespace_conformant, true}]),
    scan("soap",
         "<soap:Envelope xmlns:soap=\"http://schemas.xmlsoap.org/soap/envelope/\">"
         "<soap:Body><m:Get xmlns:m=\"urn:x\"><m:Id>42</m:Id></m:Get></soap:Body>"
         "</soap:Envelope>",
         [{namespace_conformant, true}]),
    %% Intentionally ill-formed / rejected: assert the reduced error reason, not
    %% the (non-deterministic across VMs) error_logger fatal-report ordering.
    scan("err_endtag",
         "<a:root xmlns:a=\"http://x\"><a:child>x</a:child></root>", []),
    scan("err_dtd_entity",
         "<?xml version=\"1.0\"?>"
         "<!DOCTYPE r [<!ENTITY foo \"FOOVAL\">]>"
         "<r>&foo;</r>", []).

scan(Tag, XML, Opts) ->
    try
        {E, Rest} = xmerl_scan:string(XML, Opts),
        Proj = lists:flatten([walk(E), "rest=", io_lib:format("~0p", [Rest])]),
        io:format("scan_~s|~s~n", [Tag, Proj])
    catch
        C:R ->
            io:format("scan_~s|EXC ~0p:~s~n", [Tag, C, reason(R)])
    end.

%% Reduce a `{fatal, {Why, ...}}` to just the `Why` term so the error path is
%% asserted without depending on file / line / col noise.
reason({fatal, {Why, _, _, _}}) -> io_lib:format("~0p", [Why]);
reason(Other) -> io_lib:format("~0p", [Other]).

%% Flatten a node tree to a stable single-line projection.
walk(#xmlElement{name = N, expanded_name = EN, nsinfo = NsI,
                 namespace = NS, attributes = Attrs, content = Content}) ->
    #xmlNamespace{default = Def, nodes = Nodes} = NS,
    [io_lib:format("E(~0p exp=~0p nsi=~0p def=~0p nodes=~0p", [N, EN, NsI, Def, lists:sort(Nodes)]),
     " attrs=[", [walk_attr(A) || A <- Attrs], "]",
     " {", [walk(Ch) || Ch <- Content], "})"];
walk(#xmlText{value = V}) -> io_lib:format("T(~0p)", [V]);
walk(#xmlComment{value = V}) -> io_lib:format("C(~0p)", [V]);
walk(#xmlPI{name = N, value = V}) -> io_lib:format("PI(~0p ~0p)", [N, V]);
walk(Other) -> io_lib:format("?(~0p)", [element(1, Other)]).

walk_attr(#xmlAttribute{name = N, expanded_name = EN, nsinfo = NsI, value = V}) ->
    io_lib:format("A(~0p exp=~0p nsi=~0p ~0p)", [N, EN, NsI, V]).

%% ---------------------------------------------------------------------------
%% XPath probes over a fixed document.
%% ---------------------------------------------------------------------------

xpath_cases() ->
    Doc = "<catalog>"
          "<book id=\"1\" cat=\"fic\"><title>Alpha</title><price>10</price></book>"
          "<book id=\"2\" cat=\"non\"><title>Beta</title><price>20</price></book>"
          "<book id=\"3\" cat=\"fic\"><title>Gamma</title><price>30</price></book>"
          "<note>end</note>"
          "</catalog>",
    {Root, _} = xmerl_scan:string(Doc),
    Queries =
        ["//book", "/catalog/book", "//book/@id", "//title/text()",
         "//book[@cat='fic']", "//book[2]", "//book[position()=1]",
         "//book[price>15]", "//book[last()]", "node()", "//*",
         "count(//book)", "//book/title", "//price[. > 15]",
         "/catalog/book[1]/title/text()", "//book[@id='2']/title",
         "descendant::title", "//title/following-sibling::price",
         "//book[3]/preceding-sibling::book", "//note/ancestor::catalog",
         "name(//book)", "local-name(//book)", "string(//title)",
         "//book[contains(@cat,'fi')]", "//title[starts-with(.,'Al')]",
         "//book[@cat='fic'][2]", "//*[@id]"],
    %% Index the tag (`xpath_00` ..) so every record keeps a clean
    %% lowercase / digit / underscore tag the harness filter admits -- the raw
    %% query string (full of `/ @ [ ] * ( )`) would otherwise be dropped. The
    %% query text travels inside the value, after `q=`.
    lists:foldl(fun(Q, I) ->
        Tag = lists:flatten(io_lib:format("xpath_~2..0w", [I])),
        try
            R = xmerl_xpath:string(Q, Root),
            io:format("~s|q=~0p ~s~n", [Tag, Q, xpath_proj(R)])
        catch C:E -> io:format("~s|q=~0p EXC ~0p:~0p~n", [Tag, Q, C, E]) end,
        I + 1
    end, 0, Queries).

%% A node list joins with `#` (never `|`, which the harness uses as the
%% tag / value record separator) so a multi-node result stays one record.
xpath_proj(L) when is_list(L) ->
    lists:flatten(string:join([xpath_node(X) || X <- L], "#"));
xpath_proj(X) -> lists:flatten(xpath_node(X)).

xpath_node(#xmlElement{name = N, attributes = A}) ->
    io_lib:format("E:~0p~0p", [N, [{An, Av} || #xmlAttribute{name = An, value = Av} <- A]]);
xpath_node(#xmlAttribute{name = N, value = V}) -> io_lib:format("A:~0p=~0p", [N, V]);
xpath_node(#xmlText{value = V}) -> io_lib:format("T:~0p", [V]);
xpath_node(X) when is_number(X) -> io_lib:format("N:~0p", [X]);
xpath_node(X) when is_list(X) -> io_lib:format("S:~0p", [X]);
xpath_node(X) -> io_lib:format("?:~0p", [X]).

%% ---------------------------------------------------------------------------
%% Export round-trip probes (XML + HTML backends).
%% ---------------------------------------------------------------------------

export_cases() ->
    Docs =
        [{"basic", "<root a=\"1\"><child>hello</child></root>"},
         {"entities", "<r>a&amp;b&lt;c&gt;d</r>"},
         {"nested", "<a><b><c>x</c></b></a>"},
         {"attrs", "<e x=\"1\" y=\"two\" z=\"&amp;\"/>"},
         {"ns", "<root xmlns:p=\"http://p\"><p:c>v</p:c></root>"},
         {"mixed", "<r>t1<b>bold</b>t2</r>"},
         {"comment", "<r><!--c--><x/></r>"}],
    lists:foreach(fun({Name, XML}) ->
        {E, _} = xmerl_scan:string(XML),
        Xml = lists:flatten(xmerl:export([E], xmerl_xml)),
        Html = lists:flatten(xmerl:export([E], xmerl_html)),
        io:format("export_xml_~s|~s~n", [Name, Xml]),
        io:format("export_html_~s|~s~n", [Name, oneline(Html)])
    end, Docs).

%% The HTML backend prepends a DOCTYPE on its own line; flatten to one line so
%% the projection stays a single `tag|value` record.
oneline(S) -> [case C of $\n -> $\s; _ -> C end || C <- S].

%% ---------------------------------------------------------------------------
%% SAX event-stream probes.
%% ---------------------------------------------------------------------------

sax_cases() ->
    Docs =
        [{"basic", "<root a=\"1\" b=\"2\"><child>hello</child></root>"},
         {"entities", "<r>a&amp;b&lt;c&#65;</r>"},
         {"cdata", "<r><![CDATA[raw <x> & y]]></r>"},
         {"ns", "<root xmlns:p=\"http://p\" xmlns=\"http://d\">"
                "<p:c>v</p:c><plain/></root>"},
         {"nested", "<a><b><c>x</c></b></a>"},
         {"comment", "<r><!--c--><x/></r>"},
         {"pi", "<r><?tgt data?><x/></r>"},
         {"mixed", "<r>t1<b>bold</b>t2</r>"}],
    lists:foreach(fun({Name, XML}) ->
        {ok, Evs, _} = xmerl_sax_parser:stream(XML,
            [{event_fun, fun(E, _L, S) -> [sax_fmt(E) | S] end},
             {event_state, []}]),
        Line = string:join(lists:reverse(Evs), ";"),
        io:format("sax_~s|~s~n", [Name, Line])
    end, Docs).

sax_fmt(startDocument) -> "sd";
sax_fmt(endDocument) -> "ed";
sax_fmt({startElement, U, L, {P, Q}, Attrs}) ->
    lists:flatten(io_lib:format("se(~0p ~0p ~0p ~0p [~s])",
        [U, L, P, Q, string:join([io_lib:format("~0p", [{Au, Al, Ap, Av}])
                                  || {Au, Al, Ap, Av} <- Attrs], ",")]));
sax_fmt({endElement, U, L, {P, Q}}) ->
    lists:flatten(io_lib:format("ee(~0p ~0p ~0p ~0p)", [U, L, P, Q]));
sax_fmt({characters, C}) -> lists:flatten(io_lib:format("ch(~0p)", [C]));
sax_fmt({ignorableWhitespace, C}) -> lists:flatten(io_lib:format("ws(~0p)", [C]));
sax_fmt({comment, C}) -> lists:flatten(io_lib:format("co(~0p)", [C]));
sax_fmt({processingInstruction, T, D}) ->
    lists:flatten(io_lib:format("pi(~0p ~0p)", [T, D]));
sax_fmt({startPrefixMapping, P, U}) ->
    lists:flatten(io_lib:format("spm(~0p ~0p)", [P, U]));
sax_fmt({endPrefixMapping, P}) -> lists:flatten(io_lib:format("epm(~0p)", [P]));
sax_fmt(Other) -> lists:flatten(io_lib:format("o(~0p)", [Other])).
"##;

/// Run an escript under `bin` (prefixing `escript` for the dream subcommand)
/// and return the `tag|value` result lines, in driver order. The escript
/// runtime emits `%`-prefixed warnings; a result line is exactly
/// `<tag>|<value>` where `<tag>` is a non-empty ascii lowercase / digit /
/// underscore token, so filter on that.
fn run_escript(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn xmerl escript");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect()
}

fn write_battery(dir: &Path) -> PathBuf {
    let script = dir.join("xmerl_battery.escript");
    std::fs::write(&script, BATTERY).expect("write xmerl battery escript");
    script
}

/// Every xmerl probe (scan / XPath / export / SAX) produces a byte-identical
/// projection on DREAM (running the real `xmerl` stdlib `.beam` over DREAM's
/// string / unicode / list machinery) and OTP 29.0.1. OTP runs live as a sanity
/// gate; a baseline drift fails loudly rather than silently re-pinning.
///
/// This is the regression lock for: namespace resolution (default-ns
/// inheritance + override + un-declaration, prefixed names, the `{Uri, Local}`
/// expanded tuples a SOAP / SAML router keys on), entity / char-ref expansion,
/// CDATA, the XPath axis + predicate + function results, the export round-trip,
/// and the SAX event sequence.
#[test]
fn dream_xmerl_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_xmerl_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "dream-xmerl-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir xmerl temp");
    let script = write_battery(&dir);

    // Sanity gate: OTP 29.0.1 must run the whole battery and emit a non-trivial
    // set of result lines. An empty / short result means the driver broke.
    let otp_lines = run_escript(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 75,
        "sanity: OTP 29.0.1 xmerl battery emitted too few lines ({}); the driver \
         likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    // The contract: DREAM matches OTP line-for-line across the whole battery.
    let dream_lines = run_escript(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM xmerl result diverged from OTP 29.0.1 (a divergence routes into \
         the DREAM loader / interp / string-unicode-list BIF layer, never an \
         xmerl BIF)"
    );
}
