//! Two-phase assembler with branch/immediate size relaxation.
//!
//! Addresses are absolute: the program is loaded at `LOAD_ADDR` (256), which is where
//! assembly starts, so `.org` addresses must be at least that. A program that begins with `.org`
//! is meant to be loaded there by something else (see `Assembled::origin`).
//!
//! Predefined constants: `VEC_PIT VEC_ILLEGAL VEC_MEMORY VEC_DIVIDE VEC_KBD VEC_TRAP0` (addresses of
//! vector table entries; trap n is `VEC_TRAP0 + 8*n`), `FAULT_ARG`, `FAULT_VEC`, and the device
//! registers `CON_OUT CON_DEC CON_UDEC CON_HEX KBD_STATUS KBD_DATA KBD_CTRL SYS_EXIT` plus the
//! `KBD_READY`, `KBD_EOF` and `KBD_IRQ_EN` bits, and the disk's `DISK_CMD`, `DISK_D_*` block
//! offsets, `DISK_INFO/READ/WRITE` operations and `DISK_OK`/`DISK_E_*` statuses, and the sound
//! device's `AUDIO_*` names (register, block offsets, operations, statuses and the instrument bits).
//!
//! Syntax summary:
//!
//! ```text
//! label:  mnemonic operands   ; comment
//! .include "file.asm"                      textual include, relative to the including file
//! .incbin "file"                           the bytes of a (UTF-8 text) file, in the current section
//! .text / .data                            switch section (default .text)
//! .equ NAME, expr             constant (may only use earlier constants)
//! .org expr / .align expr / .space n[, fill]
//! .byte/.half/.word/.quad e1, e2, ...      1/2/4/8-byte values (may use labels)
//! .ascii "text" / .string "text"           .string appends a NUL
//! ```
//!
//! Sections: the image is all `.text` statements in source order followed by all `.data`
//! statements in source order, so code always starts at the load address and data comes after
//! it, however the source interleaves them. `.org` positions are in that combined layout.
//! `.include` is a textual include; the section in force is restored when the file ends, and a
//! file may not include itself (directly or indirectly). Includes need `assemble_file`.
//!
//! Expressions: numbers (`42`, `0x2a`, `0b101`), char literals (`'a'`, `'\n'`),
//! symbols, and `+`/`-` between them.
//!
//! Macros are textual, expanded as the source is read:
//!
//! ```text
//! .macro name p1, p2=default, ...     body lines, then
//! .endm
//! ```
//!
//! A macro is used like an instruction (`name arg1, arg2`; the name is case-insensitive) and must
//! be defined before its first use. In the body `\p1` is replaced by the argument, `\@` by a
//! number that is different for every expansion (so `loop\@:` is a fresh label each time), and
//! `\()` by nothing (`\p1\()x` keeps `x` from joining the name). A `\` that is not followed by a
//! parameter name, `@`, `()` or another `\` is left alone, so `"\n"` still works in a string. An
//! argument that is missing or empty takes the parameter's default, or is an error without one.
//! Arguments are split like operands, so quoted strings and `[r1 + 8]` may contain commas.
//! Macros may use other macros (up to a depth limit) and are global: one defined in an included
//! file can be used afterwards. The section in force is restored when an expansion ends, so a
//! macro can put a string in `.data` and carry on in `.text`.

use crate::isa::{
    encode_into, encoded_len, fit_size, Form, Op, FAULT_ARG_ADDR, FAULT_VEC_ADDR, LOAD_ADDR, NUM_TRAPS,
    VEC_DIVIDE, VEC_ILLEGAL, VEC_MEMORY, VEC_PIT, VEC_TRAP0, CON_DEC, CON_HEX, CON_OUT, CON_UDEC,
    KBD_CTRL, KBD_DATA, KBD_EOF, KBD_IRQ_EN, KBD_READY, KBD_STATUS, SYS_EXIT, VEC_KBD, FB_BASE, FB_CTRL,
    FB_ENABLE, FB_HEIGHT, FB_WIDTH, DISK_CMD, DISK_D_ADDR, DISK_D_CAPACITY, DISK_D_COUNT, DISK_D_OP,
    DISK_D_SECTOR, DISK_D_STATUS, DISK_E_IO, DISK_E_NODISK, DISK_E_OP, DISK_E_RAM, DISK_E_RANGE,
    DISK_INFO, DISK_OK, DISK_READ, DISK_SECTOR_SIZE, DISK_WRITE, AUDIO_CMD, AUDIO_SAMPLE_RATE, AUDIO_CHANNELS, AUDIO_NOTE_SIZE, AUDIO_SECTION_SIZE, AUDIO_RING_NOTES, AUDIO_BUFFER_SIZE, AUDIO_BLOCK_SIZE, AUDIO_D_OP, AUDIO_D_STATUS, AUDIO_D_ADDR, AUDIO_D_COUNT, AUDIO_D_FREE, AUDIO_D_BUSY, AUDIO_INFO, AUDIO_PLAY, AUDIO_STOP, AUDIO_OK, AUDIO_E_OP, AUDIO_E_COUNT, AUDIO_E_RAM, AUDIO_E_FULL, AUDIO_FREQ_MASK, AUDIO_TRIANGLE, AUDIO_SQUARE, AUDIO_SAW, AUDIO_NOISE,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

const MAX_IMAGE: u64 = 1 << 30;

#[derive(Debug, Clone)]
pub struct AsmError {
    pub line: usize,
    pub msg: String,
    /// The included file the error is in; `None` for the main source.
    pub file: Option<String>,
}

impl fmt::Display for AsmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.file {
            Some(file) => write!(f, "{file}: line {}: {}", self.line, self.msg),
            None => write!(f, "line {}: {}", self.line, self.msg),
        }
    }
}

impl std::error::Error for AsmError {}

/// Result of assembling a program.
pub struct Assembled {
    /// Program bytes; `image[0]` is at address `LOAD_ADDR` (256).
    pub image: Vec<u8>,
    /// Label addresses.
    pub symbols: BTreeMap<String, u64>,
    /// Address just past the last `.text` item: where `.data` starts (or the image ends).
    pub text_end: u64,
    /// Address of the first byte the program emits: `LOAD_ADDR`, or the `.org` it starts with.
    /// `image[origin - LOAD_ADDR..]` is the program without the zero padding in front of it.
    pub origin: u64,
}

#[derive(Clone, Debug)]
enum Term {
    Num(i64),
    Sym(String),
}

#[derive(Clone, Debug)]
struct Expr {
    /// (negated, term)
    terms: Vec<(bool, Term)>,
}

impl Expr {
    fn num(n: i64) -> Expr {
        Expr { terms: vec![(false, Term::Num(n))] }
    }

    fn eval(&self, syms: &HashMap<String, i64>) -> Result<i64, String> {
        let mut acc = 0i64;
        for (neg, t) in &self.terms {
            let v = match t {
                Term::Num(n) => *n,
                Term::Sym(s) => *syms.get(s).ok_or_else(|| format!("undefined symbol '{s}'"))?,
            };
            acc = if *neg { acc.wrapping_sub(v) } else { acc.wrapping_add(v) };
        }
        Ok(acc)
    }
}

enum Item {
    Label(String),
    Instr { op: Op, rd: u8, rs: u8, imm: Option<Expr> },
    Data(Vec<u8>),
    Value { width: usize, expr: Expr },
    Org(u64),
    Align(u64),
    Space(u64, u8),
}

struct Stmt {
    item: Item,
    line: usize,
    /// The included file this came from (None for the main source).
    file: Option<Rc<str>>,
    /// 0 = `.text`, 1 = `.data`.
    section: u8,
    /// The macro this statement was expanded from, if any (its line is the invocation's).
    via: Option<Rc<str>>,
}

impl Stmt {
    fn err(&self, msg: String) -> AsmError {
        let msg = match &self.via {
            Some(m) => format!("{msg} (in macro '{m}')"),
            None => msg,
        };
        AsmError { line: self.line, msg, file: self.file.as_ref().map(|f| f.to_string()) }
    }
}

/// A `.macro`: its parameters (with optional defaults) and its body as raw source lines.
struct Macro {
    name: String,
    params: Vec<(String, Option<String>)>,
    body: Vec<String>,
    /// Line of the `.macro` directive, for the "no .endm" error.
    line: usize,
}

/// How deeply macros may use macros, and how many body lines one assembly may expand (so a macro
/// that calls itself, or a blow-up of calls, is an error rather than a hang).
const MAX_MACRO_DEPTH: usize = 32;
const MAX_MACRO_LINES: usize = 1_000_000;

/// A parse failure: a bare message (the caller knows the line) or a finished error from an
/// included file.
enum PErr {
    Msg(String),
    Full(AsmError),
}

impl From<String> for PErr {
    fn from(s: String) -> PErr {
        PErr::Msg(s)
    }
}

/// An included file as found by a resolver.
pub struct Resolved {
    /// Name used in error messages.
    pub name: String,
    /// Identity used to detect include cycles.
    pub key: String,
    pub text: String,
}

/// Finds `.include` files: given the path as written and the name of the including file.
pub type Resolver<'a> = &'a mut dyn FnMut(&str, Option<&str>) -> Result<Resolved, String>;

const MAX_INCLUDE_DEPTH: usize = 16;

// ---------------------------------------------------------------- lexing helpers

/// Parse an integer literal: decimal, 0x hex, 0b binary, optional leading '-', `_` separators.
pub fn parse_int(s: &str) -> Result<i64, String> {
    let s = s.trim();
    let (neg, body) = match s.strip_prefix('-') {
        Some(r) => (true, r.trim()),
        None => (false, s),
    };
    let clean: String = body.chars().filter(|c| *c != '_').collect();
    let parsed = if let Some(h) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        u64::from_str_radix(h, 16)
    } else if let Some(b) = clean.strip_prefix("0b").or_else(|| clean.strip_prefix("0B")) {
        u64::from_str_radix(b, 2)
    } else {
        clean.parse::<u64>()
    };
    let v = parsed.map_err(|_| format!("invalid number '{s}'"))? as i64;
    Ok(if neg { v.wrapping_neg() } else { v })
}

fn strip_comment(s: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut esc = false;
    for (i, c) in s.char_indices() {
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == q {
                quote = None;
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
        } else if c == ';' || c == '#' {
            return &s[..i];
        }
    }
    s
}

/// Split on commas that are outside quotes and brackets.
fn split_operands(s: &str) -> Vec<String> {
    let s = s.trim();
    if s.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut esc = false;
    let mut depth = 0i32;
    for c in s.chars() {
        if let Some(q) = quote {
            cur.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            '[' => {
                depth += 1;
                cur.push(c);
            }
            ']' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => out.push(std::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn unescape(inner: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match it.next() {
            Some('n') => out.push(b'\n'),
            Some('t') => out.push(b'\t'),
            Some('r') => out.push(b'\r'),
            Some('0') => out.push(0),
            Some('\\') => out.push(b'\\'),
            Some('\'') => out.push(b'\''),
            Some('"') => out.push(b'"'),
            Some('x') => {
                let h: String = it.by_ref().take(2).collect();
                let v = u8::from_str_radix(&h, 16).map_err(|_| format!("bad escape '\\x{h}'"))?;
                out.push(v);
            }
            Some(o) => return Err(format!("unknown escape '\\{o}'")),
            None => return Err("dangling backslash".to_string()),
        }
    }
    Ok(out)
}

fn parse_string_literal(s: &str) -> Result<Vec<u8>, String> {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        unescape(&s[1..s.len() - 1])
    } else {
        Err(format!("expected a quoted string, got '{s}'"))
    }
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '.' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '$')
}

fn parse_reg(s: &str) -> Option<u8> {
    let s = s.trim().to_ascii_lowercase();
    match s.as_str() {
        "sp" => return Some(14),
        "lr" => return Some(15),
        "zero" => return Some(0),
        _ => {}
    }
    let n: u8 = s.strip_prefix('r')?.parse().ok()?;
    if n < 16 && s.len() == 1 + n.to_string().len() {
        Some(n)
    } else {
        None
    }
}

fn expect_reg(s: &str) -> Result<u8, String> {
    parse_reg(s).ok_or_else(|| format!("expected a register, got '{}'", s.trim()))
}

fn parse_expr(s: &str) -> Result<Expr, String> {
    let b: Vec<char> = s.trim().chars().collect();
    if b.is_empty() {
        return Err("missing value".to_string());
    }
    let mut i = 0usize;
    let mut terms = Vec::new();
    let mut neg = false;
    let mut expect_term = true;
    while i < b.len() {
        if b[i].is_whitespace() {
            i += 1;
            continue;
        }
        if expect_term {
            if b[i] == '+' || b[i] == '-' {
                if b[i] == '-' {
                    neg = !neg;
                }
                i += 1;
                continue;
            }
            let start = i;
            let term = if b[i] == '\'' {
                let mut j = i + 1;
                let mut esc = false;
                while j < b.len() && (esc || b[j] != '\'') {
                    esc = !esc && b[j] == '\\';
                    j += 1;
                }
                if j >= b.len() {
                    return Err("unterminated character literal".to_string());
                }
                let inner: String = b[i + 1..j].iter().collect();
                let bytes = unescape(&inner)?;
                if bytes.len() != 1 {
                    return Err(format!("character literal '{inner}' must be one byte"));
                }
                i = j + 1;
                Term::Num(bytes[0] as i64)
            } else {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], '_' | '.' | '$')) {
                    i += 1;
                }
                if start == i {
                    return Err(format!("unexpected '{}' in expression", b[i]));
                }
                let text: String = b[start..i].iter().collect();
                if text.chars().next().unwrap().is_ascii_digit() {
                    Term::Num(parse_int(&text)?)
                } else {
                    Term::Sym(text)
                }
            };
            terms.push((neg, term));
            neg = false;
            expect_term = false;
        } else {
            match b[i] {
                '+' => neg = false,
                '-' => neg = true,
                c => return Err(format!("unexpected '{c}' in expression")),
            }
            i += 1;
            expect_term = true;
        }
    }
    if expect_term {
        return Err("expression ends with an operator".to_string());
    }
    Ok(Expr { terms })
}

/// `[rb]`, `[rb + expr]`, `[rb - expr]`
fn parse_mem(s: &str) -> Result<(u8, Expr), String> {
    let s = s.trim();
    let inner = s
        .strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .ok_or_else(|| format!("expected a memory operand like [r1 + 8], got '{s}'"))?;
    match inner.find(['+', '-']) {
        None => Ok((expect_reg(inner)?, Expr::num(0))),
        Some(p) => Ok((expect_reg(&inner[..p])?, parse_expr(&inner[p..])?)),
    }
}

// ---------------------------------------------------------------- parsing

struct Parser {
    stmts: Vec<Stmt>,
    consts: HashMap<String, i64>,
    defined: HashSet<String>,
    mnemonics: HashMap<&'static str, Op>,
    section: u8,
    /// Name of the file being parsed (None for the main source) and the include stack's keys.
    cur_file: Option<Rc<str>>,
    stack: Vec<String>,
    macros: HashMap<String, Rc<Macro>>,
    /// Name of the innermost macro being expanded.
    cur_macro: Option<Rc<str>>,
    macro_depth: usize,
    /// Expansions so far (the number `\@` stands for) and body lines expanded so far.
    macro_count: u64,
    macro_lines: usize,
}

impl Parser {
    fn new() -> Parser {
        // Predefined constants: vector table entry addresses, the fault info words, and the
        // memory-mapped device registers.
        let predefined: &[(&str, u64)] = &[
            ("VEC_PIT", 8 * VEC_PIT as u64),
            ("VEC_ILLEGAL", 8 * VEC_ILLEGAL as u64),
            ("VEC_MEMORY", 8 * VEC_MEMORY as u64),
            ("VEC_DIVIDE", 8 * VEC_DIVIDE as u64),
            ("VEC_KBD", 8 * VEC_KBD as u64),
            ("VEC_TRAP0", 8 * VEC_TRAP0 as u64),
            ("FAULT_ARG", FAULT_ARG_ADDR),
            ("FAULT_VEC", FAULT_VEC_ADDR),
            ("CON_OUT", CON_OUT),
            ("CON_DEC", CON_DEC),
            ("CON_UDEC", CON_UDEC),
            ("CON_HEX", CON_HEX),
            ("KBD_STATUS", KBD_STATUS),
            ("KBD_DATA", KBD_DATA),
            ("KBD_READY", KBD_READY),
            ("KBD_EOF", KBD_EOF),
            ("SYS_EXIT", SYS_EXIT),
            ("KBD_CTRL", KBD_CTRL),
            ("KBD_IRQ_EN", KBD_IRQ_EN),
            ("FB_BASE", FB_BASE),
            ("FB_WIDTH", FB_WIDTH),
            ("FB_HEIGHT", FB_HEIGHT),
            ("FB_CTRL", FB_CTRL),
            ("FB_ENABLE", FB_ENABLE),
            ("DISK_CMD", DISK_CMD),
            ("DISK_SECTOR_SIZE", DISK_SECTOR_SIZE),
            ("DISK_D_OP", DISK_D_OP),
            ("DISK_D_SECTOR", DISK_D_SECTOR),
            ("DISK_D_ADDR", DISK_D_ADDR),
            ("DISK_D_COUNT", DISK_D_COUNT),
            ("DISK_D_STATUS", DISK_D_STATUS),
            ("DISK_D_CAPACITY", DISK_D_CAPACITY),
            ("DISK_INFO", DISK_INFO),
            ("DISK_READ", DISK_READ),
            ("DISK_WRITE", DISK_WRITE),
            ("DISK_OK", DISK_OK),
            ("DISK_E_NODISK", DISK_E_NODISK),
            ("DISK_E_RANGE", DISK_E_RANGE),
            ("DISK_E_RAM", DISK_E_RAM),
            ("DISK_E_OP", DISK_E_OP),
            ("DISK_E_IO", DISK_E_IO),
            ("AUDIO_CMD", AUDIO_CMD),
            ("AUDIO_SAMPLE_RATE", AUDIO_SAMPLE_RATE),
            ("AUDIO_CHANNELS", AUDIO_CHANNELS),
            ("AUDIO_NOTE_SIZE", AUDIO_NOTE_SIZE),
            ("AUDIO_SECTION_SIZE", AUDIO_SECTION_SIZE),
            ("AUDIO_RING_NOTES", AUDIO_RING_NOTES),
            ("AUDIO_BUFFER_SIZE", AUDIO_BUFFER_SIZE),
            ("AUDIO_BLOCK_SIZE", AUDIO_BLOCK_SIZE),
            ("AUDIO_D_OP", AUDIO_D_OP),
            ("AUDIO_D_STATUS", AUDIO_D_STATUS),
            ("AUDIO_D_ADDR", AUDIO_D_ADDR),
            ("AUDIO_D_COUNT", AUDIO_D_COUNT),
            ("AUDIO_D_FREE", AUDIO_D_FREE),
            ("AUDIO_D_BUSY", AUDIO_D_BUSY),
            ("AUDIO_INFO", AUDIO_INFO),
            ("AUDIO_PLAY", AUDIO_PLAY),
            ("AUDIO_STOP", AUDIO_STOP),
            ("AUDIO_OK", AUDIO_OK),
            ("AUDIO_E_OP", AUDIO_E_OP),
            ("AUDIO_E_COUNT", AUDIO_E_COUNT),
            ("AUDIO_E_RAM", AUDIO_E_RAM),
            ("AUDIO_E_FULL", AUDIO_E_FULL),
            ("AUDIO_FREQ_MASK", AUDIO_FREQ_MASK),
            ("AUDIO_TRIANGLE", AUDIO_TRIANGLE),
            ("AUDIO_SQUARE", AUDIO_SQUARE),
            ("AUDIO_SAW", AUDIO_SAW),
            ("AUDIO_NOISE", AUDIO_NOISE),
        ];
        Parser {
            stmts: Vec::new(),
            consts: predefined.iter().map(|(n, v)| (n.to_string(), *v as i64)).collect(),
            defined: predefined.iter().map(|(n, _)| n.to_string()).collect(),
            mnemonics: Op::ALL.iter().map(|o| (o.mnemonic(), *o)).collect(),
            section: 0,
            cur_file: None,
            stack: Vec::new(),
            macros: HashMap::new(),
            cur_macro: None,
            macro_depth: 0,
            macro_count: 0,
            macro_lines: 0,
        }
    }

    fn define(&mut self, name: &str) -> Result<(), String> {
        if parse_reg(name).is_some() {
            return Err(format!("'{name}' is a register name"));
        }
        if !self.defined.insert(name.to_string()) {
            return Err(format!("symbol '{name}' defined twice"));
        }
        Ok(())
    }

    fn const_eval(&self, s: &str) -> Result<i64, String> {
        parse_expr(s)?.eval(&self.consts)
    }

    fn push(&mut self, item: Item, line: usize) {
        self.stmts.push(Stmt {
            item,
            line,
            file: self.cur_file.clone(),
            section: self.section,
            via: self.cur_macro.clone(),
        });
    }

    /// Parse a whole file's text. `name` is None for the main source.
    fn parse_source(&mut self, name: Option<&str>, key: String, text: &str, res: Resolver) -> Result<(), AsmError> {
        let saved = (self.cur_file.take(), self.section, self.cur_macro.take());
        self.cur_file = name.map(Rc::from);
        self.stack.push(key);
        let mut defining: Option<Macro> = None;
        for (n, raw) in text.lines().enumerate() {
            match self.parse_source_line(raw, n + 1, &mut defining, res) {
                Ok(()) => {}
                Err(PErr::Msg(msg)) => {
                    return Err(AsmError { line: n + 1, msg, file: name.map(String::from) });
                }
                Err(PErr::Full(e)) => return Err(e),
            }
        }
        if let Some(m) = defining {
            let msg = format!(".macro '{}' has no .endm", m.name);
            return Err(AsmError { line: m.line, msg, file: name.map(String::from) });
        }
        self.stack.pop();
        self.cur_file = saved.0;
        self.cur_macro = saved.2;
        if name.is_some() {
            self.section = saved.1; // an include does not change the includer's section
        }
        Ok(())
    }

    /// One line of a file: part of a macro definition if one is open, the start of one, or an
    /// ordinary line.
    fn parse_source_line(
        &mut self,
        raw: &str,
        line: usize,
        defining: &mut Option<Macro>,
        res: Resolver,
    ) -> Result<(), PErr> {
        let text = strip_comment(raw).trim();
        let (first, rest) = match text.find(char::is_whitespace) {
            Some(i) => (&text[..i], text[i..].trim()),
            None => (text, ""),
        };
        let first = first.to_ascii_lowercase();
        if let Some(def) = defining {
            match first.as_str() {
                ".endm" | ".endmacro" => {
                    if !rest.is_empty() {
                        return Err(PErr::Msg(format!("{first} takes no operands")));
                    }
                    let m = defining.take().expect("a macro is open");
                    self.macros.insert(m.name.to_ascii_lowercase(), Rc::new(m));
                }
                ".macro" => return Err(PErr::Msg("macro definitions cannot be nested".to_string())),
                _ => def.body.push(raw.to_string()),
            }
            return Ok(());
        }
        if first == ".macro" {
            *defining = Some(self.macro_header(rest, line)?);
            return Ok(());
        }
        self.parse_line(raw, line, res)
    }

    /// The part of `.macro name p1, p2=default` after the directive.
    fn macro_header(&self, rest: &str, line: usize) -> Result<Macro, String> {
        let (name, params) = match rest.find(char::is_whitespace) {
            Some(i) => (&rest[..i], rest[i..].trim()),
            None => (rest, ""),
        };
        if !is_macro_name(name) {
            return Err(format!(".macro needs a name made of letters, digits and '_', got '{name}'"));
        }
        let lower = name.to_ascii_lowercase();
        if self.mnemonics.contains_key(lower.as_str()) || parse_reg(name).is_some() {
            return Err(format!("'{name}' is an instruction or register name and cannot be a macro"));
        }
        if self.macros.contains_key(&lower) {
            return Err(format!("macro '{name}' defined twice"));
        }
        let mut out: Vec<(String, Option<String>)> = Vec::new();
        for p in split_operands(params) {
            let (pname, default) = match p.split_once('=') {
                Some((n, d)) => (n.trim().to_string(), Some(d.trim().to_string())),
                None => (p.clone(), None),
            };
            if !is_macro_name(&pname) {
                return Err(format!("bad parameter '{p}' (a name, or name=default)"));
            }
            if out.iter().any(|(n, _)| *n == pname) {
                return Err(format!("macro '{name}' has two parameters called '{pname}'"));
            }
            out.push((pname, default));
        }
        Ok(Macro { name: name.to_string(), params: out, body: Vec::new(), line })
    }

    /// Expand a use of `m`: bind its arguments, then parse each body line as if it had been
    /// written at the call. Everything it emits is attributed to the line of the call.
    fn expand_macro(&mut self, m: &Rc<Macro>, rest: &str, line: usize, res: Resolver) -> Result<(), PErr> {
        if self.macro_depth >= MAX_MACRO_DEPTH {
            return Err(PErr::Msg(format!(
                "macros are nested more than {MAX_MACRO_DEPTH} deep: does '{}' use itself?",
                m.name
            )));
        }
        let args = split_operands(rest);
        if args.len() > m.params.len() {
            return Err(PErr::Msg(format!(
                "macro '{}' takes at most {} argument(s), got {}",
                m.name,
                m.params.len(),
                args.len()
            )));
        }
        let mut vals = Vec::with_capacity(m.params.len());
        for (i, (pname, default)) in m.params.iter().enumerate() {
            match (args.get(i).filter(|a| !a.is_empty()), default) {
                (Some(a), _) => vals.push(a.clone()),
                (None, Some(d)) => vals.push(d.clone()),
                (None, None) => {
                    return Err(PErr::Msg(format!("macro '{}' needs a value for '{pname}'", m.name)));
                }
            }
        }
        self.macro_count += 1;
        let id = self.macro_count;
        let saved = (self.section, self.cur_macro.replace(Rc::from(m.name.as_str())));
        self.macro_depth += 1;
        let mut result = Ok(());
        for (k, body_line) in m.body.iter().enumerate() {
            self.macro_lines += 1;
            if self.macro_lines > MAX_MACRO_LINES {
                result = Err(PErr::Msg("macros expanded to too many lines".to_string()));
                break;
            }
            let text = substitute(body_line, &m.params, &vals, id);
            if let Err(e) = self.parse_line(&text, line, res) {
                result = Err(match e {
                    PErr::Msg(msg) => PErr::Msg(format!("{msg} (in macro '{}', body line {})", m.name, k + 1)),
                    full => full,
                });
                break;
            }
        }
        self.macro_depth -= 1;
        self.section = saved.0; // an expansion does not change the caller's section
        self.cur_macro = saved.1;
        result
    }

    fn parse_line(&mut self, raw: &str, line: usize, res: Resolver) -> Result<(), PErr> {
        let mut text = strip_comment(raw).trim();
        // leading labels
        while let Some(colon) = text.find(':') {
            let name = text[..colon].trim();
            if !is_ident(name) {
                break;
            }
            self.define(name)?;
            self.push(Item::Label(name.to_string()), line);
            text = text[colon + 1..].trim();
        }
        if text.is_empty() {
            return Ok(());
        }
        let (word, rest) = match text.find(char::is_whitespace) {
            Some(i) => (&text[..i], text[i..].trim()),
            None => (text, ""),
        };
        if !word.starts_with('.') {
            if let Some(m) = self.macros.get(&word.to_ascii_lowercase()).cloned() {
                return self.expand_macro(&m, rest, line, res);
            }
        }
        let ops = split_operands(rest);
        if let Some(dir) = word.strip_prefix('.') {
            return self.directive(&dir.to_ascii_lowercase(), rest, &ops, line, res);
        }
        let op = *self
            .mnemonics
            .get(word.to_ascii_lowercase().as_str())
            .ok_or_else(|| format!("unknown instruction '{word}'"))?;
        let item = parse_instr(op, &ops)?;
        self.push(item, line);
        Ok(())
    }

    fn directive(&mut self, name: &str, rest: &str, ops: &[String], line: usize, res: Resolver) -> Result<(), PErr> {
        match name {
            "text" | "data" => {
                if !rest.is_empty() {
                    return Err(PErr::Msg(format!(".{name} takes no operands")));
                }
                self.section = (name == "data") as u8;
            }
            "include" => {
                if ops.len() != 1 {
                    return Err(PErr::Msg(".include needs a quoted file name".to_string()));
                }
                let path = String::from_utf8(parse_string_literal(&ops[0])?)
                    .map_err(|_| PErr::Msg("file name is not UTF-8".to_string()))?;
                let found = res(&path, self.cur_file.as_deref())?;
                if self.stack.contains(&found.key) {
                    return Err(PErr::Msg(format!("include cycle: '{}' includes itself", found.name)));
                }
                if self.stack.len() >= MAX_INCLUDE_DEPTH {
                    return Err(PErr::Msg("includes are nested too deeply".to_string()));
                }
                self.parse_source(Some(&found.name), found.key, &found.text, res).map_err(PErr::Full)?;
            }
            "incbin" => {
                if ops.len() != 1 {
                    return Err(PErr::Msg(".incbin needs a quoted file name".to_string()));
                }
                let path = String::from_utf8(parse_string_literal(&ops[0])?)
                    .map_err(|_| PErr::Msg("file name is not UTF-8".to_string()))?;
                let found = res(&path, self.cur_file.as_deref())?;
                self.push(Item::Data(found.text.into_bytes()), line);
            }
            _ => self.directive_plain(name, rest, ops, line)?,
        }
        Ok(())
    }

    fn directive_plain(&mut self, name: &str, rest: &str, ops: &[String], line: usize) -> Result<(), String> {
        match name {
            "equ" => {
                if ops.len() != 2 {
                    return Err(".equ needs NAME, value".to_string());
                }
                if !is_ident(&ops[0]) {
                    return Err(format!("invalid constant name '{}'", ops[0]));
                }
                let v = self.const_eval(&ops[1])?;
                self.define(&ops[0])?;
                self.consts.insert(ops[0].clone(), v);
            }
            "org" => {
                let v = self.const_eval(rest)?;
                if v < 0 {
                    return Err(".org address must not be negative".to_string());
                }
                self.push(Item::Org(v as u64), line);
            }
            "align" => {
                let v = self.const_eval(rest)?;
                if v <= 0 {
                    return Err(".align needs a positive value".to_string());
                }
                self.push(Item::Align(v as u64), line);
            }
            "space" => {
                if ops.is_empty() || ops.len() > 2 {
                    return Err(".space needs a size and optional fill byte".to_string());
                }
                let n = self.const_eval(&ops[0])?;
                let fill = if ops.len() == 2 { self.const_eval(&ops[1])? } else { 0 };
                if n < 0 || n as u64 > MAX_IMAGE {
                    return Err("invalid .space size".to_string());
                }
                self.push(Item::Space(n as u64, fill as u8), line);
            }
            "byte" | "half" | "word" | "quad" => {
                let width = match name {
                    "byte" => 1,
                    "half" => 2,
                    "word" => 4,
                    _ => 8,
                };
                if ops.is_empty() {
                    return Err(format!(".{name} needs at least one value"));
                }
                for o in ops {
                    let expr = parse_expr(o)?;
                    self.push(Item::Value { width, expr }, line);
                }
            }
            "ascii" | "string" | "asciz" => {
                if ops.is_empty() {
                    return Err(format!(".{name} needs a string"));
                }
                for o in ops {
                    let mut bytes = parse_string_literal(o)?;
                    if name != "ascii" {
                        bytes.push(0);
                    }
                    self.push(Item::Data(bytes), line);
                }
            }
            "endm" | "endmacro" => return Err(format!(".{name} without a matching .macro")),
            "macro" => return Err(".macro must be the first thing on its line".to_string()),
            _ => return Err(format!("unknown directive '.{name}'")),
        }
        Ok(())
    }
}

/// A macro or parameter name: letters, digits and `_`, not starting with a digit.
fn is_macro_name(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Replace `\param`, `\@` and `\()` in a macro body line. A backslash that starts none of these
/// (including `\\`) is copied as it is, so string escapes survive.
fn substitute(line: &str, params: &[(String, Option<String>)], vals: &[String], id: u64) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let c = chars[i + 1];
            if c == '@' {
                out.push_str(&id.to_string());
                i += 2;
                continue;
            }
            if c == '(' && chars.get(i + 2) == Some(&')') {
                i += 3;
                continue;
            }
            if c == '\\' {
                out.push_str("\\\\");
                i += 2;
                continue;
            }
            if c.is_ascii_alphabetic() || c == '_' {
                let mut j = i + 1;
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                let name: String = chars[i + 1..j].iter().collect();
                if let Some(k) = params.iter().position(|(p, _)| *p == name) {
                    out.push_str(&vals[k]);
                    i = j;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn parse_instr(op: Op, ops: &[String]) -> Result<Item, String> {
    let want = |n: usize| -> Result<(), String> {
        if ops.len() == n {
            Ok(())
        } else {
            Err(format!("'{}' takes {n} operand(s), got {}", op.mnemonic(), ops.len()))
        }
    };
    let (mut rd, mut rs, mut imm) = (0u8, 0u8, None);
    match op.form() {
        Form::None => want(0)?,
        Form::R => {
            want(1)?;
            rd = expect_reg(&ops[0])?;
        }
        Form::RR => {
            want(2)?;
            rd = expect_reg(&ops[0])?;
            rs = expect_reg(&ops[1])?;
        }
        Form::RI => {
            want(2)?;
            rd = expect_reg(&ops[0])?;
            imm = Some(parse_expr(&ops[1])?);
        }
        Form::Ld => {
            want(2)?;
            rd = expect_reg(&ops[0])?;
            let (b, e) = parse_mem(&ops[1])?;
            rs = b;
            imm = Some(e);
        }
        Form::St => {
            want(2)?;
            let (b, e) = parse_mem(&ops[0])?;
            rs = b;
            imm = Some(e);
            rd = expect_reg(&ops[1])?;
        }
        Form::J | Form::I => {
            want(1)?;
            imm = Some(parse_expr(&ops[0])?);
        }
    }
    Ok(Item::Instr { op, rd, rs, imm })
}

// ---------------------------------------------------------------- layout and emit

/// Statement addresses, label addresses, and the address where `.text` ends.
type Layout = (Vec<u64>, HashMap<String, i64>, u64);

fn layout(stmts: &[Stmt], sizes: &[u8]) -> Result<Layout, AsmError> {
    let mut addrs = Vec::with_capacity(stmts.len());
    let mut labels = HashMap::new();
    let mut addr = LOAD_ADDR;
    let mut text_end = LOAD_ADDR;
    for (i, st) in stmts.iter().enumerate() {
        addrs.push(addr);
        match &st.item {
            Item::Label(n) => {
                labels.insert(n.clone(), addr as i64);
            }
            Item::Instr { op, .. } => addr += encoded_len(op.form(), sizes[i]),
            Item::Data(d) => addr += d.len() as u64,
            Item::Value { width, .. } => addr += *width as u64,
            Item::Org(a) => {
                if *a < addr {
                    return Err(st.err(format!(".org {a:#x} is before the current address {addr:#x}")));
                }
                addr = *a;
            }
            Item::Align(n) => addr = addr.div_ceil(*n) * *n,
            Item::Space(n, _) => addr += *n,
        }
        if addr > MAX_IMAGE {
            return Err(st.err("program too large".to_string()));
        }
        if st.section == 0 {
            text_end = addr;
        }
    }
    Ok((addrs, labels, text_end))
}

fn fits_width(v: i64, w: usize) -> bool {
    if w >= 8 {
        return true;
    }
    let bits = 8 * w as u32;
    v >= -(1i64 << (bits - 1)) && v < (1i64 << bits)
}

fn pad_to(image: &mut Vec<u8>, addr: u64) {
    let off = (addr - LOAD_ADDR) as usize;
    if image.len() < off {
        image.resize(off, 0);
    }
}

/// Assemble source text into a flat image. `.include` is not available (there is no file to
/// resolve paths against); use [`assemble_file`] or [`assemble_with`].
pub fn assemble(source: &str) -> Result<Assembled, AsmError> {
    assemble_with(source, &mut |_, _| Err(".include needs a file; use assemble_file".to_string()))
}

/// Assemble a file; `.include` paths are relative to the including file.
pub fn assemble_file(path: &str) -> Result<Assembled, AsmError> {
    let io = |e: std::io::Error| AsmError { line: 0, msg: format!("{path}: {e}"), file: None };
    let source = std::fs::read_to_string(path).map_err(io)?;
    let mut res = |inc: &str, from: Option<&str>| -> Result<Resolved, String> {
        // the main file is `path`; included files carry their own (joined) names
        let from = from.unwrap_or(path);
        let full = std::path::Path::new(from).parent().unwrap_or(std::path::Path::new("")).join(inc);
        let name = full.display().to_string();
        let text = std::fs::read_to_string(&full).map_err(|e| format!("{name}: {e}"))?;
        let key = std::fs::canonicalize(&full).map(|p| p.display().to_string()).unwrap_or_else(|_| name.clone());
        Ok(Resolved { name, key, text })
    };
    let key = std::fs::canonicalize(path).map(|p| p.display().to_string()).unwrap_or_else(|_| path.to_string());
    assemble_inner(&source, key, &mut res)
}

/// Assemble with a custom `.include` resolver.
pub fn assemble_with(source: &str, resolver: Resolver) -> Result<Assembled, AsmError> {
    assemble_inner(source, String::new(), resolver)
}

fn assemble_inner(source: &str, key: String, resolver: Resolver) -> Result<Assembled, AsmError> {
    let mut p = Parser::new();
    p.parse_source(None, key, source, resolver)?;
    // code first, then data; the sort is stable so source order holds within each section
    let mut stmts = std::mem::take(&mut p.stmts);
    stmts.sort_by_key(|s| s.section);

    // Relaxation: every immediate starts at the smallest size and only ever grows,
    // so this reaches a fixed point.
    let mut sizes = vec![0u8; stmts.len()];
    let (addrs, labels, text_end) = loop {
        let (addrs, labels, text_end) = layout(&stmts, &sizes)?;
        let mut syms = p.consts.clone();
        syms.extend(labels.iter().map(|(k, v)| (k.clone(), *v)));
        let mut changed = false;
        for (i, st) in stmts.iter().enumerate() {
            if let Item::Instr { op, imm: Some(e), .. } = &st.item {
                let val = e.eval(&syms).map_err(|msg| st.err(msg))?;
                let needed = if op.form() == Form::J {
                    (0..4u8)
                        .find(|&sz| {
                            let end = addrs[i] + encoded_len(Form::J, sz);
                            fit_size(val.wrapping_sub(end as i64)) <= sz
                        })
                        .unwrap_or(3)
                } else {
                    fit_size(val)
                };
                if needed > sizes[i] {
                    sizes[i] = needed;
                    changed = true;
                }
            }
        }
        if !changed {
            break (addrs, labels, text_end);
        }
    };

    let mut syms = p.consts.clone();
    syms.extend(labels.iter().map(|(k, v)| (k.clone(), *v)));
    let mut image: Vec<u8> = Vec::new();
    let mut origin = None;
    for (i, st) in stmts.iter().enumerate() {
        let err = |msg: String| st.err(msg);
        let addr = addrs[i];
        if matches!(st.item, Item::Data(_) | Item::Space(..) | Item::Value { .. } | Item::Instr { .. }) {
            origin.get_or_insert(addr);
        }
        match &st.item {
            Item::Label(_) | Item::Org(_) | Item::Align(_) => {}
            Item::Data(d) => {
                pad_to(&mut image, addr);
                image.extend_from_slice(d);
            }
            Item::Space(n, fill) => {
                pad_to(&mut image, addr);
                image.resize(image.len() + *n as usize, *fill);
            }
            Item::Value { width, expr } => {
                let v = expr.eval(&syms).map_err(err)?;
                if !fits_width(v, *width) {
                    return Err(err(format!("value {v} does not fit in {width} byte(s)")));
                }
                pad_to(&mut image, addr);
                image.extend_from_slice(&v.to_le_bytes()[..*width]);
            }
            Item::Instr { op, rd, rs, imm } => {
                let form = op.form();
                let mut val = match imm {
                    Some(e) => e.eval(&syms).map_err(err)?,
                    None => 0,
                };
                if form == Form::J {
                    val = val.wrapping_sub((addr + encoded_len(form, sizes[i])) as i64);
                }
                if *op == Op::Trap && !(0..NUM_TRAPS as i64).contains(&val) {
                    return Err(err(format!("trap number must be 0..{}", NUM_TRAPS - 1)));
                }
                pad_to(&mut image, addr);
                encode_into(&mut image, *op, *rd, *rs, val, sizes[i]);
            }
        }
    }

    let symbols = labels.into_iter().map(|(k, v)| (k, v as u64)).collect();
    Ok(Assembled { image, symbols, text_end, origin: origin.unwrap_or(LOAD_ADDR) })
}
