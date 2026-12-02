//! Port of `cmd/utils/prompt.go` (`GetPassPhrase`, `GetPassPhraseWithList`, `MakePasswordList`) on top of
//! `console/prompt` `terminalPrompter` (liner).
//!
//! * On a terminal (stdin is a tty and `TERM` is not `dumb`, `cons25` or `emacs`) the prompt is
//!   written to stdout and the answer is read without echo; the line break is printed afterwards.
//! * Otherwise (stdin redirected) liner does not echo anything, so the prompter prints `!! Unsupported
//!   terminal, password will be echoed.` once, then the prompt, reads one line from stdin and prints
//!   a line break. The end of stdin before a line is read is an error (`EOF`), a last line without
//!   a line break is a line.
//!
//! Every failure is `Fatal` like in Go: `Failed to read password: EOF`, `Failed to read password
//! confirmation: EOF`, `Passwords do not match`.

use crate::run::fatal;
use crate::flags::Flags;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};

static WARNED: AtomicBool = AtomicBool::new(false);

/// liner `TerminalSupported` and `TerminalMode` on stdin.
fn terminal_supported() -> bool {
    if unsafe { libc::isatty(0) } != 1 {
        return false;
    }
    !matches!(std::env::var("TERM").as_deref(), Ok("dumb") | Ok("cons25") | Ok("emacs"))
}

/// Reads a line from stdin without the line break (`bufio.Reader.ReadLine`: `\n` or `\r\n` ends it); the
/// end of the input before any byte is `EOF`.
fn read_line() -> Result<String, String> {
    let mut buf = Vec::new();
    let n = std::io::stdin().lock().read_until(b'\n', &mut buf).map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("EOF".to_string());
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// liner `PasswordPrompt` on a terminal: the prompt, then the typed characters without echo; Enter ends the line,
/// Ctrl-D on an empty line is `EOF`, Backspace removes the last character and the other control characters are
/// ignored. Like liner it refuses a terminal of width 0 (`getColumns` fails when stdout is not a terminal).
/// Ctrl-C is the signal of the terminal here (liner reads it as a key and returns `prompt aborted`).
fn prompt_no_echo(prompt: &str) -> Result<String, String> {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) != 0 || ws.ws_col == 0 {
            return Err("liner: function not supported in this terminal".to_string());
        }
        let mut old: libc::termios = std::mem::zeroed();
        let changed = libc::tcgetattr(0, &mut old) == 0 && {
            let mut raw = old;
            raw.c_iflag &= !(libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
            raw.c_cflag |= libc::CS8;
            raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            libc::tcsetattr(0, libc::TCSADRAIN, &raw) == 0
        };
        {
            let mut o = std::io::stdout().lock();
            let _ = write!(o, "{prompt}");
            let _ = o.flush();
        }
        let mut line: Vec<u8> = Vec::new();
        let result = loop {
            let mut b = 0u8;
            let n = libc::read(0, &mut b as *mut u8 as *mut libc::c_void, 1);
            if n == 0 {
                break Err("EOF".to_string());
            }
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break Err(std::io::Error::last_os_error().to_string());
            }
            match b {
                b'\r' | b'\n' => break Ok(String::from_utf8_lossy(&line).into_owned()),
                4 if line.is_empty() => break Err("EOF".to_string()),
                8 | 127 => {
                    // a whole character: drop the continuation bytes and its first byte
                    while let Some(c) = line.pop() {
                        if c & 0xC0 != 0x80 {
                            break;
                        }
                    }
                }
                0..=31 => {}
                _ => line.push(b),
            }
        };
        if changed {
            libc::tcsetattr(0, libc::TCSADRAIN, &old);
        }
        result
    }
}

/// `prompt.Stdin.PromptPassword(prompt)`.
pub fn prompt_password(prompt: &str) -> Result<String, String> {
    let out = std::io::stdout();
    if terminal_supported() {
        let r = prompt_no_echo(prompt);
        println!();
        return r;
    }
    if !WARNED.swap(true, Ordering::SeqCst) {
        println!("!! Unsupported terminal, password will be echoed.");
    }
    {
        let mut o = out.lock();
        let _ = write!(o, "{prompt}");
        let _ = o.flush();
    }
    let r = read_line();
    println!();
    r
}

/// Go `GetPassPhrase`.
pub fn get_pass_phrase(text: &str, confirmation: bool) -> String {
    if !text.is_empty() {
        println!("{text}");
    }
    let password = prompt_password("Password: ").unwrap_or_else(|e| fatal(format!("Failed to read password: {e}")));
    if confirmation {
        let confirm = prompt_password("Repeat password: ").unwrap_or_else(|e| fatal(format!("Failed to read password confirmation: {e}")));
        if password != confirm {
            fatal("Passwords do not match");
        }
    }
    password
}

/// Go `GetPassPhraseWithList`: the password at `index` of the list (the last one past its end), or the
/// prompt when there is no list.
pub fn get_pass_phrase_with_list(text: &str, confirmation: bool, index: usize, passwords: &[String]) -> String {
    if !passwords.is_empty() {
        return passwords.get(index).unwrap_or(&passwords[passwords.len() - 1]).clone();
    }
    get_pass_phrase(text, confirmation)
}

/// Go `MakePasswordList`: the lines of the file of `--password` (`strings.Split(text, "\n")` without a
/// trailing `\r`, so a file that ends with a line break has an empty last entry).
pub fn make_password_list(f: &Flags) -> Vec<String> {
    match f.password.as_deref() {
        None | Some("") => Vec::new(),
        Some(path) => {
            let text = std::fs::read(path).unwrap_or_else(|e| fatal(format!("Failed to read password file: open {path}: {}", quorum_node::errors::go_io_error(&e))));
            String::from_utf8_lossy(&text).split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_index_and_last() {
        let l = vec!["a".to_string(), "b".to_string()];
        assert_eq!(get_pass_phrase_with_list("", false, 0, &l), "a");
        assert_eq!(get_pass_phrase_with_list("", false, 1, &l), "b");
        assert_eq!(get_pass_phrase_with_list("", false, 5, &l), "b");
    }
}
