//! Format command results through the VM's real OTP pretty printer.

use dreamvm::Vm;
use dreamvm_code_server::{CodePath, CodePathSources};
use erly_etf::Term;

/// Run `io_lib:format("~p~n", [Result])` after the user entry returns.
///
/// Both arguments and chardata use the canonical semantic entry boundary.
/// An absent embedded archive or formatting failure leaves the caller's flat
/// display policy available. No alternate execution engine is involved.
pub(crate) fn pretty_format_result(
    vm: &mut Vm,
    result: Term,
    embedded_otp: Option<&dreamvm_code_server::EmbeddedArchive>,
) -> Option<String> {
    let embedded = embedded_otp?.clone();
    let mut code_path = CodePath::from_sources(&CodePathSources::default());
    code_path.set_path(embedded.lib_ebin_dirs());
    code_path.add_embedded_archive(embedded);
    let io_lib = erly_symbols::Atom::known("io_lib");
    let io_lib_bytes = code_path.resolve_module(&io_lib).ok().flatten()?.bytes;
    vm.configure_code_path(code_path);
    vm.load_bytes(&io_lib_bytes).ok()?;
    let args = [
        Term::List {
            elements: "~p~n".bytes().map(Term::SmallInteger).collect(),
            tail: Box::new(Term::Nil),
        },
        Term::List {
            elements: vec![result],
            tail: Box::new(Term::Nil),
        },
    ];
    let rendered = vm.run_scheduled_etf("io_lib", "format", &args).ok()?;
    let rendered = dreamvm_etf::owned_to_etf(rendered).ok()?;
    flatten_chardata(&rendered)
}

fn flatten_chardata(root: &Term) -> Option<String> {
    let mut output = String::new();
    let mut pending = Vec::new();
    pending.try_reserve(1).ok()?;
    pending.push(root);
    while let Some(value) = pending.pop() {
        match value {
            Term::Nil => {}
            Term::SmallInteger(value) => {
                output.try_reserve(4).ok()?;
                output.push(char::from(*value));
            }
            Term::Integer(value) => {
                let character = char::from_u32(u32::try_from(*value).ok()?)?;
                output.try_reserve(character.len_utf8()).ok()?;
                output.push(character);
            }
            Term::Binary(bytes) => {
                let text = std::str::from_utf8(bytes).ok()?;
                output.try_reserve(text.len()).ok()?;
                output.push_str(text);
            }
            Term::List { elements, tail } => {
                pending.try_reserve(elements.len().checked_add(1)?).ok()?;
                pending.push(tail);
                pending.extend(elements.iter().rev());
            }
            _ => return None,
        }
    }
    Some(output)
}
