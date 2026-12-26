//! Lexer and parser for the MOO language.
//!
//! The grammar and the operator precedence are those of LambdaMOO's `parser.y`.
//! Variable slots are assigned in the same order as the original parser,
//! because the slot number changes the size of the bytecode, and saved tasks
//! refer to byte offsets in that bytecode.

use crate::ast::*;
use crate::bf;
use crate::value::*;

/// Database format versions, which are also language versions.
pub const V_PREHISTORY: u32 = 0;
pub const V_EXCEPTIONS: u32 = 1;
pub const V_BREAKCONT: u32 = 2;
pub const V_FLOAT: u32 = 3;
pub const V_CURRENT: u32 = 4;

pub const SLOT_PLAYER: usize = 5;
pub const SLOT_THIS: usize = 6;
pub const SLOT_CALLER: usize = 7;
pub const SLOT_VERB: usize = 8;
pub const SLOT_ARGS: usize = 9;
pub const SLOT_ARGSTR: usize = 10;
pub const SLOT_DOBJ: usize = 11;
pub const SLOT_DOBJSTR: usize = 12;
pub const SLOT_PREPSTR: usize = 13;
pub const SLOT_IOBJ: usize = 14;
pub const SLOT_IOBJSTR: usize = 15;
pub const SLOT_INT: usize = 16;
pub const SLOT_FLOAT: usize = 17;

const BUILTIN_NAMES: [&str; 18] = [
    "NUM", "OBJ", "STR", "LIST", "ERR", "player", "this", "caller", "verb", "args", "argstr",
    "dobj", "dobjstr", "prepstr", "iobj", "iobjstr", "INT", "FLOAT",
];

pub fn first_user_slot(version: u32) -> usize {
    if version >= V_FLOAT { 18 } else { 16 }
}

const MAX_DEPTH: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kw {
    If, Else, ElseIf, EndIf, For, In, EndFor, Return, Fork, EndFork, While, EndWhile,
    Try, EndTry, Except, Finally, Any, Break, Continue,
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Eof,
    Int(i64),
    Obj(i64),
    Float(f64),
    Str(String),
    Id(String),
    Err(ErrCode),
    Kw(Kw),
    /// A single character.
    C(char),
    Eq, Ne, Le, Ge, And, Or,
    /// `..`
    To,
    /// `=>`
    Arrow,
}

fn keyword(s: &str) -> Option<(Tok, u32)> {
    use Kw::*;
    if s.len() > 10 {
        return None;
    }
    let l = s.to_ascii_lowercase();
    let (k, v) = match l.as_str() {
        "if" => (If, 0), "else" => (Else, 0), "elseif" => (ElseIf, 0), "endif" => (EndIf, 0),
        "for" => (For, 0), "in" => (In, 0), "endfor" => (EndFor, 0), "return" => (Return, 0),
        "fork" => (Fork, 0), "endfork" => (EndFork, 0),
        "while" => (While, 0), "endwhile" => (EndWhile, 0),
        "try" => (Try, V_EXCEPTIONS), "endtry" => (EndTry, V_EXCEPTIONS),
        "except" => (Except, V_EXCEPTIONS), "finally" => (Finally, V_EXCEPTIONS),
        "any" => (Any, V_EXCEPTIONS),
        "break" => (Break, V_BREAKCONT), "continue" => (Continue, V_BREAKCONT),
        _ => {
            let e = ErrCode::ALL.iter().find(|e| e.name().eq_ignore_ascii_case(s))?;
            return Some((Tok::Err(*e), if *e == ErrCode::E_FLOAT { V_FLOAT } else { 0 }));
        }
    };
    Some((Tok::Kw(k), v))
}

pub fn is_keyword(s: &str) -> bool {
    keyword(s).is_some()
}

/// The result of a successful parse.
pub struct Parsed {
    pub body: Vec<Stmt>,
    pub names: Vec<MStr>,
    pub warnings: Vec<String>,
}

/// Marks a syntax error. The message is already in the error list.
struct Stop;
type P<T> = Result<T, Stop>;

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
    line: usize,
    version: u32,
    peeked: Option<Tok>,
    errors: Vec<String>,
    warnings: Vec<String>,
    /// Database loads accept unknown builtins; interactive compiles do not.
    lenient: bool,
    rename: bool,
    names: Vec<MStr>,
    dollars_ok: u32,
    loops: Vec<Loop>,
    depth: usize,
}

enum Loop {
    Named(String),
    Anon,
    Barrier,
}

// Binding powers, from the %left and %right lines in parser.y.
const P_ASSIGN: u8 = 1;
const P_COND: u8 = 2;
const P_OR: u8 = 3;
const P_CMP: u8 = 4;
const P_ADD: u8 = 5;
const P_MUL: u8 = 6;
const P_EXP: u8 = 7;
const P_UNARY: u8 = 8;

pub fn parse(src: &str, version: u32, lenient: bool) -> Result<Parsed, Vec<String>> {
    let mut p = Parser {
        src: src.as_bytes(),
        pos: 0,
        line: 1,
        version,
        peeked: None,
        errors: vec![],
        warnings: vec![],
        lenient,
        rename: false,
        names: BUILTIN_NAMES[..first_user_slot(version)].iter().map(|s| MStr::from(*s)).collect(),
        dollars_ok: 0,
        loops: vec![],
        depth: 0,
    };
    let body = match p.statements() {
        Ok(b) => {
            if p.peek() != &Tok::Eof {
                p.error("syntax error");
            }
            b
        }
        Err(Stop) => vec![],
    };
    if !p.errors.is_empty() {
        return Err(p.errors);
    }
    if p.rename {
        // Old code used a newer keyword as an identifier. Rename the variable.
        for i in first_user_slot(version)..p.names.len() {
            if is_keyword(&p.names[i]) {
                let mut n = p.names[i].to_string();
                loop {
                    n.push('_');
                    if !p.names.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
                        break;
                    }
                }
                p.names[i] = n.into();
            }
        }
    }
    Ok(Parsed { body, names: p.names, warnings: p.warnings })
}

impl Parser<'_> {
    fn error(&mut self, msg: &str) {
        self.errors.push(format!("Line {}:  {}", self.line, msg));
    }
    fn warning(&mut self, msg: &str) {
        if self.lenient {
            self.warnings.push(format!("Line {}:  {}", self.line, msg));
        } else {
            self.error(msg);
        }
    }

    // ---- Lexer ----

    fn getc(&mut self) -> Option<u8> {
        let c = self.src.get(self.pos).copied();
        self.pos += 1;
        c
    }
    fn cur(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }
    fn follow(&mut self, c: u8, yes: Tok, no: Tok) -> Tok {
        if self.cur() == Some(c) {
            self.pos += 1;
            yes
        } else {
            no
        }
    }

    fn lex(&mut self) -> Tok {
        let c = loop {
            match self.getc() {
                None => return Tok::Eof,
                Some(b'\n') => self.line += 1,
                Some(b' ' | b'\t' | b'\r' | 11 | 12) => {}
                Some(b'/') if self.cur() == Some(b'*') => {
                    self.pos += 1;
                    loop {
                        match self.getc() {
                            None => {
                                self.error("End of program while in a comment");
                                return Tok::Eof;
                            }
                            Some(b'\n') => self.line += 1,
                            Some(b'*') if self.cur() == Some(b'/') => {
                                self.pos += 1;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                Some(c) => break c,
            }
        };
        match c {
            b'#' => {
                let neg = self.cur() == Some(b'-');
                if neg {
                    self.pos += 1;
                }
                if !self.cur().is_some_and(|c| c.is_ascii_digit()) {
                    self.error("Malformed object number");
                    return Tok::Eof;
                }
                let n = self.digits(0);
                Tok::Obj(if neg { wrap(n.wrapping_neg()) } else { n })
            }
            b'0'..=b'9' => self.number(c),
            b'.' => {
                if self.version >= V_FLOAT && self.cur().is_some_and(|c| c.is_ascii_digit()) {
                    return self.number(c);
                }
                self.follow(b'.', Tok::To, Tok::C('.'))
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let st = self.pos - 1;
                while self.cur().is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.src[st..self.pos]).unwrap().to_string();
                if let Some((t, v)) = keyword(&s) {
                    if v <= self.version {
                        return t;
                    }
                    if !self.rename {
                        self.warning(&format!("Renaming old use of new keyword: {s}"));
                    }
                    self.rename = true;
                }
                Tok::Id(s)
            }
            b'"' => {
                let mut buf = Vec::new();
                loop {
                    let mut c = self.getc();
                    if c == Some(b'"') {
                        break;
                    }
                    if c == Some(b'\\') {
                        c = self.getc();
                    }
                    match c {
                        None | Some(b'\n') => {
                            self.error("Missing quote");
                            if c.is_some() {
                                self.line += 1;
                            }
                            break;
                        }
                        Some(c) => buf.push(c),
                    }
                }
                Tok::Str(String::from_utf8_lossy(&buf).into_owned())
            }
            b'>' => self.follow(b'=', Tok::Ge, Tok::C('>')),
            b'<' => self.follow(b'=', Tok::Le, Tok::C('<')),
            b'=' => match self.cur() {
                Some(b'=') => {
                    self.pos += 1;
                    Tok::Eq
                }
                _ => self.follow(b'>', Tok::Arrow, Tok::C('=')),
            },
            b'!' => self.follow(b'=', Tok::Ne, Tok::C('!')),
            b'|' => self.follow(b'|', Tok::Or, Tok::C('|')),
            b'&' => self.follow(b'&', Tok::And, Tok::C('&')),
            c => Tok::C(if c < 128 { c as char } else { '\u{fffd}' }),
        }
    }
    fn digits(&mut self, mut n: i64) -> i64 {
        while let Some(c) = self.cur().filter(u8::is_ascii_digit) {
            n = wrap(n.wrapping_mul(10).wrapping_add((c - b'0') as i64));
            self.pos += 1;
        }
        n
    }
    fn number(&mut self, first: u8) -> Tok {
        let st = self.pos - 1;
        let mut float = first == b'.';
        let mut n = 0;
        if !float {
            self.pos -= 1;
            n = self.digits(0);
        }
        if self.version >= V_FLOAT {
            if !float && self.cur() == Some(b'.') && self.src.get(self.pos + 1) != Some(&b'.') {
                float = true;
                self.pos += 1;
            }
            if float {
                self.digits(0);
            }
            if matches!(self.cur(), Some(b'e' | b'E')) {
                float = true;
                self.pos += 1;
                if matches!(self.cur(), Some(b'+' | b'-')) {
                    self.pos += 1;
                }
                if !self.cur().is_some_and(|c| c.is_ascii_digit()) {
                    self.error("Malformed floating-point literal");
                    return Tok::Eof;
                }
                self.digits(0);
            }
        }
        if !float {
            return Tok::Int(n);
        }
        let s = std::str::from_utf8(&self.src[st..self.pos]).unwrap();
        let mut d: f64 = s.parse().unwrap_or(0.0);
        if !d.is_finite() {
            self.error("Floating-point literal out of range");
            d = 0.0;
        }
        Tok::Float(d)
    }

    // ---- Token helpers ----

    fn peek(&mut self) -> &Tok {
        if self.peeked.is_none() {
            self.peeked = Some(self.lex());
        }
        self.peeked.as_ref().unwrap()
    }
    fn next(&mut self) -> Tok {
        match self.peeked.take() {
            Some(t) => t,
            None => self.lex(),
        }
    }
    fn at(&mut self, t: &Tok) -> bool {
        self.peek() == t
    }
    fn eat(&mut self, t: &Tok) -> bool {
        let y = self.at(t);
        if y {
            self.peeked = None;
        }
        y
    }
    fn eat_c(&mut self, c: char) -> bool {
        self.eat(&Tok::C(c))
    }
    fn syntax<T>(&mut self) -> P<T> {
        self.error("syntax error");
        Err(Stop)
    }
    fn want(&mut self, t: Tok) -> P<()> {
        if self.eat(&t) { Ok(()) } else { self.syntax() }
    }
    fn want_c(&mut self, c: char) -> P<()> {
        self.want(Tok::C(c))
    }
    fn want_kw(&mut self, k: Kw) -> P<()> {
        self.want(Tok::Kw(k))
    }
    fn want_id(&mut self) -> P<String> {
        match self.next() {
            Tok::Id(s) => Ok(s),
            t => {
                self.peeked = Some(t);
                self.syntax()
            }
        }
    }
    fn opt_id(&mut self) -> Option<String> {
        if let Tok::Id(s) = self.peek() {
            let s = s.clone();
            self.peeked = None;
            return Some(s);
        }
        None
    }
    fn slot(&mut self, name: &str) -> usize {
        if let Some(i) = self.names.iter().position(|n| n.eq_ignore_ascii_case(name)) {
            return i;
        }
        self.names.push(name.into());
        self.names.len() - 1
    }

    // ---- Statements ----

    fn statements(&mut self) -> P<Vec<Stmt>> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.error("Program is nested too deeply");
            return Err(Stop);
        }
        let mut out = vec![];
        loop {
            match self.peek() {
                Tok::Eof
                | Tok::Kw(
                    Kw::Else | Kw::ElseIf | Kw::EndIf | Kw::EndFor | Kw::EndFork | Kw::EndWhile
                    | Kw::EndTry | Kw::Except | Kw::Finally,
                ) => break,
                _ => {
                    if let Some(s) = self.statement()? {
                        out.push(s);
                    }
                }
            }
        }
        self.depth -= 1;
        Ok(out)
    }

    fn paren_expr(&mut self) -> P<Expr> {
        self.want_c('(')?;
        let e = self.expr(P_ASSIGN)?;
        self.want_c(')')?;
        Ok(e)
    }

    fn loop_body(&mut self, l: Loop, end: Kw) -> P<Vec<Stmt>> {
        self.loops.push(l);
        let b = self.statements()?;
        self.want_kw(end)?;
        self.loops.pop();
        Ok(b)
    }

    fn check_loop(&mut self, name: Option<&str>, kind: &str) {
        let Some(name) = name else {
            if matches!(self.loops.last(), None | Some(Loop::Barrier)) {
                self.error(&format!("No enclosing loop for `{kind}' statement"));
            }
            return;
        };
        for l in self.loops.iter().rev() {
            match l {
                Loop::Barrier => break,
                Loop::Named(n) if n.eq_ignore_ascii_case(name) => return,
                _ => {}
            }
        }
        self.error(&format!("Invalid loop name in `{kind}' statement: {name}"));
    }

    fn statement(&mut self) -> P<Option<Stmt>> {
        let Tok::Kw(k) = *self.peek() else {
            if self.eat_c(';') {
                return Ok(None);
            }
            let e = self.expr(P_ASSIGN)?;
            self.want_c(';')?;
            return Ok(Some(Stmt::Expr(e)));
        };
        self.peeked = None;
        Ok(Some(match k {
            Kw::If => {
                let c = self.paren_expr()?;
                let mut arms = vec![(c, self.statements()?)];
                while self.eat(&Tok::Kw(Kw::ElseIf)) {
                    let c = self.paren_expr()?;
                    arms.push((c, self.statements()?));
                }
                let otherwise =
                    if self.eat(&Tok::Kw(Kw::Else)) { self.statements()? } else { vec![] };
                self.want_kw(Kw::EndIf)?;
                Stmt::Cond { arms, otherwise }
            }
            Kw::For => {
                let name = self.want_id()?;
                self.want_kw(Kw::In)?;
                if self.eat_c('[') {
                    let from = self.expr(P_ASSIGN)?;
                    self.want(Tok::To)?;
                    let to = self.expr(P_ASSIGN)?;
                    self.want_c(']')?;
                    let body = self.loop_body(Loop::Named(name.clone()), Kw::EndFor)?;
                    Stmt::ForRange { id: self.slot(&name), from, to, body }
                } else {
                    let list = self.paren_expr()?;
                    let body = self.loop_body(Loop::Named(name.clone()), Kw::EndFor)?;
                    Stmt::ForList { id: self.slot(&name), list, body }
                }
            }
            Kw::While => {
                let name = self.opt_id();
                let cond = self.paren_expr()?;
                let l = name.clone().map_or(Loop::Anon, Loop::Named);
                let body = self.loop_body(l, Kw::EndWhile)?;
                Stmt::While { id: name.map(|n| self.slot(&n)), cond, body }
            }
            Kw::Fork => {
                let name = self.opt_id();
                let time = self.paren_expr()?;
                let body = self.loop_body(Loop::Barrier, Kw::EndFork)?;
                Stmt::Fork { id: name.map(|n| self.slot(&n)), time, body }
            }
            Kw::Break | Kw::Continue => {
                let name = self.opt_id();
                self.want_c(';')?;
                let brk = k == Kw::Break;
                self.check_loop(name.as_deref(), if brk { "break" } else { "continue" });
                let id = name.map(|n| self.slot(&n));
                if brk { Stmt::Break(id) } else { Stmt::Continue(id) }
            }
            Kw::Return => {
                if self.eat_c(';') {
                    return Ok(Some(Stmt::Return(None)));
                }
                let e = self.expr(P_ASSIGN)?;
                self.want_c(';')?;
                Stmt::Return(Some(e))
            }
            Kw::Try => {
                let body = self.statements()?;
                if self.eat(&Tok::Kw(Kw::Finally)) {
                    let handler = self.statements()?;
                    self.want_kw(Kw::EndTry)?;
                    return Ok(Some(Stmt::TryFinally { body, handler }));
                }
                let mut arms: Vec<ExceptArm> = vec![];
                self.want_kw(Kw::Except)?;
                loop {
                    if arms.last().is_some_and(|a| a.codes.is_none()) {
                        self.error("Unreachable EXCEPT clause");
                    } else if arms.len() >= 255 {
                        self.error("Too many EXCEPT clauses (max. 255)");
                    }
                    let name = self.opt_id();
                    self.want_c('(')?;
                    let codes = self.codes()?;
                    self.want_c(')')?;
                    let body = self.statements()?;
                    arms.push(ExceptArm { id: name.map(|n| self.slot(&n)), codes, body });
                    if !self.eat(&Tok::Kw(Kw::Except)) {
                        break;
                    }
                }
                self.want_kw(Kw::EndTry)?;
                Stmt::TryExcept { body, arms }
            }
            _ => {
                self.peeked = Some(Tok::Kw(k));
                return self.syntax();
            }
        }))
    }

    fn codes(&mut self) -> P<Option<Vec<Arg>>> {
        if self.eat(&Tok::Kw(Kw::Any)) {
            return Ok(None);
        }
        Ok(Some(self.args()?))
    }

    // ---- Expressions ----

    /// One or more arguments.
    fn args(&mut self) -> P<Vec<Arg>> {
        let mut out = vec![];
        loop {
            let splice = self.eat_c('@');
            out.push(Arg { splice, expr: self.expr(P_ASSIGN)? });
            if !self.eat_c(',') {
                return Ok(out);
            }
        }
    }
    /// Zero or more arguments, up to and including the closing parenthesis.
    fn call_args(&mut self) -> P<Vec<Arg>> {
        if self.eat_c(')') {
            return Ok(vec![]);
        }
        let a = self.args()?;
        self.want_c(')')?;
        Ok(a)
    }

    fn expr(&mut self, min: u8) -> P<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.error("Program is nested too deeply");
            return Err(Stop);
        }
        let mut lhs = self.unary()?;
        loop {
            let (op, prec) = match self.peek() {
                Tok::C('=') if min <= P_ASSIGN => {
                    self.peeked = None;
                    lhs = self.assign_target(lhs);
                    let rhs = self.expr(P_ASSIGN)?;
                    lhs = Expr::Assign(Box::new(lhs), Box::new(rhs));
                    continue;
                }
                Tok::C('?') if min <= P_COND => {
                    self.peeked = None;
                    let a = self.expr(P_ASSIGN)?;
                    self.want_c('|')?;
                    let b = self.expr(P_COND + 1)?;
                    lhs = Expr::Cond(Box::new(lhs), Box::new(a), Box::new(b));
                    if self.at(&Tok::C('?')) {
                        return self.syntax();
                    }
                    continue;
                }
                Tok::Or => (BinOp::Or, P_OR),
                Tok::And => (BinOp::And, P_OR),
                Tok::Eq => (BinOp::Eq, P_CMP),
                Tok::Ne => (BinOp::Ne, P_CMP),
                Tok::C('<') => (BinOp::Lt, P_CMP),
                Tok::Le => (BinOp::Le, P_CMP),
                Tok::C('>') => (BinOp::Gt, P_CMP),
                Tok::Ge => (BinOp::Ge, P_CMP),
                Tok::Kw(Kw::In) => (BinOp::In, P_CMP),
                Tok::C('+') => (BinOp::Add, P_ADD),
                Tok::C('-') => (BinOp::Sub, P_ADD),
                Tok::C('*') => (BinOp::Mul, P_MUL),
                Tok::C('/') => (BinOp::Div, P_MUL),
                Tok::C('%') => (BinOp::Mod, P_MUL),
                Tok::C('^') => (BinOp::Exp, P_EXP),
                _ => break,
            };
            if prec < min {
                break;
            }
            self.peeked = None;
            let rhs = self.expr(if op == BinOp::Exp { prec } else { prec + 1 })?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        self.depth -= 1;
        Ok(lhs)
    }

    /// Check the left side of `=`, and turn a list into a scattering target.
    fn assign_target(&mut self, e: Expr) -> Expr {
        if let Expr::List(args) = e {
            if args.is_empty() {
                self.error("Empty list in scattering assignment.");
                return Expr::Scatter(vec![]);
            }
            let sc = self.scatter_from_args(args);
            self.vet_scatter(&sc);
            return Expr::Scatter(sc);
        }
        let mut t = &e;
        if let Expr::Range(b, ..) = t {
            t = b;
        }
        while let Expr::Index(b, _) = t {
            t = b;
        }
        if !matches!(t, Expr::Id(_) | Expr::Prop(..)) {
            self.error("Illegal expression on left side of assignment.");
        }
        e
    }
    fn scatter_from_args(&mut self, args: Vec<Arg>) -> Vec<Scat> {
        let mut out = vec![];
        for a in args {
            let Expr::Id(id) = a.expr else {
                self.error("Scattering assignment targets must be simple variables.");
                return vec![];
            };
            let kind = if a.splice { ScatKind::Rest } else { ScatKind::Required };
            out.push(Scat { id, kind });
        }
        out
    }
    fn vet_scatter(&mut self, sc: &[Scat]) {
        for _ in 1..sc.iter().filter(|s| matches!(s.kind, ScatKind::Rest)).count() {
            self.error("More than one `@' target in scattering assignment.");
        }
        if sc.len() > 255 {
            self.error("Too many targets in scattering assignment.");
        }
    }

    fn unary(&mut self) -> P<Expr> {
        if self.eat_c('-') {
            return Ok(match self.expr(P_UNARY)? {
                Expr::Const(Var::Int(n)) => Expr::Const(Var::Int(wrap(n.wrapping_neg()))),
                Expr::Const(Var::Float(f)) => Expr::Const(Var::Float(-f)),
                e => Expr::Negate(Box::new(e)),
            });
        }
        if self.eat_c('!') {
            return Ok(Expr::Not(Box::new(self.expr(P_UNARY)?)));
        }
        let mut e = self.primary()?;
        loop {
            if self.eat_c('.') {
                let name = self.member_name()?;
                e = Expr::Prop(Box::new(e), Box::new(name));
            } else if self.eat_c(':') {
                let name = self.member_name()?;
                self.want_c('(')?;
                let args = self.call_args()?;
                e = Expr::Verb(Box::new(e), Box::new(name), args);
            } else if self.eat_c('[') {
                self.dollars_ok += 1;
                let from = self.expr(P_ASSIGN)?;
                if self.eat(&Tok::To) {
                    let to = self.expr(P_ASSIGN)?;
                    e = Expr::Range(Box::new(e), Box::new(from), Box::new(to));
                } else {
                    e = Expr::Index(Box::new(e), Box::new(from));
                }
                self.want_c(']')?;
                self.dollars_ok -= 1;
            } else {
                return Ok(e);
            }
        }
    }

    fn member_name(&mut self) -> P<Expr> {
        if self.eat_c('(') {
            let e = self.expr(P_ASSIGN)?;
            self.want_c(')')?;
            return Ok(e);
        }
        Ok(Expr::Const(Var::str(self.want_id()?)))
    }

    fn primary(&mut self) -> P<Expr> {
        let t = self.next();
        Ok(match t {
            Tok::Int(n) => Expr::Const(Var::Int(n)),
            Tok::Float(f) => Expr::Const(Var::Float(f)),
            Tok::Obj(o) => Expr::Const(Var::Obj(o)),
            Tok::Str(s) => Expr::Const(Var::str(s)),
            Tok::Err(e) => Expr::Const(Var::Err(e)),
            Tok::Id(name) => {
                if !self.eat_c('(') {
                    return Ok(Expr::Id(self.slot(&name)));
                }
                let mut args = self.call_args()?;
                match bf::lookup(&name) {
                    Some(f) => Expr::Call(f, args),
                    None => {
                        self.warning(&format!("Unknown built-in function: {name}"));
                        args.insert(0, Arg { splice: false, expr: Expr::Const(Var::str(name)) });
                        Expr::Call(bf::lookup("call_function").unwrap(), args)
                    }
                }
            }
            Tok::C('$') => {
                let Some(name) = self.opt_id() else {
                    if self.dollars_ok == 0 {
                        self.error("Illegal context for `$' expression.");
                    }
                    return Ok(Expr::Length);
                };
                let obj = Box::new(Expr::Const(Var::Obj(0)));
                let name = Box::new(Expr::Const(Var::str(name)));
                if self.eat_c('(') {
                    Expr::Verb(obj, name, self.call_args()?)
                } else {
                    Expr::Prop(obj, name)
                }
            }
            Tok::C('(') => {
                let e = self.expr(P_ASSIGN)?;
                self.want_c(')')?;
                // Parentheses around a list do not stop it from being a
                // scattering target, as in the original grammar.
                e
            }
            Tok::C('{') => return self.list_or_scatter(),
            Tok::C('`') => {
                let e = self.expr(P_ASSIGN)?;
                self.want_c('!')?;
                let codes = self.codes()?;
                let dflt = if self.eat(&Tok::Arrow) {
                    Some(Box::new(self.expr(P_ASSIGN)?))
                } else {
                    None
                };
                self.want_c('\'')?;
                Expr::Catch(Box::new(e), codes, dflt)
            }
            t => {
                self.peeked = Some(t);
                return self.syntax();
            }
        })
    }

    fn list_or_scatter(&mut self) -> P<Expr> {
        let mut args: Vec<Arg> = vec![];
        let mut scat: Option<Vec<Scat>> = None;
        if self.eat_c('}') {
            return Ok(Expr::List(args));
        }
        loop {
            if self.eat_c('?') {
                if scat.is_none() {
                    let a = std::mem::take(&mut args);
                    scat = Some(self.scatter_from_args(a));
                }
                let name = self.want_id()?;
                let dflt = if self.eat_c('=') { Some(self.expr(P_ASSIGN)?) } else { None };
                let id = self.slot(&name);
                scat.as_mut().unwrap().push(Scat { id, kind: ScatKind::Optional(dflt) });
            } else {
                let splice = self.eat_c('@');
                if scat.is_some() {
                    let name = self.want_id()?;
                    let id = self.slot(&name);
                    let kind = if splice { ScatKind::Rest } else { ScatKind::Required };
                    scat.as_mut().unwrap().push(Scat { id, kind });
                } else {
                    args.push(Arg { splice, expr: self.expr(P_ASSIGN)? });
                }
            }
            if !self.eat_c(',') {
                break;
            }
        }
        self.want_c('}')?;
        let Some(sc) = scat else {
            return Ok(Expr::List(args));
        };
        self.want_c('=')?;
        let rhs = self.expr(P_ASSIGN)?;
        self.vet_scatter(&sc);
        Ok(Expr::Assign(Box::new(Expr::Scatter(sc)), Box::new(rhs)))
    }
}
