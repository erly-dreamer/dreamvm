# dreamvm-liveview-macro

Layer: exempt (compile-time proc-macro crate).

The crate generates checked authoring code referring only to `dreamvm-liveview`.

## Scope

`heex!(AssignsType, "...")` tokenizes HTML/SVG contexts and compiles static segments,
deterministic shape fingerprints, and typed render/project callbacks. `project_slot`
infers each field from an ordinary Rust selector, allowing unchanged root fields
to avoid decoding whole child collections. Every static list has one more segment
than its dynamics. Fragment root metadata is conservatively false.

`heex_svg!(AssignsType, "...")` compiles the same grammar from an SVG outer context
without emitting a wrapper. Entry context and each `Html`/`Svg`/`TextOnly` content
slot participate in the fingerprint; generated render/project paths enforce
composition through the library's checked `render_content` helper.

`Assigns` derives bounded named-record `Field` readers/writers and root `Payload`
decoders. Nested `Field` readers select exact atom/binary aliases with the shared
`read_named_field` helper and reject duplicate aliases. Root `Payload` decoders
remain atom-keyed. Native codec canonical snake-case field naming is shared. Missing
optional keys decode `None`; writers emit explicit nil for removal. `LiveEvent`
derives string-keyed browser dispatch and bounded native atom/`{tag, record}` enums,
using the same canonical snake-case tags as native `Encode`/`Decode`. Recognized
malformed variants fail; unknown server tags are distinct. Duplicate tags and
invalid static atom names fail at compile time.

## Context grammar

Text fields support escaped scalars, stateless components, optional components
and keyed rows. Dynamic attributes must occupy the complete unquoted value;
separate typed functions encode quoted text, HTML boolean presence, `InternalRoute`,
finite SVG numbers, `ViewBox` and `Translate`. Attribute names/event names are static.
There is no spread, raw HTML, expression/block language or stateful component DSL.

Script/style/xmp/iframe/noembed/noframes/plaintext/noscript/math elements are rejected
in every namespace, even when their body is static. Assets belong in an ordinary
application layout. HTML title/textarea RCDATA cannot contain dynamics. Comments
cannot contain dynamics. SVG allows only `svg`, `a`, `g`, `path`, `line`, `polyline`,
`polygon`, `rect`, `circle`, `ellipse`, `text`, `tspan`, `title`, `desc`, `defs`,
`marker`, `clipPath`. SVG `title`/`desc` allow text and escaped scalar slots but no
static or dynamic structural children. Dynamic SVG `a` `href` uses `InternalRoute`;
literal attributes remain trusted source. `foreignObject`/MathML/HTML breakout are
outside the grammar. Self-closing non-void HTML is rejected because browsers
ignore its slash. Balanced lexical tags do not establish a browser single root.

Only explicit safe attribute contexts are accepted; executable URL contexts,
inline handlers, arbitrary style, `srcdoc` and dynamic script text are rejected.
New contexts need a reviewed encoder and actual browser proof.

## Verification

Macro tests cover tokenizer contexts, malformed input, unsupported interpolation,
raw-context/self-closing/foreign-content attacks, stable fingerprint boundaries and
derive schema diagnostics. Runtime library consumers compile generated code and
exercise bounded field projection/encoding. Ordinary HEEx on stock OTP and real
DREAM LiveSocket/browser qualification establish Phoenix semantics independently.

The HTML component grammar is an explicit ordinary-content/control/table/list
allowlist in the tokenizer. Document roots/head/body, HTML title, frames,
unknown custom elements, declarations and processing instructions are unsupported.
HTML textarea is static RCDATA; SVG title remains escaped text. Comments must use
the `<!-- text -->` form; abrupt starts, nested `--` and alternate closing are unsupported.
This restriction prevents browser/parser context disagreement from moving a text
slot into an executable attribute. Application layouts own document/asset syntax.
