//! The arguments OTP's `init` boots the guest with.

use std::ffi::{OsStr, OsString};

use dreamvm_host_runtime::core_vm::InitArg;

/// A flag with its leading `-`, and its values.
pub(super) type GuestFlag = (String, Vec<InitArg>);

/// One `init` flag and the value groups of its occurrences, as
/// `init:get_argument/1` gives.
type InitFlagGroup = (String, Vec<Vec<String>>);

/// A `-` flag whose values are ordinary arguments.
pub(super) fn guest_flag<T: Into<InitArg>>(
    name: impl Into<String>,
    values: impl IntoIterator<Item = T>,
) -> GuestFlag {
    (name.into(), values.into_iter().map(Into::into).collect())
}

/// The guest's boot arguments in their parts. [`Self::boot_args`] joins them
/// into the one list `init:boot/1` parses.
#[derive(Clone, Default)]
pub(super) struct GuestArgs {
    pub(super) flags: Vec<GuestFlag>,
    /// Plain arguments that belong to no flag.
    pub(super) bare: Vec<OsString>,
    /// Arguments after `-extra`.
    pub(super) extra: Vec<OsString>,
    /// Arguments after a command-line `-S`, as written.
    pub(super) terminal_s: Option<Vec<OsString>>,
}

impl GuestArgs {
    /// The values of each `name` flag, in order. `name` has no leading `-`.
    pub(super) fn groups<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a [InitArg]> {
        self.flags
            .iter()
            .filter(move |(flag, _)| flag.strip_prefix('-') == Some(name))
            .map(|(_, values)| values.as_slice())
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.groups(name).next().is_some()
    }

    /// Add `flag` before the first start instruction, so `init` runs an
    /// instruction it carries after the boot script and before the command
    /// line's own.
    pub(super) fn insert_before_start_flags(&mut self, flag: GuestFlag) {
        let at = self
            .flags
            .iter()
            .position(|(name, _)| is_start_flag(name))
            .unwrap_or(self.flags.len());
        self.flags.insert(at, flag);
    }

    /// The `-S` that `init` runs, when there is one. After `-extra`, `init` takes
    /// even `-S` as a plain argument.
    pub(super) fn running_s(&self) -> Option<&[OsString]> {
        self.terminal_s.as_deref().filter(|_| self.extra.is_empty())
    }

    /// The plain arguments `init:get_plain_arguments/0` returns.
    pub(super) fn plain_args(&self) -> Vec<OsString> {
        let mut plain = [self.bare.as_slice(), &self.extra].concat();
        if !self.extra.is_empty()
            && let Some(arguments) = &self.terminal_s
        {
            plain.push("++S".into());
            plain.extend(arguments.iter().map(|argument| escaped(argument)));
        }
        plain
    }

    /// The arguments as `init:boot/1` parses them.
    pub(super) fn boot_args(&self) -> Vec<InitArg> {
        let mut boot_args = Vec::new();
        for (name, values) in &self.flags {
            boot_args.push(name.as_str().into());
            boot_args.extend_from_slice(values);
            // `init:check/2` reads `-S` as a flag only when a `--` follows.
            if name == "-S" {
                boot_args.push("--".into());
            }
        }
        let plain = self.plain_args();
        let running_s = self.running_s();
        if !plain.is_empty() {
            boot_args.push(if running_s.is_some() { "--" } else { "-extra" }.into());
            boot_args.extend(plain.into_iter().map(InitArg::from));
        }
        if let Some(arguments) = running_s {
            boot_args.push("-S".into());
            boot_args.extend(arguments.iter().map(|argument| escaped(argument).into()));
        }
        boot_args
    }

    /// The flag groups and plain arguments of `init:get_arguments/0`, as text for
    /// the Rust `code` intercepts that read `-root` and `-elixir_root`.
    pub(super) fn init_arguments(&self) -> (Vec<InitFlagGroup>, Vec<String>) {
        let mut groups: Vec<InitFlagGroup> = Vec::new();
        for (name, values) in &self.flags {
            let Some(key) = name.strip_prefix('-').filter(|_| !is_start_flag(name)) else {
                continue;
            };
            let values = values
                .iter()
                .map(|value| lossy(value.as_os_str()))
                .collect();
            match groups.iter_mut().find(|(known, _)| known == key) {
                Some((_, occurrences)) => occurrences.push(values),
                None => groups.push((key.to_owned(), vec![values])),
            }
        }
        let plain = self.plain_args();
        (groups, plain.iter().map(|word| lossy(word)).collect())
    }
}

fn is_start_flag(name: &str) -> bool {
    matches!(name, "-s" | "-run" | "-eval" | "-S")
}

fn lossy(text: &OsStr) -> String {
    text.to_string_lossy().into_owned()
}

/// A `-S` argument as `erlexec` passes it to `init`, which reads a bare `--` as
/// the end of a flag source. `init` turns `\--` into `--`, so like OTP the
/// program sees `--` for both spellings.
pub(super) fn escaped(argument: &OsStr) -> OsString {
    if argument == "--" {
        "\\--".into()
    } else {
        argument.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<OsString> {
        text.split_whitespace().map(OsString::from).collect()
    }

    fn joined(args: &GuestArgs) -> String {
        let words: Vec<String> = args
            .boot_args()
            .iter()
            .map(|arg| lossy(arg.as_os_str()))
            .collect();
        words.join(" ")
    }

    #[test]
    fn plain_arguments_and_a_terminal_s_join_as_erlexec_joins_them() {
        let mut args = GuestArgs {
            flags: vec![
                guest_flag("-noshell", [""; 0]),
                guest_flag("-S", ["file_flag"]),
            ],
            bare: words("bare"),
            ..GuestArgs::default()
        };
        assert_eq!(joined(&args), "-noshell -S file_flag -- -extra bare");
        args.terminal_s = Some(words("tool main -- \\-- -x"));
        assert_eq!(
            joined(&args),
            "-noshell -S file_flag -- -- bare -S tool main \\-- \\-- -x"
        );
        args.extra = words("x");
        assert_eq!(
            joined(&args),
            "-noshell -S file_flag -- -extra bare x ++S tool main \\-- \\-- -x"
        );
        assert_eq!(args.running_s(), None);
    }

    #[test]
    fn added_flags_precede_the_first_start_instruction() {
        let mut args = GuestArgs {
            flags: vec![
                guest_flag("-noshell", [""; 0]),
                guest_flag("-eval", ["ok."]),
            ],
            ..GuestArgs::default()
        };
        args.insert_before_start_flags(guest_flag("-pz", ["dir"]));
        assert_eq!(joined(&args), "-noshell -pz dir -eval ok.");
        assert!(args.has("pz") && !args.has("pa"));
    }
}
