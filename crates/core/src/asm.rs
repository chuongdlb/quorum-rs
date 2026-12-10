//! Port of `core/asm` (instruction iterator / disassembler, lexer, compiler) and
//! `cmd/evm/internal/compiler`.

use quorum_common::math::must_parse_big256;
use quorum_vm::opcodes::{string_to_op, OpCode};
use std::fmt::Write as _;

// ----------------------------------------------------------------------------- disassembler

/// Iterator for disassembled EVM instructions.
pub struct InstructionIterator<'a> {
    code: &'a [u8],
    pc: u64,
    arg: Option<&'a [u8]>,
    op: OpCode,
    error: Option<String>,
    started: bool,
}

impl<'a> InstructionIterator<'a> {
    /// Create a new instruction iterator.
    pub fn new(code: &'a [u8]) -> InstructionIterator<'a> {
        InstructionIterator { code, pc: 0, arg: None, op: OpCode(0), error: None, started: false }
    }

    /// Returns true if there is a next instruction and moves on.
    pub fn next(&mut self) -> bool {
        if self.error.is_some() || self.code.len() as u64 <= self.pc {
            // We previously reached an error or the end.
            return false;
        }

        if self.started {
            // Since the iteration has been already started we move to the next instruction.
            if let Some(a) = self.arg {
                self.pc += a.len() as u64;
            }
            self.pc += 1;
        } else {
            // We start the iteration from the first instruction.
            self.started = true;
        }

        if self.code.len() as u64 <= self.pc {
            // We reached the end.
            return false;
        }

        self.op = OpCode(self.code[self.pc as usize]);
        if self.op.is_push() {
            let a = self.op.0 as u64 - OpCode::PUSH1.0 as u64 + 1;
            let u = self.pc + 1 + a;
            if self.code.len() as u64 <= self.pc || (self.code.len() as u64) < u {
                self.error = Some(format!("incomplete push instruction at {}", self.pc));
                return false;
            }
            self.arg = Some(&self.code[(self.pc + 1) as usize..u as usize]);
        } else {
            self.arg = None;
        }
        true
    }

    /// Returns any error that may have been encountered.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Returns the PC of the current instruction.
    pub fn pc(&self) -> u64 {
        self.pc
    }

    /// Returns the opcode of the current instruction.
    pub fn op(&self) -> OpCode {
        self.op
    }

    /// Returns the argument of the current instruction.
    pub fn arg(&self) -> Option<&'a [u8]> {
        self.arg
    }
}

/// Pretty-print all disassembled EVM instructions to stdout. (Hex decoding errors are Go's
/// `encoding/hex` errors.)
pub fn print_disassembled(code: &str) -> Result<(), String> {
    let script = go_hex_decode(code)?;
    let mut it = InstructionIterator::new(&script);
    let mut out = String::new();
    while it.next() {
        match it.arg() {
            Some(a) if !a.is_empty() => {
                let _ = writeln!(out, "{:05x}: {} 0x{}", it.pc(), it.op(), hex::encode(a));
            }
            _ => {
                let _ = writeln!(out, "{:05x}: {}", it.pc(), it.op());
            }
        }
    }
    print!("{out}");
    match it.error() {
        Some(e) => Err(e.to_string()),
        None => Ok(()),
    }
}

/// Go `hex.DecodeString` with its error texts.
pub fn go_hex_decode(s: &str) -> Result<Vec<u8>, String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut i = 0;
    while i + 1 < b.len() {
        let a = val(b[i]).ok_or_else(|| format!("encoding/hex: invalid byte: {}", go_byte_quote(b[i])))?;
        let c = val(b[i + 1]).ok_or_else(|| format!("encoding/hex: invalid byte: {}", go_byte_quote(b[i + 1])))?;
        out.push(a << 4 | c);
        i += 2;
    }
    if b.len() % 2 == 1 {
        // Go checks the dangling nibble's validity first
        if val(b[b.len() - 1]).is_none() {
            return Err(format!("encoding/hex: invalid byte: {}", go_byte_quote(b[b.len() - 1])));
        }
        return Err("encoding/hex: odd length hex string".to_string());
    }
    Ok(out)
}

/// `%#U` of a byte, as printed by `hex.InvalidByteError`.
fn go_byte_quote(c: u8) -> String {
    let ch = c as char;
    let printable = !ch.is_control() && !ch.is_whitespace() && c != 0xad;
    if printable {
        format!("U+{:04X} '{}'", c, ch)
    } else {
        format!("U+{:04X}", c)
    }
}

/// Return all disassembled EVM instructions in human-readable format.
pub fn disassemble(script: &[u8]) -> Result<Vec<String>, String> {
    let mut instrs = Vec::new();
    let mut it = InstructionIterator::new(script);
    while it.next() {
        match it.arg() {
            Some(a) if !a.is_empty() => instrs.push(format!("{:05x}: {} 0x{}\n", it.pc(), it.op(), hex::encode(a))),
            _ => instrs.push(format!("{:05x}: {}\n", it.pc(), it.op())),
        }
    }
    match it.error() {
        Some(e) => Err(e.to_string()),
        None => Ok(instrs),
    }
}

// ----------------------------------------------------------------------------- lexer

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
enum TokenType {
    Eof,
    LineStart,
    LineEnd,
    InvalidStatement,
    Element,
    Label,
    LabelDef,
    Number,
    StringValue,
}

impl TokenType {
    fn name(self) -> &'static str {
        match self {
            TokenType::Eof => "EOF",
            TokenType::InvalidStatement => "invalid statement",
            TokenType::Element => "element",
            TokenType::LineEnd => "end of line",
            TokenType::LineStart => "new line",
            TokenType::Label => "label",
            TokenType::LabelDef => "label definition",
            TokenType::Number => "number",
            TokenType::StringValue => "string",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    typ: TokenType,
    lineno: usize,
    text: String,
}

const NUMBERS: &str = "1234567890";
const HEXADECIMAL_NUMBERS: &str = "1234567890aAbBcCdDeEfF";
const ALPHA: &str = "abcdefghijklmnopqrstuwvxyzABCDEFGHIJKLMNOPQRSTUWVXYZ";

struct Lexer<'a> {
    input: &'a str,
    tokens: Vec<Token>,
    lineno: usize,
    start: usize,
    pos: usize,
    width: usize,
    debug: bool,
}

#[derive(Clone, Copy)]
enum State {
    Line,
    Comment,
    Label,
    InsideString,
    Number,
    Element,
}

impl<'a> Lexer<'a> {
    /// next returns the next rune in the program's source (0 at the end).
    fn next(&mut self) -> char {
        if self.pos >= self.input.len() {
            self.width = 0;
            return '\0';
        }
        let c = self.input[self.pos..].chars().next().unwrap();
        self.width = c.len_utf8();
        self.pos += self.width;
        c
    }

    /// backup backsup the last parsed element (multi-character)
    fn backup(&mut self) {
        self.pos -= self.width;
    }

    fn peek(&mut self) -> char {
        let r = self.next();
        self.backup();
        r
    }

    fn ignore(&mut self) {
        self.start = self.pos;
    }

    fn accept(&mut self, valid: &str) -> bool {
        let c = self.next();
        if valid.contains(c) {
            return true;
        }
        self.backup();
        false
    }

    fn accept_run(&mut self, valid: &str) {
        while valid.contains(self.next()) {}
        self.backup();
    }

    fn accept_run_until(&mut self, until: char) -> bool {
        loop {
            let i = self.next();
            if i == until {
                return true;
            }
            if i == '\0' {
                return false;
            }
        }
    }

    fn blob(&self) -> &str {
        &self.input[self.start..self.pos]
    }

    fn emit(&mut self, t: TokenType) {
        let token = Token { typ: t, lineno: self.lineno, text: self.blob().to_string() };
        if self.debug {
            eprintln!("{:04}: ({:<20}) {}", token.lineno, token.typ.name(), token.text);
        }
        self.tokens.push(token);
        self.start = self.pos;
    }

    fn run(&mut self) {
        self.emit(TokenType::LineStart);
        let mut state = Some(State::Line);
        while let Some(s) = state {
            state = match s {
                State::Line => self.lex_line(),
                State::Comment => {
                    self.accept_run_until('\n');
                    self.ignore();
                    Some(State::Line)
                }
                State::Label => {
                    self.accept_run(&format!("{ALPHA}_{NUMBERS}"));
                    self.emit(TokenType::Label);
                    Some(State::Line)
                }
                State::InsideString => {
                    if self.accept_run_until('"') {
                        self.emit(TokenType::StringValue);
                    }
                    Some(State::Line)
                }
                State::Number => {
                    let mut acceptance = NUMBERS;
                    if self.accept("0") || self.accept("xX") {
                        acceptance = HEXADECIMAL_NUMBERS;
                    }
                    self.accept_run(acceptance);
                    self.emit(TokenType::Number);
                    Some(State::Line)
                }
                State::Element => {
                    self.accept_run(&format!("{ALPHA}_{NUMBERS}"));
                    if self.peek() == ':' {
                        self.emit(TokenType::LabelDef);
                        self.accept(":");
                        self.ignore();
                    } else {
                        self.emit(TokenType::Element);
                    }
                    Some(State::Line)
                }
            };
        }
        self.emit(TokenType::Eof);
    }

    /// lexLine is state function for lexing lines
    fn lex_line(&mut self) -> Option<State> {
        loop {
            let r = self.next();
            if r == '\n' {
                self.emit(TokenType::LineEnd);
                self.ignore();
                self.lineno += 1;
                self.emit(TokenType::LineStart);
            } else if r == ';' && self.peek() == ';' {
                return Some(State::Comment);
            } else if r.is_whitespace() {
                self.ignore();
            } else if r.is_alphabetic() || r == '_' {
                return Some(State::Element);
            } else if r.is_numeric() {
                return Some(State::Number);
            } else if r == '@' {
                self.ignore();
                return Some(State::Label);
            } else if r == '"' {
                return Some(State::InsideString);
            } else {
                return None;
            }
        }
    }
}

fn lex(source: &[u8], debug: bool) -> Vec<Token> {
    let input = String::from_utf8_lossy(source).into_owned();
    let mut l = Lexer { input: &input, tokens: Vec::new(), lineno: 0, start: 0, pos: 0, width: 0, debug };
    l.run();
    l.tokens
}

// ----------------------------------------------------------------------------- compiler

enum Bin {
    Op(OpCode),
    Bytes(Vec<u8>),
    /// a Go `string` pushed on the binary stack: ignored when the binary is turned to hex
    Text,
}

/// Compiler contains information about the parsed source and holds the tokens for the program.
pub struct Compiler {
    tokens: Vec<Token>,
    binary: Vec<Bin>,
    labels: std::collections::HashMap<String, usize>,
    pc: usize,
    pos: usize,
    debug: bool,
}

fn big_bytes(text: &str) -> Vec<u8> {
    let n = must_parse_big256(text);
    if n.bits() == 0 {
        Vec::new()
    } else {
        n.to_bytes_be().1
    }
}

fn is_push(op: &str) -> bool {
    op.to_uppercase() == "PUSH"
}

fn is_jump(op: &str) -> bool {
    let u = op.to_uppercase();
    u == "JUMPI" || u == "JUMP"
}

fn to_binary(text: &str) -> OpCode {
    string_to_op(&text.to_uppercase())
}

fn compile_err(c: &Token, got: &str, want: &str) -> String {
    format!("{} syntax error: unexpected {}, expected {}", c.lineno, got, want)
}

impl Compiler {
    /// NewCompiler returns a new allocated compiler.
    pub fn new(debug: bool) -> Compiler {
        Compiler { tokens: Vec::new(), binary: Vec::new(), labels: Default::default(), pc: 0, pos: 0, debug }
    }

    /// Feed feeds tokens in to ch and are interpreted by the compiler.
    ///
    /// feed is the first pass in the compile stage as it collects the used labels in the
    /// program and keeps a program counter which is used to determine the locations of the
    /// jump dests. The labels can than be used in the second stage to push labels and
    /// determine the right position.
    pub fn feed(&mut self, source: &[u8], debug: bool) {
        let mut prev: Option<Token> = None;
        for i in lex(source, debug) {
            match i.typ {
                TokenType::Number => {
                    let mut num = big_bytes(&i.text);
                    if num.is_empty() {
                        num = vec![0];
                    }
                    self.pc += num.len();
                }
                TokenType::StringValue => self.pc += i.text.len() - 2,
                TokenType::Element => self.pc += 1,
                TokenType::LabelDef => {
                    self.labels.insert(i.text.clone(), self.pc);
                    self.pc += 1;
                }
                TokenType::Label => {
                    self.pc += 4;
                    if let Some(p) = &prev {
                        if p.typ == TokenType::Element && is_jump(&p.text) {
                            self.pc += 1;
                        }
                    }
                }
                _ => {}
            }
            prev = Some(i.clone());
            self.tokens.push(i);
        }
        if self.debug {
            eprintln!("found {} labels", self.labels.len());
        }
    }

    /// Compile compiles the current tokens and returns a binary string that can be
    /// interpreted by the EVM and the errors if it failed.
    pub fn compile(&mut self) -> (String, Vec<String>) {
        let mut errors = Vec::new();
        // continue looping over the tokens until the stack has been exhausted.
        while self.pos < self.tokens.len() {
            if let Err(e) = self.compile_line() {
                errors.push(e);
            }
        }
        // turn the binary to hex
        let mut bin = String::new();
        for v in &self.binary {
            match v {
                Bin::Op(o) => bin.push_str(&hex::encode([o.0])),
                Bin::Bytes(b) => bin.push_str(&hex::encode(b)),
                Bin::Text => {}
            }
        }
        (bin, errors)
    }

    fn next(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        self.pos += 1;
        t
    }

    /// compileLine compiles a single line instruction e.g. "push 1", "jump @label".
    fn compile_line(&mut self) -> Result<(), String> {
        let n = self.next();
        if n.typ != TokenType::LineStart {
            return Err(compile_err(&n, n.typ.name(), TokenType::LineStart.name()));
        }

        let lvalue = self.next();
        match lvalue.typ {
            TokenType::Eof => return Ok(()),
            TokenType::Element => self.compile_element(&lvalue)?,
            TokenType::LabelDef => self.compile_label(),
            TokenType::LineEnd => return Ok(()),
            _ => {
                return Err(compile_err(
                    &lvalue,
                    &lvalue.text,
                    &format!("{} or {}", TokenType::LabelDef.name(), TokenType::Element.name()),
                ))
            }
        }

        let n = self.next();
        if n.typ != TokenType::LineEnd {
            return Err(compile_err(&n, &n.text, TokenType::LineEnd.name()));
        }
        Ok(())
    }

    fn compile_number(&mut self, element: &Token) -> usize {
        let mut num = big_bytes(&element.text);
        if num.is_empty() {
            num = vec![0];
        }
        let n = num.len();
        self.push_bin(Bin::Bytes(num));
        n
    }

    /// compileElement compiles the element (push & label or both) to a binary representation
    /// and may error if incorrect statements where fed.
    fn compile_element(&mut self, element: &Token) -> Result<(), String> {
        // check for a jump. jumps must be read and compiled from right to left.
        if is_jump(&element.text) {
            let rvalue = self.next();
            match rvalue.typ {
                TokenType::Number => {
                    self.compile_number(&rvalue);
                }
                TokenType::StringValue => {
                    // strings are quoted, remove them (a Go string on the binary stack is dropped
                    // when the binary is turned to hex)
                    self.push_bin(Bin::Text);
                }
                TokenType::Label => {
                    self.push_bin(Bin::Op(OpCode::PUSH4));
                    let pos = *self.labels.get(&rvalue.text).unwrap_or(&0) as u64;
                    let mut b = pos.to_be_bytes().to_vec();
                    while b.first() == Some(&0) {
                        b.remove(0);
                    }
                    let mut padded = vec![0u8; 4usize.saturating_sub(b.len())];
                    padded.extend(b);
                    self.push_bin(Bin::Bytes(padded));
                }
                TokenType::LineEnd => self.pos -= 1,
                _ => return Err(compile_err(&rvalue, &rvalue.text, "number, string or label")),
            }
            // push the operation
            self.push_bin(Bin::Op(to_binary(&element.text)));
            return Ok(());
        } else if is_push(&element.text) {
            // handle pushes. pushes are read from left to right.
            let rvalue = self.next();
            let value: Vec<u8> = match rvalue.typ {
                TokenType::Number => {
                    let v = big_bytes(&rvalue.text);
                    if v.is_empty() {
                        vec![0]
                    } else {
                        v
                    }
                }
                TokenType::StringValue => rvalue.text.as_bytes()[1..rvalue.text.len() - 1].to_vec(),
                TokenType::Label => {
                    let pos = *self.labels.get(&rvalue.text).unwrap_or(&0) as u64;
                    let mut b = pos.to_be_bytes().to_vec();
                    while b.first() == Some(&0) {
                        b.remove(0);
                    }
                    let mut padded = vec![0u8; 4usize.saturating_sub(b.len())];
                    padded.extend(b);
                    padded
                }
                _ => return Err(compile_err(&rvalue, &rvalue.text, "number, string or label")),
            };

            if value.len() > 32 {
                return Err(format!("{} type error: unsupported string or number with size > 32", rvalue.lineno));
            }

            self.push_bin(Bin::Op(OpCode((OpCode::PUSH1.0 as i64 - 1 + value.len() as i64) as u8)));
            self.push_bin(Bin::Bytes(value));
        } else {
            self.push_bin(Bin::Op(to_binary(&element.text)));
        }
        Ok(())
    }

    /// compileLabel pushes a jumpdest to the binary slice.
    fn compile_label(&mut self) {
        self.push_bin(Bin::Op(OpCode::JUMPDEST));
    }

    fn push_bin(&mut self, v: Bin) {
        if self.debug {
            match &v {
                Bin::Op(o) => println!("{}: {}", self.binary.len(), o),
                Bin::Bytes(b) => println!("{}: {:?}", self.binary.len(), b),
                Bin::Text => println!("{}: <string>", self.binary.len()),
            }
        }
        self.binary.push(v);
    }
}

/// `cmd/evm/internal/compiler.Compile`: prints the compile errors (as `file:error`) to stdout.
pub fn compile(fn_name: &str, src: &[u8], debug: bool) -> Result<String, String> {
    let mut compiler = Compiler::new(debug);
    compiler.feed(src, debug);

    let (bin, errors) = compiler.compile();
    if !errors.is_empty() {
        // report errors
        for err in &errors {
            println!("{fn_name}:{err}");
        }
        return Err("compiling failed".to_string());
    }
    Ok(bin)
}

// Ports of core/asm/{asm_test,compiler_test,lex_test}.go.
#[cfg(test)]
mod tests {
    use super::*;

    fn count(script: &[u8]) -> (usize, Option<String>) {
        let mut it = InstructionIterator::new(script);
        let mut cnt = 0;
        while it.next() {
            cnt += 1;
        }
        (cnt, it.error().map(|s| s.to_string()))
    }

    /// Tests disassembling the instructions for valid evm code
    #[test]
    fn test_instruction_iterator_valid() {
        let (cnt, err) = count(&go_hex_decode("61000000").unwrap());
        assert_eq!(err, None);
        assert_eq!(cnt, 2);
    }

    /// Tests disassembling the instructions for invalid evm code
    #[test]
    fn test_instruction_iterator_invalid() {
        let (cnt, err) = count(&go_hex_decode("6100").unwrap());
        assert!(err.is_some(), "Expected an error, but got {cnt} instead.");
    }

    /// Tests disassembling the instructions for empty evm code
    #[test]
    fn test_instruction_iterator_empty() {
        let (cnt, err) = count(&go_hex_decode("").unwrap());
        assert_eq!(err, None);
        assert_eq!(cnt, 0);
    }

    #[test]
    fn test_compiler() {
        let tests = [
            ("\n\tGAS\n\tlabel:\n\tPUSH @label\n", "5a5b6300000001"),
            ("\n\tPUSH @label\n\tlabel:\n", "63000000055b"),
            ("\n\tPUSH @label\n\tJUMP\n\tlabel:\n", "6300000006565b"),
            ("\n\tJUMP @label\n\tlabel:\n", "6300000006565b"),
        ];
        for (input, want) in tests {
            let mut c = Compiler::new(false);
            c.feed(input.as_bytes(), false);
            let (output, err) = c.compile();
            assert!(err.is_empty(), "compile error: {err:?}\ninput: {input}");
            assert_eq!(output, want, "incorrect output\ninput: {input}");
        }
    }

    fn tok(typ: TokenType, text: &str) -> Token {
        Token { typ, lineno: 0, text: text.to_string() }
    }

    #[test]
    fn test_lexer() {
        use TokenType::*;
        let tests = vec![
            (";; this is a comment", vec![tok(LineStart, ""), tok(Eof, "")]),
            ("0x12345678", vec![tok(LineStart, ""), tok(Number, "0x12345678"), tok(Eof, "")]),
            ("0x123ggg", vec![tok(LineStart, ""), tok(Number, "0x123"), tok(Element, "ggg"), tok(Eof, "")]),
            ("12345678", vec![tok(LineStart, ""), tok(Number, "12345678"), tok(Eof, "")]),
            ("123abc", vec![tok(LineStart, ""), tok(Number, "123"), tok(Element, "abc"), tok(Eof, "")]),
            ("0123abc", vec![tok(LineStart, ""), tok(Number, "0123"), tok(Element, "abc"), tok(Eof, "")]),
            ("@foo", vec![tok(LineStart, ""), tok(Label, "foo"), tok(Eof, "")]),
            ("@label123", vec![tok(LineStart, ""), tok(Label, "label123"), tok(Eof, "")]),
        ];
        for (input, want) in tests {
            let got = lex(input.as_bytes(), false);
            assert_eq!(got, want, "input {input:?}");
        }
    }
}
