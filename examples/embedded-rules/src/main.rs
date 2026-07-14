use std::io;
use std::path::PathBuf;
use std::process::Command;

use dreamvm_native::prelude::*;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Discounted)]
struct ApplyDiscount {
    subtotal: u64,
    credits: u64,
}

#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
struct Discounted {
    net: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct Quote {
    net: u64,
    service_fee: u64,
    total: u64,
}

#[beam_module("order_rules")]
mod order_rules {
    /// Calculate an order quote through the bundled Erlang rules module.
    #[import]
    pub fn quote(subtotal: u64, credits: u64) -> Quote;
}

struct DiscountRules;

impl TypedGenServer for DiscountRules {
    type Calls = ApplyDiscount;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<ApplyDiscount> for DiscountRules {
    fn handle_call(&mut self, request: ApplyDiscount) -> TypedCallReply<Discounted> {
        TypedCallReply::Reply(Discounted {
            net: request.subtotal.saturating_sub(request.credits),
        })
    }
}

fn find_otp_root() -> Result<PathBuf, io::Error> {
    if let Some(root) = std::env::var_os("DREAM_OTP_ROOT") {
        let root = PathBuf::from(root);
        if root.join("lib").is_dir() {
            return Ok(root);
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "DREAM_OTP_ROOT does not contain an OTP lib directory: {}",
                root.display()
            ),
        ));
    }

    let output = Command::new("erl")
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .output()
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("OTP is required: set DREAM_OTP_ROOT or put erl on PATH ({error})"),
            )
        })?;

    if !output.status.success() {
        return Err(io::Error::other(format!(
            "erl could not report its OTP root (exit {})",
            output.status
        )));
    }

    let root = String::from_utf8(output.stdout)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let root = PathBuf::from(root.trim());
    if root.join("lib").is_dir() {
        Ok(root)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("erl reported an unusable OTP root: {}", root.display()),
        ))
    }
}

fn run() -> Result<Quote, Box<dyn std::error::Error>> {
    let otp_lib = find_otp_root()?.join("lib");
    let dream = Dream::start_blocking(DreamConfig::new().library_dir(otp_lib))?;
    let node = dream.node();

    // BEAM code sees this as an ordinary registered gen_server. The derive
    // attributes keep its request and reply tuples typed on the Rust side.
    let name = Atom::from_utf8(b"discount_rules").expect("static service name is a valid atom");
    let _rules = node.spawn_typed_gen_server_blocking(name, DiscountRules)?;

    // The source is part of this Rust binary. OTP's compiler modules execute
    // inside DREAM; this does not invoke erlc or start another VM.
    let module = node.compile_and_load_blocking(include_str!("../beam/order_rules.erl"))?;
    if module != "order_rules" {
        return Err(io::Error::other(format!("loaded unexpected module {module}")).into());
    }

    // The generated import gives this stable MFA an ordinary Rust signature.
    // order_rules:quote/2 calls the typed Rust service before it replies.
    let quote = order_rules::quote(node, 120, 20)?;

    let shutdown = dream.stop_blocking();
    if shutdown != ShutdownOutcome::Drained {
        return Err(
            io::Error::other(format!("DREAM did not shut down cleanly: {shutdown:?}")).into(),
        );
    }
    Ok(quote)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let quote = run()?;
    println!(
        "quote: net={} service_fee={} total={}",
        quote.net, quote.service_fee, quote.total
    );
    Ok(())
}
