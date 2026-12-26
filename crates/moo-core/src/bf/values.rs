//! Numbers, strings and lists.

use super::*;
use crate::regex::{Outcome as Rx, Pattern};
use crate::vm::list_push;
use md5::{Digest, Md5};

// ---- Lists ----

pub fn length(c: &mut Call) -> BfResult {
    match c.get(0) {
        Some(Var::List(l)) => int(l.len() as i64),
        Some(Var::Str(s)) => int(s.len() as i64),
        _ => Err(E_TYPE),
    }
}
/// Take the first argument out of the list, so that a unique list is not copied.
fn take_list(c: &mut Call) -> (List, Vec<Var>) {
    let mut args = match std::mem::take(&mut c.arg) {
        Var::List(l) => std::sync::Arc::try_unwrap(l).unwrap_or_else(|l| (*l).clone()),
        _ => vec![],
    };
    let rest = args.split_off(1);
    match args.pop() {
        Some(Var::List(l)) => (l, rest),
        _ => (Default::default(), rest),
    }
}
fn insert(l: List, v: Var, at: i64) -> BfResult {
    let at = at.clamp(1, l.len() as i64 + 1) as usize - 1;
    if at == l.len() {
        return ret(list_push(l, v)?);
    }
    if l.len() >= MAX_LIST {
        return Err(E_QUOTA);
    }
    let mut n = (*l).clone();
    n.insert(at, v);
    ret(Var::list(n))
}
pub fn setadd(c: &mut Call) -> BfResult {
    let (l, mut r) = take_list(c);
    let v = r.pop().unwrap();
    if is_member(&v, &l, false) != 0 {
        return ret(Var::List(l));
    }
    ret(list_push(l, v)?)
}
pub fn setremove(c: &mut Call) -> BfResult {
    let l = c.list(0);
    match is_member(&c.args()[1], &l, false) {
        0 => ret(Var::List(l)),
        i => remove_at(&l, i),
    }
}
fn remove_at(l: &List, i: usize) -> BfResult {
    let mut n = (**l).clone();
    n.remove(i - 1);
    ret(Var::list(n))
}
pub fn listappend(c: &mut Call) -> BfResult {
    let (l, r) = take_list(c);
    let at = match r.get(1) {
        Some(Var::Int(n)) => n.saturating_add(1),
        _ => i64::MAX,
    };
    insert(l, r[0].clone(), at)
}
pub fn listinsert(c: &mut Call) -> BfResult {
    let (l, r) = take_list(c);
    let at = if let Some(Var::Int(n)) = r.get(1) { *n } else { 1 };
    insert(l, r[0].clone(), at)
}
fn check_index(i: i64, n: usize) -> Result<usize, ErrCode> {
    if i < 1 || i > n as i64 { Err(E_RANGE) } else { Ok(i as usize) }
}
pub fn listdelete(c: &mut Call) -> BfResult {
    let l = c.list(0);
    remove_at(&l, check_index(c.int(1), l.len())?)
}
pub fn listset(c: &mut Call) -> BfResult {
    let l = c.list(0);
    let i = check_index(c.int(2), l.len())?;
    let mut n = (*l).clone();
    n[i - 1] = c.args()[1].clone();
    ret(Var::list(n))
}
pub fn equal(c: &mut Call) -> BfResult {
    ret(Var::bool(c.args()[0].equal(&c.args()[1], true)))
}
pub fn is_member_fn(c: &mut Call) -> BfResult {
    int(is_member(&c.args()[0], &c.list(1), true) as i64)
}

// ---- Strings ----

pub fn tostr(c: &mut Call) -> BfResult {
    let mut s = String::new();
    for a in c.args() {
        a.write_str(&mut s);
        if s.len() > MAX_STR {
            return Err(E_QUOTA);
        }
    }
    ret(Var::str(s))
}
fn literal(v: &Var) -> Result<String, ErrCode> {
    let mut s = String::new();
    if v.write_literal(&mut s) { Ok(s) } else { Err(E_QUOTA) }
}
pub fn toliteral(c: &mut Call) -> BfResult {
    ret(Var::str(literal(&c.args()[0])?))
}

fn hex(b: &[u8]) -> Var {
    Var::str(b.iter().map(|x| format!("{x:02X}")).collect::<String>())
}
pub fn value_bytes(c: &mut Call) -> BfResult {
    int(c.args()[0].bytes() as i64)
}
pub fn value_hash(c: &mut Call) -> BfResult {
    ret(hex(&Md5::digest(literal(&c.args()[0])?)))
}
pub fn string_hash(c: &mut Call) -> BfResult {
    ret(hex(&Md5::digest(c.str(0).as_bytes())))
}
pub fn binary_hash(c: &mut Call) -> BfResult {
    ret(hex(&Md5::digest(from_binary(&c.str(0)).ok_or(E_INVARG)?)))
}

/// Decode a binary string, in which `~XX` is a byte in hexadecimal.
pub fn from_binary(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut it = s.bytes();
    while let Some(b) = it.next() {
        if b != b'~' {
            out.push(b);
            continue;
        }
        let h = (it.next()? as char).to_digit(16)?;
        let l = (it.next()? as char).to_digit(16)?;
        out.push((h * 16 + l) as u8);
    }
    Some(out)
}
pub fn to_binary(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len());
    for &c in b {
        if c != b'~' && (c.is_ascii_graphic() || c == b' ') {
            s.push(c as char);
        } else {
            s.push_str(&format!("~{c:02X}"));
        }
    }
    s
}
pub fn decode_binary(c: &mut Call) -> BfResult {
    let bytes = from_binary(&c.str(0)).ok_or(E_INVARG)?;
    if c.truth(1) {
        return ret(Var::list(bytes.iter().map(|b| Var::Int(*b as i64)).collect()));
    }
    let mut out = vec![];
    let mut s = String::new();
    for b in bytes {
        if b.is_ascii_graphic() || b == b' ' || b == b'\t' {
            s.push(b as char);
        } else {
            if !s.is_empty() {
                out.push(Var::str(std::mem::take(&mut s)));
            }
            out.push(Var::Int(b as i64));
        }
    }
    if !s.is_empty() {
        out.push(Var::str(s));
    }
    ret(Var::list(out))
}
pub fn encode_binary(c: &mut Call) -> BfResult {
    fn add(v: &Var, out: &mut Vec<u8>) -> Result<(), ErrCode> {
        match v {
            Var::Int(n) => out.push(u8::try_from(*n).map_err(|_| E_INVARG)?),
            Var::Str(s) => out.extend(s.bytes()),
            Var::List(l) => l.iter().try_for_each(|x| add(x, out))?,
            _ => return Err(E_INVARG),
        }
        if out.len() > MAX_STR { Err(E_QUOTA) } else { Ok(()) }
    }
    let mut out = vec![];
    add(&c.arg, &mut out)?;
    ret(Var::str(to_binary(&out)))
}

fn do_match(c: &mut Call, reverse: bool) -> BfResult {
    let subject = c.str(0);
    let pat = c.str(1);
    let case = c.truth(2);
    let cache = &mut c.w.patterns;
    let at = match cache.iter().position(|(p, k, _)| *k == case && p.as_str() == pat.as_str()) {
        Some(i) => i,
        None => {
            let p = Pattern::new(&pat, case).ok_or(E_INVARG)?;
            cache.truncate(63);
            cache.push((pat, case, p));
            cache.len() - 1
        }
    };
    cache[..=at].rotate_right(1);
    let chars: Vec<char> = subject.chars().collect();
    match cache[0].2.search(&chars, reverse) {
        Rx::NoMatch => ret(Var::empty_list()),
        Rx::TooComplex => Err(E_QUOTA),
        Rx::Match(r) => {
            let pair = |(a, b): (i64, i64)| Var::list(vec![Var::Int(a), Var::Int(b)]);
            ret(Var::list(vec![
                Var::Int(r[0].0),
                Var::Int(r[0].1),
                Var::list(r[1..].iter().map(|x| pair(*x)).collect()),
                Var::Str(subject),
            ]))
        }
    }
}
pub fn match_fn(c: &mut Call) -> BfResult {
    do_match(c, false)
}
pub fn rmatch(c: &mut Call) -> BfResult {
    do_match(c, true)
}
pub fn substitute(c: &mut Call) -> BfResult {
    let subs = c.list(1);
    let [Var::Int(a), Var::Int(b), Var::List(groups), Var::Str(subject)] = &subs[..] else {
        return Err(E_INVARG);
    };
    let max = subject.len() as i64;
    let pair = |a: i64, b: i64| {
        let ok = (a == 0 && b == -1) || (a > 0 && b >= a - 1 && b <= max);
        if ok { Ok((a, b)) } else { Err(E_INVARG) }
    };
    let mut ranges = vec![pair(*a, *b)?];
    for g in groups.iter() {
        let Var::List(g) = g else { return Err(E_INVARG) };
        let [Var::Int(a), Var::Int(b)] = g[..] else { return Err(E_INVARG) };
        ranges.push(pair(a, b)?);
    }
    if ranges.len() != 10 {
        return Err(E_INVARG);
    }
    let mut out = String::new();
    let template = c.str(0);
    let mut it = template.chars();
    while let Some(ch) = it.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match it.next() {
            Some('%') => out.push('%'),
            Some(d @ '0'..='9') => {
                let (a, b) = ranges[d as usize - '0' as usize];
                if a > 0 {
                    out.push_str(&subject.substr(a as usize, b as usize));
                }
            }
            _ => return Err(E_INVARG),
        }
        if out.len() > MAX_STR {
            return Err(E_QUOTA);
        }
    }
    ret(Var::str(out))
}

pub fn crypt(c: &mut Call) -> BfResult {
    let text = c.str(0);
    let salt = c.str(1);
    // A salt that starts with "$2" is a whole bcrypt hash. LambdaCore passes
    // the stored password as the salt, so its checks work with both kinds.
    if salt.starts_with("$2") {
        let Ok(h) = salt.parse::<bcrypt::HashParts>() else { return Err(E_INVARG) };
        let Some(raw) = bcrypt_salt(&salt) else { return Err(E_INVARG) };
        if h.get_cost() > 12 {
            return Err(E_INVARG);
        }
        let v = match &salt[..3] {
            "$2a" => bcrypt::Version::TwoA,
            "$2y" => bcrypt::Version::TwoY,
            "$2x" => bcrypt::Version::TwoX,
            _ => bcrypt::Version::TwoB,
        };
        let r = bcrypt::hash_with_salt(text.as_bytes(), h.get_cost(), raw).map_err(|_| E_INVARG)?;
        return ret(Var::str(r.format_for_version(v)));
    }
    if c.n() == 1 && !c.w.opts.classic_crypt {
        let r = bcrypt::hash(text.as_bytes(), 10).map_err(|_| E_INVARG)?;
        return ret(Var::str(r));
    }
    const SET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789./";
    let salt: String = if salt.len() < 2 {
        (0..2).map(|_| SET[c.w.random(64) as usize] as char).collect()
    } else {
        salt.chars().take(2).collect()
    };
    #[allow(deprecated)]
    let r = pwhash::unix_crypt::hash_with(salt.as_str(), text.as_bytes()).map_err(|_| E_INVARG)?;
    ret(Var::str(r))
}
/// Decode the 16-byte salt of a bcrypt hash string.
fn bcrypt_salt(h: &str) -> Option<[u8; 16]> {
    const A: &[u8] = b"./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let s = h.as_bytes().get(7..29)?;
    let (mut acc, mut bits, mut out) = (0u32, 0, vec![]);
    for c in s {
        acc = (acc << 6) | A.iter().position(|a| a == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out.try_into().ok()
}

fn find(s: &[u8], what: &[u8], case: bool, reverse: bool) -> Option<usize> {
    let last = s.len().checked_sub(what.len())?;
    let hit = |i: &usize| {
        let x = &s[*i..*i + what.len()];
        if case { x == what } else { x.eq_ignore_ascii_case(what) }
    };
    if reverse { (0..=last).rev().find(hit) } else { (0..=last).find(hit) }
}
fn do_index(c: &mut Call, reverse: bool) -> BfResult {
    let (s, what) = (c.str(0), c.str(1));
    let r = find(s.as_bytes(), what.as_bytes(), c.truth(2), reverse);
    // An empty pattern can match inside a character. Round down.
    int(r.map_or(0, |mut b| {
        while !s.is_char_boundary(b) {
            b -= 1;
        }
        s.char_at_byte(b) as i64 + 1
    }))
}
pub fn index(c: &mut Call) -> BfResult {
    do_index(c, false)
}
pub fn rindex(c: &mut Call) -> BfResult {
    do_index(c, true)
}
pub fn strcmp(c: &mut Call) -> BfResult {
    int(c.str(0).as_bytes().cmp(c.str(1).as_bytes()) as i64)
}
pub fn strsub(c: &mut Call) -> BfResult {
    let (s, what, with) = (c.str(0), c.str(1), c.str(2));
    if what.is_empty() {
        return Err(E_INVARG);
    }
    let case = c.truth(3);
    let mut out = String::new();
    let mut rest: &str = &s;
    while let Some(i) = find(rest.as_bytes(), what.as_bytes(), case, false) {
        out.push_str(&rest[..i]);
        out.push_str(&with);
        rest = &rest[i + what.as_str().len()..];
        if out.len() > MAX_STR {
            return Err(E_QUOTA);
        }
    }
    out.push_str(rest);
    ret(Var::str(out))
}
/// `chr(27)` gives the escape character for ANSI sequences. A line break
/// cannot be in a string, because the database format uses one per line.
pub fn chr(c: &mut Call) -> BfResult {
    let ch = u32::try_from(c.int(0)).ok().and_then(char::from_u32).ok_or(E_INVARG)?;
    if ch.is_control() && ch != '\t' && ch != '\x1b' && ch != '\x07' {
        return Err(E_INVARG);
    }
    ret(Var::str(ch.to_string()))
}
pub fn ord(c: &mut Call) -> BfResult {
    int(c.str(0).chars().next().ok_or(E_INVARG)? as i64)
}

// ---- Numbers ----

fn parse_int(s: &str, floating: bool) -> i64 {
    let (mut n, mut used) = strtol(s);
    if floating && (used == 0 || matches!(s.as_bytes().get(used), Some(b'.' | b'e' | b'E'))) {
        let (d, u) = strtod(s);
        n = d as i64;
        used = u;
    }
    if used == 0 || s[used..].bytes().any(|c| c != b' ') { 0 } else { wrap(n) }
}
pub fn to_integer(v: &Var, from_num: bool) -> Result<i64, ErrCode> {
    Ok(match v {
        Var::Int(n) | Var::Obj(n) => *n,
        Var::Str(s) if from_num => parse_int(s, true),
        Var::Str(s) => {
            let t = s.trim_start_matches(' ');
            parse_int(t.strip_prefix('#').unwrap_or(t), false)
        }
        Var::Err(e) => *e as i64,
        Var::Float(f) => {
            if *f < min_int() as f64 || *f > max_int() as f64 {
                return Err(E_FLOAT);
            }
            *f as i64
        }
        _ => return Err(E_TYPE),
    })
}
pub fn toint(c: &mut Call) -> BfResult {
    int(to_integer(&c.args()[0], true)?)
}
pub fn tofloat(c: &mut Call) -> BfResult {
    let f = match &c.args()[0] {
        Var::Int(n) | Var::Obj(n) => *n as f64,
        Var::Err(e) => *e as u8 as f64,
        Var::Float(f) => *f,
        Var::Str(s) => {
            let (d, used) = strtod(s);
            if used == 0 || !d.is_finite() || s[used..].bytes().any(|c| c != b' ') {
                return Err(E_INVARG);
            }
            d
        }
        _ => return Err(E_TYPE),
    };
    ret(Var::Float(f))
}
fn extreme(c: &mut Call, want: std::cmp::Ordering) -> BfResult {
    let mut best = c.args()[0].clone();
    for v in &c.args()[1..] {
        let o = match (v, &best) {
            (Var::Int(a), Var::Int(b)) => a.cmp(b),
            (Var::Float(a), Var::Float(b)) => a.total_cmp(b),
            _ => return Err(E_TYPE),
        };
        if o == want {
            best = v.clone();
        }
    }
    ret(best)
}
pub fn min(c: &mut Call) -> BfResult {
    extreme(c, std::cmp::Ordering::Less)
}
pub fn max(c: &mut Call) -> BfResult {
    extreme(c, std::cmp::Ordering::Greater)
}
pub fn abs(c: &mut Call) -> BfResult {
    match c.args()[0] {
        Var::Int(n) => int(wrap(n.wrapping_abs())),
        Var::Float(f) => ret(Var::Float(f.abs())),
        _ => Err(E_TYPE),
    }
}
pub fn random(c: &mut Call) -> BfResult {
    // With no argument, the range is that of the original server, because
    // programs use the result as an arbitrary 31-bit number.
    let max = if c.n() == 0 { i32::MAX as i64 } else { c.int(0) };
    if max <= 0 {
        return Err(E_INVARG);
    }
    int(c.w.random(max as u64) as i64 + 1)
}
pub fn time(_: &mut Call) -> BfResult {
    int(crate::world::now())
}
pub fn ctime(c: &mut Call) -> BfResult {
    let t = if c.n() == 0 { crate::world::now() } else { c.int(0) };
    ret(Var::str(format_time(t).ok_or(E_INVARG)?))
}
/// Local time in the form "Wed Dec 31 16:00:00 1969 PST".
pub fn format_time(t: i64) -> Option<String> {
    let mut buf = [0u8; 80];
    // SAFETY: `tm` is filled in by localtime_r before it is read, and strftime
    // writes at most `buf.len()` bytes and returns the count.
    let n = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let t = t as libc::time_t;
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        libc::strftime(
            buf.as_mut_ptr().cast(),
            buf.len(),
            c"%a %b %d %H:%M:%S %Y %Z".as_ptr(),
            &tm,
        )
    };
    if buf[8] == b'0' {
        buf[8] = b' ';
    }
    Some(String::from_utf8_lossy(&buf[..n]).into_owned())
}
pub fn floatstr(c: &mut Call) -> BfResult {
    let d = c.float(0);
    let prec = c.int(1).min(19);
    if prec < 0 {
        return Err(E_INVARG);
    }
    let prec = prec as usize;
    if !c.truth(2) {
        return ret(Var::str(format!("{d:.prec$}")));
    }
    let s = format!("{d:.prec$e}");
    let (m, e) = s.split_once('e').unwrap();
    let e: i32 = e.parse().unwrap();
    ret(Var::str(format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())))
}

fn math(d: f64, domain_ok: bool) -> BfResult {
    if !domain_ok {
        Err(E_INVARG)
    } else if !d.is_finite() {
        Err(E_FLOAT)
    } else {
        ret(Var::Float(d))
    }
}
macro_rules! math_fns {
    ($($name:ident |$x:ident| $ok:expr;)*) => {
        $(pub fn $name(c: &mut Call) -> BfResult {
            let $x = c.float(0);
            math(f64::$name($x), $ok)
        })*
    };
}
math_fns! {
    sqrt |x| x >= 0.0;
    sin |_x| true;
    cos |_x| true;
    tan |_x| true;
    asin |x| x.abs() <= 1.0;
    acos |x| x.abs() <= 1.0;
    sinh |_x| true;
    cosh |_x| true;
    tanh |_x| true;
    exp |_x| true;
    log10 |x| x >= 0.0;
    ceil |_x| true;
    floor |_x| true;
    trunc |_x| true;
}
pub fn log(c: &mut Call) -> BfResult {
    let x = c.float(0);
    math(x.ln(), x >= 0.0)
}
pub fn atan(c: &mut Call) -> BfResult {
    let x = c.float(0);
    math(if c.n() == 2 { x.atan2(c.float(1)) } else { x.atan() }, true)
}
