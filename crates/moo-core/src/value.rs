//! MOO values: integers, objects, strings, errors, lists and floats.

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering as AO};
use std::sync::Arc;

pub type Obj = i64;

pub const NOTHING: Obj = -1;
pub const AMBIGUOUS: Obj = -2;
pub const FAILED_MATCH: Obj = -3;
pub const SYSTEM: Obj = 0;

/// The longest string or list that a program can build. LambdaMOO had no limit
/// and stopped the server when memory ran out.
pub const MAX_STR: usize = 64 << 20;
pub const MAX_LIST: usize = 16 << 20;

/// When set, integers wrap at 32 bits as they did in LambdaMOO 1.8.
static INT32: AtomicBool = AtomicBool::new(false);

pub fn set_int32(on: bool) {
    INT32.store(on, AO::Relaxed);
}
pub fn int32() -> bool {
    INT32.load(AO::Relaxed)
}
#[inline]
pub fn wrap(n: i64) -> i64 {
    if INT32.load(AO::Relaxed) {
        n as i32 as i64
    } else {
        n
    }
}
pub fn min_int() -> i64 {
    if int32() { i32::MIN as i64 } else { i64::MIN }
}
pub fn max_int() -> i64 {
    if int32() { i32::MAX as i64 } else { i64::MAX }
}

macro_rules! errors {
    ($($id:ident $msg:expr),* $(,)?) => {
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(u8)]
        pub enum ErrCode { $($id),* }
        impl ErrCode {
            pub const ALL: &'static [ErrCode] = &[$(ErrCode::$id),*];
            pub fn name(self) -> &'static str { match self { $(ErrCode::$id => stringify!($id)),* } }
            pub fn message(self) -> &'static str { match self { $(ErrCode::$id => $msg),* } }
        }
    };
}
errors! {
    E_NONE "No error", E_TYPE "Type mismatch", E_DIV "Division by zero",
    E_PERM "Permission denied", E_PROPNF "Property not found",
    E_VERBNF "Verb not found", E_VARNF "Variable not found",
    E_INVIND "Invalid indirection", E_RECMOVE "Recursive move",
    E_MAXREC "Too many verb calls", E_RANGE "Range error",
    E_ARGS "Incorrect number of arguments", E_NACC "Move refused by destination",
    E_INVARG "Invalid argument", E_QUOTA "Resource limit exceeded",
    E_FLOAT "Floating-point arithmetic error",
}
impl ErrCode {
    pub fn from_num(n: i64) -> Option<ErrCode> {
        usize::try_from(n).ok().and_then(|n| Self::ALL.get(n).copied())
    }
}

struct StrInner {
    /// Case-insensitive hash. Zero means that it is not computed yet.
    hash: AtomicU32,
    /// Length in characters. If it equals the byte length, the string is ASCII.
    nchars: usize,
    s: Box<str>,
}

/// An immutable, reference-counted string that is indexed by character.
#[derive(Clone)]
pub struct MStr(Arc<StrInner>);

impl MStr {
    pub fn new(s: impl Into<Box<str>>) -> MStr {
        let s = s.into();
        let nchars = if s.is_ascii() { s.len() } else { s.chars().count() };
        MStr(Arc::new(StrInner { hash: AtomicU32::new(0), nchars, s }))
    }
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0.s
    }
    /// Length in characters.
    #[inline]
    pub fn len(&self) -> usize {
        self.0.nchars
    }
    pub fn is_empty(&self) -> bool {
        self.0.nchars == 0
    }
    #[inline]
    pub fn is_ascii(&self) -> bool {
        self.0.nchars == self.0.s.len()
    }
    pub fn ptr_eq(&self, o: &MStr) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
    pub fn hash_ci(&self) -> u32 {
        let h = self.0.hash.load(AO::Relaxed);
        if h != 0 {
            return h;
        }
        let h = hash_ci(&self.0.s);
        self.0.hash.store(h, AO::Relaxed);
        h
    }
    pub fn eq_ci(&self, o: &MStr) -> bool {
        self.ptr_eq(o) || self.as_str().eq_ignore_ascii_case(o.as_str())
    }
    /// Convert a 0-based character offset into a byte offset.
    pub fn byte_at(&self, ch: usize) -> usize {
        if self.is_ascii() {
            ch.min(self.0.s.len())
        } else {
            self.0.s.char_indices().nth(ch).map_or(self.0.s.len(), |(i, _)| i)
        }
    }
    /// Convert a byte offset into a 0-based character offset.
    pub fn char_at_byte(&self, b: usize) -> usize {
        if self.is_ascii() { b } else { self.0.s[..b].chars().count() }
    }
    /// The characters in the 1-based inclusive range. The caller checks the range.
    pub fn substr(&self, from: usize, to: usize) -> MStr {
        if from > to {
            return MStr::new("");
        }
        if from == 1 && to == self.len() {
            return self.clone();
        }
        MStr::new(&self.0.s[self.byte_at(from - 1)..self.byte_at(to)])
    }
}
impl From<&str> for MStr {
    fn from(s: &str) -> Self {
        MStr::new(s)
    }
}
impl From<String> for MStr {
    fn from(s: String) -> Self {
        MStr::new(s)
    }
}
impl std::ops::Deref for MStr {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl std::fmt::Debug for MStr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_str().fmt(f)
    }
}

pub fn hash_ci(s: &str) -> u32 {
    let mut h = 0x811c_9dc5u32;
    for b in s.bytes() {
        h = (h ^ b.to_ascii_lowercase() as u32).wrapping_mul(0x0100_0193);
    }
    h | 1
}

/// ASCII case-insensitive order, the same as the server's own `mystrcasecmp`.
pub fn cmp_ci(a: &str, b: &str) -> Ordering {
    let a = a.bytes().map(|c| c.to_ascii_lowercase());
    a.cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

pub type List = Arc<Vec<Var>>;

#[derive(Clone, Debug)]
pub enum Var {
    Int(i64),
    Obj(Obj),
    Str(MStr),
    Err(ErrCode),
    List(List),
    /// The value of a property that inherits from the parent.
    Clear,
    /// An unassigned variable.
    None,
    /// A stack marker for an exception handler. The number is the arm count.
    Catch(i64),
    /// A stack marker for a `finally` clause. The number is a byte offset.
    Finally(i64),
    Float(f64),
}

pub const T_INT: i64 = 0;
pub const T_OBJ: i64 = 1;
pub const T_STR: i64 = 2;
pub const T_ERR: i64 = 3;
pub const T_LIST: i64 = 4;
pub const T_FLOAT: i64 = 9;

impl Default for Var {
    fn default() -> Self {
        Var::Int(0)
    }
}

impl Var {
    pub fn str(s: impl Into<Box<str>>) -> Var {
        Var::Str(MStr::new(s))
    }
    pub fn list(v: Vec<Var>) -> Var {
        Var::List(Arc::new(v))
    }
    pub fn empty_list() -> Var {
        Var::list(Vec::new())
    }
    pub fn bool(b: bool) -> Var {
        Var::Int(b as i64)
    }
    pub fn type_code(&self) -> i64 {
        match self {
            Var::Int(_) => T_INT,
            Var::Obj(_) => T_OBJ,
            Var::Str(_) => T_STR,
            Var::Err(_) => T_ERR,
            Var::List(_) => T_LIST,
            Var::Clear => 5,
            Var::None => 6,
            Var::Catch(_) => 7,
            Var::Finally(_) => 8,
            Var::Float(_) => T_FLOAT,
        }
    }
    #[inline]
    pub fn is_true(&self) -> bool {
        match self {
            Var::Int(n) => *n != 0,
            Var::Float(f) => *f != 0.0,
            Var::Str(s) => !s.is_empty(),
            Var::List(l) => !l.is_empty(),
            _ => false,
        }
    }
    pub fn equal(&self, o: &Var, case: bool) -> bool {
        match (self, o) {
            (Var::Int(a), Var::Int(b)) | (Var::Obj(a), Var::Obj(b)) => a == b,
            (Var::Float(a), Var::Float(b)) => a == b,
            (Var::Err(a), Var::Err(b)) => a == b,
            (Var::Str(a), Var::Str(b)) => {
                if case { a.as_str() == b.as_str() } else { a.eq_ci(b) }
            }
            (Var::List(a), Var::List(b)) => {
                Arc::ptr_eq(a, b)
                    || (a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.equal(y, case)))
            }
            _ => false,
        }
    }
    /// The size in bytes that `value_bytes()` reports.
    pub fn bytes(&self) -> usize {
        16 + match self {
            Var::Str(s) => s.as_str().len() + 1,
            Var::Float(_) => 8,
            Var::List(l) => 16 + l.iter().map(Var::bytes).sum::<usize>(),
            _ => 0,
        }
    }
    /// Append the text that `tostr()` gives for this value.
    pub fn write_str(&self, out: &mut String) {
        match self {
            Var::Str(s) => out.push_str(s),
            Var::Err(e) => out.push_str(e.message()),
            Var::List(_) => out.push_str("{list}"),
            v => {
                v.write_literal(out);
            }
        }
    }
    /// Append the literal form. Returns false if the result passes `MAX_STR`.
    pub fn write_literal(&self, out: &mut String) -> bool {
        if out.len() > MAX_STR {
            return false;
        }
        match self {
            Var::Int(n) => write!(out, "{n}").unwrap(),
            Var::Obj(n) => write!(out, "#{n}").unwrap(),
            Var::Err(e) => out.push_str(e.name()),
            Var::Float(f) => out.push_str(&fmt_float(*f)),
            Var::Str(s) => {
                out.push('"');
                for c in s.chars() {
                    if c == '"' || c == '\\' {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push('"');
            }
            Var::List(l) => {
                out.push('{');
                for (i, v) in l.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    if !v.write_literal(out) {
                        return false;
                    }
                }
                out.push('}');
            }
            _ => out.push_str(">>Unknown value<<"),
        }
        true
    }
    pub fn literal(&self) -> String {
        let mut s = String::new();
        self.write_literal(&mut s);
        s
    }
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        self.write_str(&mut s);
        s
    }
}

/// 1-based position of `v` in `l`, or 0.
pub fn is_member(v: &Var, l: &[Var], case: bool) -> usize {
    l.iter().position(|x| v.equal(x, case)).map_or(0, |i| i + 1)
}

/// Format like C's `%.{prec}g`.
pub fn fmt_g(d: f64, prec: usize) -> String {
    if d == 0.0 {
        return if d.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    if !d.is_finite() {
        return format!("{d}");
    }
    let sci = format!("{:.*e}", prec - 1, d);
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let trim = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if exp < -4 || exp >= prec as i32 {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}e{}{:02}", trim(mant), sign, exp.abs())
    } else {
        trim(&format!("{:.*}", (prec as i32 - 1 - exp) as usize, d))
    }
}

/// The literal form of a float: `%.15g`, with `.0` if it looks like an integer.
pub fn fmt_float(d: f64) -> String {
    let mut s = fmt_g(d, 15);
    if !s.contains(['.', 'e', 'n', 'i']) {
        s.push_str(".0");
    }
    s
}

/// Parse the longest numeric prefix as C's `strtod` does. Returns bytes used.
pub fn strtod(s: &str) -> (f64, usize) {
    let b = s.as_bytes();
    let start = b.iter().take_while(|c| c.is_ascii_whitespace()).count();
    let mut i = start;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let digits = |mut i: usize| {
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        i
    };
    let a = digits(i);
    let mut n = a - i;
    i = a;
    if i < b.len() && b[i] == b'.' {
        let e = digits(i + 1);
        n += e - i - 1;
        if n > 0 {
            i = e;
        }
    }
    if n == 0 {
        return (0.0, 0);
    }
    if i < b.len() && (b[i] | 32) == b'e' {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let e = digits(j);
        if e > j {
            i = e;
        }
    }
    (s[start..i].parse().unwrap_or(0.0), i)
}

/// Parse the longest integer prefix as C's `strtol` does. Returns bytes used.
pub fn strtol(s: &str) -> (i64, usize) {
    let b = s.as_bytes();
    let mut i = b.iter().take_while(|c| c.is_ascii_whitespace()).count();
    let neg = i < b.len() && b[i] == b'-';
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let st = i;
    let mut n: i64 = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        let d = (b[i] - b'0') as i64;
        n = n.saturating_mul(10);
        n = if neg { n.saturating_sub(d) } else { n.saturating_add(d) };
        i += 1;
    }
    if i == st { (0, 0) } else { (n, i) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn floats() {
        for (d, s) in [
            (1.0, "1.0"), (1e10, "10000000000.0"), (0.1, "0.1"), (1.5e100, "1.5e+100"),
            (2.5e20, "2.5e+20"), (1.0 / 3.0, "0.333333333333333"), (1e-5, "1e-05"),
            (-0.0001, "-0.0001"), (123456789012345678.0, "1.23456789012346e+17"),
        ] {
            assert_eq!(fmt_float(d), s);
        }
        assert_eq!(fmt_g(0.1, 19), "0.1000000000000000056");
    }
    #[test]
    fn strings_index_by_character() {
        let s = MStr::from("naïve");
        assert_eq!(s.len(), 5);
        assert_eq!(s.substr(3, 3).as_str(), "ï");
        assert_eq!(s.substr(4, 5).as_str(), "ve");
    }
}
