//! Verbs and `eval()`.

use std::sync::Arc;

use super::*;
use crate::db::*;
use crate::parser::*;
use crate::program::{Program, MAIN};
use crate::vm::{new_env, Activation};

pub fn verbs(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    let x = c.w.db.get(o).ok_or(E_INVARG)?;
    if !c.w.db.object_allows(o, c.progr, FLAG_READ) {
        return Err(E_PERM);
    }
    ret(Var::list(x.verbs.iter().map(|v| Var::Str(v.names.clone())).collect()))
}

/// Check a verb description: owner, permissions and names.
fn verb_spec(db: &Db, v: &[Var]) -> Result<(Obj, u32, MStr), ErrCode> {
    let [Var::Obj(owner), Var::Str(perms), Var::Str(names)] = v else { return Err(E_TYPE) };
    if !db.valid(*owner) {
        return Err(E_INVARG);
    }
    let mut f = 0;
    for ch in perms.chars() {
        f |= match ch {
            'r' | 'R' => VF_READ,
            'w' | 'W' => VF_WRITE,
            'x' | 'X' => VF_EXEC,
            'd' | 'D' => VF_DEBUG,
            _ => return Err(E_INVARG),
        };
    }
    let names = names.trim_start_matches(' ');
    if names.is_empty() {
        return Err(E_INVARG);
    }
    Ok((*owner, f, names.into()))
}
fn arg_spec(s: &str) -> Result<u32, ErrCode> {
    ["none", "any", "this"]
        .iter()
        .position(|x| x.eq_ignore_ascii_case(s))
        .map(|i| i as u32)
        .ok_or(E_INVARG)
}
fn args_spec(v: &[Var]) -> Result<(u32, i64, u32), ErrCode> {
    let [Var::Str(d), Var::Str(p), Var::Str(i)] = v else { return Err(E_TYPE) };
    let d = arg_spec(d)?;
    let p = if p.eq_ignore_ascii_case("none") {
        PREP_NONE
    } else if p.eq_ignore_ascii_case("any") {
        PREP_ANY
    } else {
        match_prep(p).ok_or(E_INVARG)?
    };
    Ok((d, p, arg_spec(i)?))
}

impl World {
    /// Find a verb by name, or by its 1-based position.
    pub fn described_verb(&self, o: Obj, desc: &Var) -> Option<VerbRef> {
        match desc {
            Var::Int(n) => {
                let i = usize::try_from(*n).ok()?.checked_sub(1)?;
                (i < self.db.obj(o).verbs.len()).then_some((o, i))
            }
            Var::Str(s) => {
                let numbers = self.flag_option("support_numeric_verbname_strings");
                self.db.find_defined(o, s, numbers)
            }
            _ => None,
        }
    }
}

fn check_desc(c: &Call) -> Result<(), ErrCode> {
    match &c.args()[1] {
        Var::Str(_) => {}
        Var::Int(n) if *n > 0 => {}
        Var::Int(_) => return Err(E_INVARG),
        _ => return Err(E_TYPE),
    }
    if c.w.db.valid(c.obj(0)) { Ok(()) } else { Err(E_INVARG) }
}
fn find(c: &Call, perm: u32) -> Result<VerbRef, ErrCode> {
    let r = c.w.described_verb(c.obj(0), &c.args()[1]).ok_or(E_VERBNF)?;
    if c.w.db.verb_allows(r, c.progr, perm) { Ok(r) } else { Err(E_PERM) }
}

pub fn add_verb(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    let (owner, flags, names) = verb_spec(&c.w.db, &c.list(1))?;
    let (d, p, i) = args_spec(&c.list(2))?;
    if !c.w.db.valid(o) {
        return Err(E_INVARG);
    }
    if !c.w.db.object_allows(o, c.progr, FLAG_WRITE) || (c.progr != owner && !c.wizard()) {
        return Err(E_PERM);
    }
    c.w.db.clear_verb_cache();
    let mut v = Verb { names, owner, perms: flags, prep: p, program: None };
    v.set_args(d, p, i);
    c.w.db.obj_mut(o).verbs.push(v);
    done()
}
pub fn delete_verb(c: &mut Call) -> BfResult {
    check_desc(c)?;
    let o = c.obj(0);
    if !c.w.db.object_allows(o, c.progr, FLAG_WRITE) {
        return Err(E_PERM);
    }
    let r = c.w.described_verb(o, &c.args()[1]).ok_or(E_VERBNF)?;
    c.w.db.clear_verb_cache();
    c.w.db.obj_mut(o).verbs.remove(r.1);
    done()
}
pub fn verb_info(c: &mut Call) -> BfResult {
    check_desc(c)?;
    let v = c.w.db.verb(find(c, VF_READ)?);
    let mut s = String::new();
    for (f, ch) in [(VF_READ, 'r'), (VF_WRITE, 'w'), (VF_EXEC, 'x'), (VF_DEBUG, 'd')] {
        if v.flags() & f != 0 {
            s.push(ch);
        }
    }
    ret(Var::list(vec![Var::Obj(v.owner), Var::str(s), Var::Str(v.names.clone())]))
}
pub fn set_verb_info(c: &mut Call) -> BfResult {
    check_desc(c)?;
    let (owner, flags, names) = verb_spec(&c.w.db, &c.list(2))?;
    let r = find(c, VF_WRITE)?;
    if !c.wizard() && c.w.db.verb(r).owner != owner {
        return Err(E_PERM);
    }
    let v = c.w.db.verb_mut(r);
    v.owner = owner;
    v.set_flags(flags);
    v.names = names;
    done()
}
pub fn verb_args(c: &mut Call) -> BfResult {
    check_desc(c)?;
    let v = c.w.db.verb(find(c, VF_READ)?);
    let spec = |n: u32| Var::str(["none", "any", "this"].get(n as usize).copied().unwrap_or("none"));
    ret(Var::list(vec![spec(v.dobj()), Var::str(prep_name(v.prep)), spec(v.iobj())]))
}
pub fn set_verb_args(c: &mut Call) -> BfResult {
    check_desc(c)?;
    let (d, p, i) = args_spec(&c.list(2))?;
    let r = find(c, VF_WRITE)?;
    c.w.db.verb_mut(r).set_args(d, p, i);
    done()
}
fn str_list(v: Vec<String>) -> Var {
    Var::list(v.into_iter().map(Var::str).collect())
}
pub fn verb_code(c: &mut Call) -> BfResult {
    check_desc(c)?;
    let (parens, indent) = (c.truth(2), c.n() < 4 || c.truth(3));
    let v = c.w.db.verb(find(c, VF_READ)?);
    ret(str_list(v.program.as_ref().map_or(vec![], |p| p.unparse(parens, indent))))
}

/// Join lines of code, or fail if an element is not a string.
fn source(lines: &[Var]) -> Result<String, ErrCode> {
    let mut s = String::new();
    for l in lines {
        let Var::Str(l) = l else { return Err(E_TYPE) };
        s.push_str(l);
        s.push('\n');
        if s.len() > MAX_STR {
            return Err(E_QUOTA);
        }
    }
    Ok(s)
}
pub fn set_verb_code(c: &mut Call) -> BfResult {
    let src = source(&c.list(2))?;
    check_desc(c)?;
    let r = c.w.described_verb(c.obj(0), &c.args()[1]).ok_or(E_VERBNF)?;
    if !c.w.db.is_programmer(c.progr) || !c.w.db.verb_allows(r, c.progr, VF_WRITE) {
        return Err(E_PERM);
    }
    match Program::compile(&src) {
        Ok(p) => {
            c.w.db.verb_mut(r).program = Some(Arc::new(p));
            ret(Var::empty_list())
        }
        Err(e) => ret(str_list(e)),
    }
}
pub fn eval(c: &mut Call) -> BfResult {
    if c.pc != 1 {
        return ret(Var::list(vec![Var::Int(1), std::mem::take(&mut c.arg)]));
    }
    if !c.w.db.is_programmer(c.progr) {
        return Err(E_PERM);
    }
    let prog = match Program::compile(&source(c.args())?) {
        Ok(p) => p,
        Err(e) => return ret(Var::list(vec![Var::Int(0), str_list(e)])),
    };
    if c.vm.stack.len() >= c.vm.max_stack {
        return Err(E_MAXREC);
    }
    let a = eval_activation(prog, c.vm.top().player, c.vm.top().this, c.progr, "Input to EVAL");
    c.vm.stack.push(a);
    Ok(Package::Call(2, BiData::None))
}

/// An activation for code that does not belong to a verb.
pub fn eval_activation(
    prog: Program,
    player: Obj,
    caller: Obj,
    progr: Obj,
    name: &str,
) -> Activation {
    let mut env = new_env(&prog);
    env[SLOT_PLAYER] = Var::Obj(player);
    env[SLOT_CALLER] = Var::Obj(caller);
    for s in [SLOT_THIS, SLOT_DOBJ, SLOT_IOBJ] {
        env[s] = Var::Obj(NOTHING);
    }
    for s in [SLOT_DOBJSTR, SLOT_IOBJSTR, SLOT_ARGSTR, SLOT_PREPSTR, SLOT_VERB] {
        env[s] = Var::str("");
    }
    env[SLOT_ARGS] = Var::empty_list();
    Activation {
        prog: Arc::new(prog),
        env,
        stack: vec![],
        pc: 0,
        error_pc: 0,
        temp: Var::None,
        this: NOTHING,
        player,
        progr,
        vloc: NOTHING,
        verb: "".into(),
        verbname: name.into(),
        debug: true,
        bi: None,
    }
}

pub fn disassemble(c: &mut Call) -> BfResult {
    check_desc(c)?;
    let v = c.w.db.verb(find(c, VF_READ)?);
    let p = v.program.clone().unwrap_or_else(|| c.w.null_program.clone());
    let mut out = vec![format!("Language version number: {}", p.version)];
    for i in MAIN..p.forks.len() as i32 {
        out.push(if i < 0 { "Main code vector:".into() } else { format!("Forked code vector {i}:") });
        let bc = p.vector(i);
        for (op, (off, line)) in bc.ops.iter().zip(bc.offsets.iter().zip(&bc.lines)) {
            out.push(format!("{off:4}  line {line:<4} {op:?}"));
        }
    }
    out.push("Literals:".into());
    out.extend(p.literals.iter().enumerate().map(|(i, l)| format!("{i:4}  {}", l.literal())));
    ret(str_list(out))
}
pub fn verb_cache_stats(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    let mut v: Vec<Var> = c.w.db.cache_stats.iter().map(|n| Var::Int(*n)).collect();
    // The original also returned a histogram of hash chain lengths.
    v.push(Var::list(vec![Var::Int(0); 17]));
    ret(Var::list(v))
}
pub fn log_cache_stats(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    let [hit, neg, miss, gen] = c.w.db.cache_stats;
    c.w.log(&format!(
        "Verb cache: {hit} hits, {neg} negative hits, {miss} misses, {gen} generations"
    ));
    done()
}
