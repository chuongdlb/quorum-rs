//! Port of `common/debug.go`.

use std::io::Write;

/// Go `common.Report`: prints a request to file an issue plus `extra`, the caller location
/// and a stack trace to stderr. The `file:line` line is the caller's `#[track_caller]` location.
#[track_caller]
pub fn report(extra: &[&dyn std::fmt::Display]) {
    let loc = std::panic::Location::caller();
    let mut e = std::io::stderr().lock();
    let _ = writeln!(e, "You've encountered a sought after, hard to reproduce bug. Please report this to the developers <3 https://github.com/ethereum/go-ethereum/issues");
    let parts: Vec<String> = extra.iter().map(|x| x.to_string()).collect();
    let _ = writeln!(e, "{}", parts.join(" "));
    let _ = writeln!(e, "{}:{}", loc.file(), loc.line());
    let _ = writeln!(e, "{}", std::backtrace::Backtrace::force_capture());
    let _ = writeln!(e, "#### BUG! PLEASE REPORT ####");
}

/// The text printed by Go `common.PrintDepricationWarning(str)`.
pub fn deprecation_warning_text(s: &str) -> String {
    let line = "#".repeat(s.len() + 4);
    let empty_line = " ".repeat(s.len());
    format!("\n{line}\n# {empty_line} #\n# {s} #\n# {empty_line} #\n{line}\n\n")
}

/// Go `common.PrintDepricationWarning`: prints the warning box to stdout.
pub fn print_deprecation_warning(s: &str) {
    print!("{}", deprecation_warning_text(s));
}
