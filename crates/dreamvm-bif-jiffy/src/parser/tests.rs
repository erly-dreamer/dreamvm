//! The parser replays results recorded from the real jiffy 2.0.1 NIF.
//!
//! `tests/oracles/jiffy_decode_corpus.txt` holds `HEX-INPUT TAB MODE TAB
//! RENDERED-RESULT` lines produced by `tests/oracles/gen_decode_corpus.escript`.
//! `JIFFY_DECODE_CORPUS` points the same test at a larger local corpus.

use super::*;

/// A decoded document, rendered like `gen_decode_corpus.escript`'s `render/1`.
enum Value {
    Null,
    True,
    False,
    String(Vec<u8>),
    Int(String),
    Float(f64),
    /// A number beyond a finite double; `jiffy:decode/2` raises on it.
    Range(Vec<u8>),
    Array(Vec<Value>),
    Object(Vec<(Vec<u8>, Value)>),
}

fn hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "-".to_owned();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    if text == "-" {
        return Vec::new();
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex input"))
        .collect()
}

impl Value {
    /// The first out-of-range number `finish_decode` meets in the finished value.
    fn first_range(&self) -> Option<&[u8]> {
        match self {
            Value::Range(text) => Some(text),
            Value::Array(items) => items.iter().find_map(Value::first_range),
            Value::Object(pairs) => pairs.iter().find_map(|(_, value)| value.first_range()),
            _ => None,
        }
    }

    fn render(&self, out: &mut String) {
        match self {
            Value::Null => out.push_str("null"),
            Value::True => out.push_str("true"),
            Value::False => out.push_str("false"),
            Value::String(bytes) => {
                out.push_str("s:");
                out.push_str(&hex(bytes));
            }
            Value::Int(text) => {
                out.push_str("i:");
                out.push_str(text);
            }
            Value::Float(value) => {
                out.push_str("f:");
                out.push_str(&dreamvm_term::format_float(*value));
            }
            Value::Range(text) => {
                out.push_str("range:");
                out.push_str(&hex(text));
            }
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.render(out);
                }
                out.push(']');
            }
            Value::Object(pairs) => {
                out.push('{');
                for (index, (key, value)) in pairs.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str("s:");
                    out.push_str(&hex(key));
                    out.push('=');
                    value.render(out);
                }
                out.push('}');
            }
        }
    }
}

/// Fold parser events into a value the way the BIF's result stack does.
struct Builder {
    stack: Vec<Value>,
}

impl Builder {
    fn apply(&mut self, event: Event) {
        match event {
            Event::Scalar(scalar) => {
                let value = match scalar {
                    Scalar::Null => Value::Null,
                    Scalar::True => Value::True,
                    Scalar::False => Value::False,
                    Scalar::String(bytes) => Value::String(bytes),
                    Scalar::Int(value) => Value::Int(value.to_string()),
                    Scalar::BigInt(text) => {
                        Value::Int(String::from_utf8(text).expect("ascii digits"))
                    }
                    Scalar::Float(value) => Value::Float(value),
                    Scalar::OutOfRange(text) => Value::Range(text),
                };
                self.stack.push(value);
            }
            Event::Key(name) => self.stack.push(Value::String(name)),
            Event::CloseArray { len } => {
                let items = self.stack.split_off(self.stack.len() - len);
                self.stack.push(Value::Array(items));
            }
            Event::CloseObject { pairs, keep } => {
                let members = self.stack.split_off(self.stack.len() - pairs * 2);
                let mut object = Vec::new();
                let mut members = members.into_iter();
                let mut index = 0;
                while let (Some(Value::String(key)), Some(value)) = (members.next(), members.next())
                {
                    if keep.as_ref().is_none_or(|keep| keep[index]) {
                        object.push((key, value));
                    }
                    index += 1;
                }
                self.stack.push(Value::Object(object));
            }
        }
    }
}

/// Decode `input` with one jiffy option set and render it like the corpus.
fn decode(input: &[u8], mode: &str) -> String {
    let (dedupe, trailer) = (mode == "dedupe", mode == "trailer");
    let mut parser = Parser::new(dedupe);
    let mut builder = Builder { stack: Vec::new() };
    loop {
        match parser.step(input, usize::MAX) {
            Ok(Step::Event(event)) => builder.apply(event),
            Ok(Step::Yield) => unreachable!("an unbounded budget never yields"),
            Ok(Step::Finished) => break,
            Err(failure) => return fault(failure),
        }
    }
    let rest = match parser.finish(input, trailer) {
        Ok(rest) => rest,
        Err(failure) => return fault(failure),
    };
    let value = builder.stack.pop().expect("one document value");
    if let Some(text) = value.first_range() {
        return format!("range:{}", hex(text));
    }
    let mut out = String::new();
    match rest {
        Some(at) => {
            out.push_str("trailer(");
            value.render(&mut out);
            out.push_str(",s:");
            out.push_str(&hex(&input[at..]));
            out.push(')');
        }
        None => value.render(&mut out),
    }
    out
}

fn fault(failure: Failure) -> String {
    match failure {
        Failure::Syntax { position, kind } => format!("error:{position}:{kind}"),
        Failure::Allocation => "allocation".to_owned(),
    }
}

fn replay(corpus: &str) -> usize {
    let mut cases = 0;
    for line in corpus.lines() {
        let mut fields = line.splitn(3, '\t');
        let (input, mode, expected) = (
            unhex(fields.next().expect("input")),
            fields.next().expect("mode"),
            fields.next().expect("expected"),
        );
        assert_eq!(
            decode(&input, mode),
            expected,
            "input {:?} in {mode} mode",
            String::from_utf8_lossy(&input)
        );
        cases += 1;
    }
    cases
}

#[test]
fn matches_the_jiffy_nif_on_the_recorded_corpus() {
    let cases = replay(include_str!("../../tests/oracles/jiffy_decode_corpus.txt"));
    assert!(cases > 1000, "corpus unexpectedly small: {cases}");
}

/// Replays a larger corpus generated locally with `gen_decode_corpus.escript`.
#[test]
#[ignore = "set JIFFY_DECODE_CORPUS to a corpus file"]
fn matches_the_jiffy_nif_on_a_local_corpus() {
    let path = std::env::var("JIFFY_DECODE_CORPUS").expect("JIFFY_DECODE_CORPUS");
    let corpus = std::fs::read_to_string(path).expect("corpus file");
    eprintln!("replayed {} cases", replay(&corpus));
}

#[test]
fn nesting_depth_is_bounded_only_by_memory() {
    let depth = 200_000;
    let mut input = vec![b'['; depth];
    input.extend(std::iter::repeat_n(b']', depth));
    let mut parser = Parser::new(false);
    let mut closes = 0;
    while let Ok(Step::Event(event)) = parser.step(&input, usize::MAX) {
        assert!(matches!(event, Event::CloseArray { .. }));
        closes += 1;
    }
    assert_eq!(closes, depth);
    assert_eq!(parser.finish(&input, false), Ok(None));
}

#[test]
fn a_spent_budget_yields_and_resuming_continues_the_same_document() {
    let input = br#"{"key":["a","b",[1,2,3]],"other":"value"}"#;
    let mut parser = Parser::new(false);
    let mut yields = 0;
    let mut events = Vec::new();
    'document: loop {
        // Each slice may consume a few bytes before it must hand control back.
        let yield_at = parser.position() + 4;
        loop {
            match parser.step(input, yield_at).unwrap() {
                Step::Event(event) => events.push(event),
                Step::Yield => {
                    yields += 1;
                    break;
                }
                Step::Finished => break 'document,
            }
        }
    }
    assert!(yields > 5, "a small budget must split the parse: {yields}");
    assert_eq!(events.len(), 11);
    assert_eq!(parser.finish(input, false), Ok(None));
}
