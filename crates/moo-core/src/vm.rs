//! The virtual machine: activations, the instruction loop and error handling.

use std::sync::Arc;
use std::time::Instant;

use crate::bf::{self, BiData, Package};
use crate::db::*;
use crate::parser::*;
use crate::program::*;
use crate::value::ErrCode::*;
use crate::value::*;
use crate::world::World;

/// Why the stack is unwound. The database stores these numbers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    FallThru = 0,
    Raise = 1,
    Uncaught = 2,
    Return = 3,
    Abort = 4,
    Exit = 5,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Done,
    Aborted,
    Blocked,
}

/// The state of a builtin function that called a verb.
#[derive(Clone, Debug)]
pub struct BiFrame {
    pub func: usize,
    /// Zero marks a tail call: the verb's result is the function's result.
    pub pc: u8,
    pub data: BiData,
}

#[derive(Clone, Debug)]
pub struct Activation {
    pub prog: Arc<Program>,
    pub env: Vec<Var>,
    pub stack: Vec<Var>,
    pub pc: usize,
    pub error_pc: usize,
    pub temp: Var,
    pub this: Obj,
    pub player: Obj,
    pub progr: Obj,
    pub vloc: Obj,
    pub verb: MStr,
    pub verbname: MStr,
    pub debug: bool,
    pub bi: Option<BiFrame>,
}

/// The stack of one task.
#[derive(Clone, Debug)]
pub struct Vm {
    pub task_id: i64,
    pub stack: Vec<Activation>,
    pub max_stack: usize,
    /// The vector that the bottom activation runs.
    pub root_vector: i32,
}

impl Vm {
    pub fn new(task_id: i64, max_stack: usize) -> Vm {
        Vm { task_id, stack: vec![], max_stack, root_vector: MAIN }
    }
    pub fn top(&self) -> &Activation {
        self.stack.last().expect("activation")
    }
    pub fn progr(&self) -> Obj {
        self.top().progr
    }
    pub fn vector_of(&self, i: usize) -> i32 {
        if i == 0 { self.root_vector } else { MAIN }
    }
    fn line(&self, i: usize) -> i64 {
        self.stack[i].prog.line(self.vector_of(i), self.stack[i].error_pc)
    }
    pub fn top_line(&self) -> i64 {
        self.line(self.stack.len() - 1)
    }

    /// The value of `callers()`, `task_stack()` and the stack in a traceback.
    pub fn stack_list(&self, start: usize, include_top: bool, lines: bool) -> Var {
        let mut out = vec![];
        for i in (start..self.stack.len()).rev() {
            let a = &self.stack[i];
            if include_top || i + 1 != self.stack.len() {
                let mut v = vec![
                    Var::Obj(a.this),
                    Var::Str(a.verb.clone()),
                    Var::Obj(a.progr),
                    Var::Obj(a.vloc),
                    Var::Obj(a.player),
                ];
                if lines {
                    v.push(Var::Int(self.line(i)));
                }
                out.push(Var::list(v));
            }
            if let (true, Some(b)) = (i != start, self.bi_call(i)) {
                let mut v = vec![
                    Var::Obj(NOTHING),
                    Var::str(bf::TABLE[b.func].name),
                    Var::Obj(NOTHING),
                    Var::Obj(NOTHING),
                    Var::Obj(a.player),
                ];
                if lines {
                    v.push(Var::Int(b.pc as i64));
                }
                out.push(Var::list(v));
            }
        }
        Var::list(out)
    }
    fn bi_call(&self, i: usize) -> Option<&BiFrame> {
        self.stack[i].bi.as_ref().filter(|b| b.pc != 0)
    }

    pub fn backtrace(&self, msg: &str) -> Vec<String> {
        let mut out = vec![];
        for i in (0..self.stack.len()).rev() {
            let a = &self.stack[i];
            let top = i + 1 == self.stack.len();
            let mut s = format!(
                "{}#{}:{}",
                if top { "" } else { "... called from " },
                a.vloc,
                a.verbname.as_str()
            );
            if a.vloc != a.this {
                s += &format!(" (this == #{})", a.this);
            }
            s += &format!(", line {}", self.line(i));
            if top {
                s += &format!(":  {msg}");
            }
            out.push(s);
            if let (true, Some(b)) = (i > 0, self.bi_call(i)) {
                out.push(format!(
                    "... called from built-in function {}()",
                    bf::TABLE[b.func].name
                ));
            }
        }
        out.push("(End of traceback)".into());
        out
    }

    /// The topmost activation that has a handler for this error.
    fn handler_frame(&self, code: &Var) -> Option<usize> {
        for (fi, a) in self.stack.iter().enumerate().rev() {
            let mut i = a.stack.len();
            while i > 0 {
                i -= 1;
                if let Var::Catch(n) = a.stack[i] {
                    let base = i - 2 * n as usize;
                    if a.stack[base..i].iter().step_by(2).any(|c| catches(c, code)) {
                        return Some(fi);
                    }
                    i = base;
                }
            }
        }
        None
    }
}

fn catches(codes: &Var, code: &Var) -> bool {
    match codes {
        Var::List(l) => is_member(code, l, false) != 0,
        _ => true,
    }
}

/// Variables of a new activation, with the type constants set.
pub fn new_env(p: &Program) -> Vec<Var> {
    let mut env = vec![Var::None; p.names.len()];
    for (i, t) in [T_INT, T_OBJ, T_STR, T_LIST, T_ERR].into_iter().enumerate() {
        env[i] = Var::Int(t);
    }
    if p.version >= V_FLOAT {
        env[SLOT_INT] = Var::Int(T_INT);
        env[SLOT_FLOAT] = Var::Int(T_FLOAT);
    }
    env
}

/// Errors from arithmetic, or a value.
type R = Result<Var, ErrCode>;

fn float(d: f64) -> R {
    if d.is_finite() { Ok(Var::Float(d)) } else { Err(E_FLOAT) }
}
fn add(a: &Var, b: &Var) -> R {
    match (a, b) {
        (Var::Int(a), Var::Int(b)) => Ok(Var::Int(wrap(a.wrapping_add(*b)))),
        (Var::Float(a), Var::Float(b)) => float(a + b),
        (Var::Str(a), Var::Str(b)) => {
            let n = a.as_str().len() + b.as_str().len();
            if n > MAX_STR {
                return Err(E_QUOTA);
            }
            let mut s = String::with_capacity(n);
            s.push_str(a);
            s.push_str(b);
            Ok(Var::str(s))
        }
        _ => Err(E_TYPE),
    }
}
fn sub(a: &Var, b: &Var) -> R {
    match (a, b) {
        (Var::Int(a), Var::Int(b)) => Ok(Var::Int(wrap(a.wrapping_sub(*b)))),
        (Var::Float(a), Var::Float(b)) => float(a - b),
        _ => Err(E_TYPE),
    }
}
fn mul(a: &Var, b: &Var) -> R {
    match (a, b) {
        (Var::Int(a), Var::Int(b)) => Ok(Var::Int(wrap(a.wrapping_mul(*b)))),
        (Var::Float(a), Var::Float(b)) => float(a * b),
        _ => Err(E_TYPE),
    }
}
fn div(a: &Var, b: &Var) -> R {
    match (a, b) {
        (Var::Int(_), Var::Int(0)) => Err(E_DIV),
        (Var::Int(a), Var::Int(b)) => Ok(Var::Int(wrap(a.wrapping_div(*b)))),
        (Var::Float(_), Var::Float(0.0)) => Err(E_DIV),
        (Var::Float(a), Var::Float(b)) => float(a / b),
        _ => Err(E_TYPE),
    }
}
fn modulo(a: &Var, b: &Var) -> R {
    match (a, b) {
        (Var::Int(_), Var::Int(0)) => Err(E_DIV),
        (Var::Int(a), Var::Int(b)) => Ok(Var::Int(a.wrapping_rem(*b))),
        (Var::Float(_), Var::Float(0.0)) => Err(E_DIV),
        (Var::Float(a), Var::Float(b)) => float(a % b),
        _ => Err(E_TYPE),
    }
}
fn power(a: &Var, b: &Var) -> R {
    match (a, b) {
        (Var::Int(a), Var::Int(b)) if *b < 0 => match a {
            -1 => Ok(Var::Int(if b % 2 == 0 { 1 } else { -1 })),
            0 => Err(E_DIV),
            1 => Ok(Var::Int(1)),
            _ => Ok(Var::Int(0)),
        },
        (Var::Int(a), Var::Int(b)) => {
            let (mut a, mut b, mut r) = (*a, *b, 1i64);
            while b != 0 {
                if b & 1 != 0 {
                    r = wrap(r.wrapping_mul(a));
                }
                a = wrap(a.wrapping_mul(a));
                b >>= 1;
            }
            Ok(Var::Int(r))
        }
        (Var::Float(a), Var::Int(b)) => float(a.powf(*b as f64)),
        (Var::Float(a), Var::Float(b)) => float(a.powf(*b)),
        _ => Err(E_TYPE),
    }
}
fn compare(a: &Var, b: &Var) -> Result<std::cmp::Ordering, ErrCode> {
    use std::cmp::Ordering::Greater;
    Ok(match (a, b) {
        (Var::Int(a), Var::Int(b)) | (Var::Obj(a), Var::Obj(b)) => a.cmp(b),
        (Var::Float(a), Var::Float(b)) => a.partial_cmp(b).unwrap_or(Greater),
        (Var::Err(a), Var::Err(b)) => (*a as u8).cmp(&(*b as u8)),
        (Var::Str(a), Var::Str(b)) => cmp_ci(a, b),
        _ => return Err(E_TYPE),
    })
}

fn index(base: &Var, i: &Var) -> R {
    let Var::Int(i) = i else { return Err(E_TYPE) };
    let at = usize::try_from(*i).ok().and_then(|i| i.checked_sub(1));
    match base {
        Var::List(l) => at.and_then(|i| l.get(i)).cloned().ok_or(E_RANGE),
        Var::Str(s) => match at {
            Some(i) if i < s.len() => Ok(Var::Str(s.substr(i + 1, i + 1))),
            _ => Err(E_RANGE),
        },
        _ => Err(E_TYPE),
    }
}
fn range(base: &Var, from: &Var, to: &Var) -> R {
    let len = match base {
        Var::List(l) => l.len(),
        Var::Str(s) => s.len(),
        _ => return Err(E_TYPE),
    } as i64;
    let (Var::Int(f), Var::Int(t)) = (from, to) else { return Err(E_TYPE) };
    let (f, t) = (*f, *t);
    if f <= t && (f <= 0 || f > len || t <= 0 || t > len) {
        return Err(E_RANGE);
    }
    Ok(match base {
        Var::List(_) if f > t => Var::empty_list(),
        Var::List(l) => Var::list(l[f as usize - 1..t as usize].to_vec()),
        Var::Str(_) if f > t => Var::str(""),
        Var::Str(s) => Var::Str(s.substr(f as usize, t as usize)),
        _ => unreachable!(),
    })
}
fn index_set(base: Var, i: &Var, v: Var) -> R {
    let Var::Int(i) = i else { return Err(E_TYPE) };
    match base {
        Var::List(mut l) => {
            if *i < 1 || *i > l.len() as i64 {
                return Err(E_RANGE);
            }
            Arc::make_mut(&mut l)[*i as usize - 1] = v;
            Ok(Var::List(l))
        }
        Var::Str(s) => {
            let Var::Str(v) = v else { return Err(E_TYPE) };
            if *i < 1 || *i > s.len() as i64 {
                return Err(E_RANGE);
            }
            if v.len() != 1 {
                return Err(E_INVARG);
            }
            let i = *i as usize;
            let (a, b) = (s.byte_at(i - 1), s.byte_at(i));
            Ok(Var::str([&s[..a], &v[..], &s[b..]].concat()))
        }
        _ => Err(E_TYPE),
    }
}
fn range_set(base: &Var, from: &Var, to: &Var, v: &Var) -> R {
    let (Var::Int(f), Var::Int(t)) = (from, to) else { return Err(E_TYPE) };
    let len = match (base, v) {
        (Var::List(l), Var::List(_)) => l.len(),
        (Var::Str(s), Var::Str(_)) => s.len(),
        _ => return Err(E_TYPE),
    };
    if *f > len as i64 + 1 || *t < 0 {
        return Err(E_RANGE);
    }
    let left = (*f - 1).max(0) as usize;
    let right = (*t).min(len as i64) as usize;
    match (base, v) {
        (Var::List(l), Var::List(v)) => {
            if left + v.len() + l.len() - right > MAX_LIST {
                return Err(E_QUOTA);
            }
            Ok(Var::list([&l[..left], &v[..], &l[right..]].concat()))
        }
        (Var::Str(s), Var::Str(v)) => {
            let (a, b) = (s.byte_at(left), s.byte_at(right));
            if a + v.as_str().len() + s.as_str().len() - b > MAX_STR {
                return Err(E_QUOTA);
            }
            Ok(Var::str([&s[..a], &v[..], &s[b..]].concat()))
        }
        _ => unreachable!(),
    }
}

/// Append one value without a copy when nothing else refers to the list.
pub fn list_push(mut l: List, v: Var) -> R {
    if l.len() >= MAX_LIST {
        return Err(E_QUOTA);
    }
    if let Some(x) = Arc::get_mut(&mut l) {
        x.push(v);
        return Ok(Var::List(l));
    }
    let mut n = Vec::with_capacity(l.len() + 1);
    n.extend_from_slice(&l);
    n.push(v);
    Ok(Var::list(n))
}

impl World {
    /// Push an activation for a verb call. On an error, the stack is unchanged.
    pub fn call_verb(
        &mut self,
        vm: &mut Vm,
        this: Obj,
        name: &MStr,
        args: Var,
        pass: bool,
    ) -> Result<(), ErrCode> {
        let at = if pass {
            let v = vm.top().vloc;
            self.db.get(v).ok_or(E_INVIND)?.parent
        } else {
            this
        };
        if !self.db.valid(at) {
            return Err(E_INVIND);
        }
        let r = self.db.find_callable(at, name).ok_or(E_VERBNF)?;
        if vm.stack.len() >= vm.max_stack {
            return Err(E_MAXREC);
        }
        let v = self.db.verb(r);
        let prog = v.program.clone().unwrap_or_else(|| self.null_program.clone());
        let c = vm.top();
        let mut env = new_env(&prog);
        env[SLOT_THIS] = Var::Obj(this);
        env[SLOT_CALLER] = Var::Obj(c.this);
        for s in [SLOT_ARGSTR, SLOT_DOBJ, SLOT_DOBJSTR, SLOT_PREPSTR, SLOT_IOBJ, SLOT_IOBJSTR] {
            env[s] = c.env[s].clone();
        }
        // Only wizardly code can change `player` for the verbs that it calls.
        let player = match c.env[SLOT_PLAYER] {
            Var::Obj(p) if self.db.is_wizard(c.progr) => p,
            _ => c.player,
        };
        env[SLOT_PLAYER] = Var::Obj(player);
        env[SLOT_VERB] = Var::Str(name.clone());
        env[SLOT_ARGS] = args;
        let a = Activation {
            prog,
            env,
            stack: Vec::new(),
            pc: 0,
            error_pc: 0,
            temp: Var::None,
            this,
            player,
            progr: v.owner,
            vloc: r.0,
            verb: name.clone(),
            verbname: v.names.clone(),
            debug: v.flags() & VF_DEBUG != 0,
            bi: None,
        };
        vm.stack.push(a);
        Ok(())
    }

    /// Raise an error. Returns true if the task must stop.
    fn raise(&mut self, vm: &mut Vm, code: Var, msg: MStr, value: Var) -> bool {
        let frame = vm.handler_frame(&code);
        let mut v = vec![
            code,
            Var::Str(msg.clone()),
            value,
            vm.stack_list(frame.unwrap_or(0), true, true),
        ];
        if frame.is_some() {
            return self.unwind(vm, Why::Raise, Var::list(v)).is_some();
        }
        v.push(trace_var(vm.backtrace(&msg)));
        self.handler = Some(("handle_uncaught_error", Var::list(v)));
        self.unwind(vm, Why::Uncaught, Var::Int(0)).is_some()
    }

    fn abort_task(&mut self, vm: &mut Vm, ticks: bool) {
        let kind = if ticks { "ticks" } else { "seconds" };
        let trace = vm.backtrace(&format!("Task ran out of {kind}"));
        let v = vec![Var::str(kind), vm.stack_list(0, true, true), trace_var(trace)];
        self.handler = Some(("handle_task_timeout", Var::list(v)));
        self.unwind(vm, Why::Abort, Var::Int(0));
    }

    /// Unwind to a handler or to a caller. Returns the outcome if the whole
    /// stack is gone; `self.result` then has the value.
    fn unwind(&mut self, vm: &mut Vm, why: Why, value: Var) -> Option<Outcome> {
        let item = |i: usize| match &value {
            Var::List(l) => l[i].clone(),
            _ => Var::Int(0),
        };
        let as_int = |v: Var| if let Var::Int(n) = v { n } else { 0 };
        let code = if why == Why::Raise { item(0) } else { Var::Int(0) };
        loop {
            let vector = vm.vector_of(vm.stack.len() - 1);
            let a = vm.stack.last_mut().expect("activation");
            let jump = |a: &Activation, off: i64| {
                a.prog.vector(vector).index_of(off as usize).expect("handler offset")
            };
            let goal = if why == Why::Exit { as_int(item(0)) as usize } else { 0 };
            while a.stack.len() > goal {
                match a.stack.pop().unwrap() {
                    Var::Finally(off) if why != Why::Abort => {
                        a.pc = jump(a, off);
                        a.stack.push(Var::Int(why as i64));
                        a.stack.push(value);
                        return None;
                    }
                    Var::Catch(n) if why == Why::Raise => {
                        let base = a.stack.len() - 2 * n as usize;
                        let arms = a.stack.split_off(base);
                        if let Some(h) = arms.chunks(2).find(|c| catches(&c[0], &code)) {
                            a.pc = jump(a, as_int(h[1].clone()));
                            a.stack.push(value);
                            return None;
                        }
                    }
                    _ => {}
                }
            }
            if why == Why::Exit {
                a.pc = jump(a, as_int(item(1)));
                return None;
            }
            let bi = a.bi.take().filter(|b| b.pc != 0);
            vm.stack.pop();
            if vm.stack.is_empty() {
                if why == Why::Return {
                    self.result = value;
                    return Some(Outcome::Done);
                }
                return Some(Outcome::Aborted);
            }
            match bi {
                Some(b) if why == Why::Return => {
                    let progr = vm.progr();
                    let p = bf::call(self, vm, b.func, value, b.pc, b.data, progr);
                    return self.after_builtin(vm, b.func, p);
                }
                Some(mut b) => {
                    // The function sees zero as the result of each call that it
                    // makes from here on, and its errors are discarded.
                    loop {
                        let progr = vm.progr();
                        let p = bf::call(self, vm, b.func, Var::Int(0), b.pc, b.data, progr);
                        match p {
                            Package::Call(pc, data) => {
                                vm.stack.pop();
                                if pc == 0 {
                                    break;
                                }
                                b.pc = pc;
                                b.data = data;
                            }
                            _ => break,
                        }
                    }
                }
                None if why == Why::Return => {
                    vm.stack.last_mut().unwrap().stack.push(value);
                    return None;
                }
                None => {}
            }
        }
    }

    /// Act on the result of a builtin. Returns an outcome if the task stops.
    fn after_builtin(&mut self, vm: &mut Vm, func: usize, p: Package) -> Option<Outcome> {
        match p {
            Package::Return(v) => vm.stack.last_mut().unwrap().stack.push(v),
            Package::Raise(code, msg, value) => {
                let a = vm.stack.last_mut().unwrap();
                if !a.debug {
                    a.stack.push(code);
                } else if self.raise(vm, code, msg, value) {
                    return Some(Outcome::Aborted);
                }
            }
            Package::Call(pc, data) => {
                vm.stack.last_mut().unwrap().bi = Some(BiFrame { func, pc, data });
            }
            Package::Suspend(s) => match self.suspend_task(vm, s) {
                Ok(()) => return Some(Outcome::Blocked),
                Err(e) => {
                    return self.after_builtin(vm, func, Package::error(e));
                }
            },
        }
        None
    }

    /// Run a task until it finishes, suspends or stops on an error.
    /// `raise` is an error to raise at the point where the task suspended.
    pub fn run(&mut self, vm: &mut Vm, raise: Option<ErrCode>) -> Outcome {
        let mut pending = raise;
        // Counts ticks between looks at the clock.
        let mut clock = 0u32;
        'frame: loop {
            let depth = vm.stack.len() - 1;
            let vector = vm.vector_of(depth);
            let prog = vm.stack[depth].prog.clone();
            let bc = prog.vector(vector);
            let f = &mut vm.stack[depth];
            let mut pc = f.pc;

            macro_rules! pop {
                () => {
                    f.stack.pop().expect("value on the stack")
                };
            }

            'step: loop {
                let at = pc;
                // The value of this block is an error to raise.
                let err: ErrCode = 'op: {
                    if let Some(e) = pending.take() {
                        break 'op e;
                    }
                    let op = &bc.ops[pc];
                    pc += 1;
                    let (tick, check) = op.ticks();
                    if tick {
                        self.ticks -= 1;
                        if check {
                            clock += 1;
                            if self.ticks <= 0 {
                                f.pc = pc;
                                f.error_pc = at;
                                self.abort_task(vm, true);
                                return Outcome::Aborted;
                            }
                            if clock & 0xff == 0 && Instant::now() >= self.deadline {
                                f.pc = pc;
                                f.error_pc = at;
                                self.abort_task(vm, false);
                                return Outcome::Aborted;
                            }
                        }
                    }
                    // Push a result, or break out with the error.
                    macro_rules! give {
                        ($r:expr) => {
                            match $r {
                                Ok(v) => {
                                    f.stack.push(v);
                                    continue 'step;
                                }
                                Err(e) => break 'op e,
                            }
                        };
                    }
                    macro_rules! binary {
                        ($fun:expr) => {{
                            let b = pop!();
                            let a = pop!();
                            give!($fun(&a, &b))
                        }};
                    }
                    macro_rules! comparison {
                        ($m:ident) => {
                            binary!(|a, b| compare(a, b).map(|o| Var::bool(o.$m())))
                        };
                    }
                    match op {
                        Op::Push(i) => match &f.env[*i as usize] {
                            Var::None => break 'op E_VARNF,
                            v => {
                                let v = v.clone();
                                f.stack.push(v);
                            }
                        },
                        Op::Put(i) => {
                            // Move the value when the next instruction drops it.
                            f.env[*i as usize] = if matches!(bc.ops[pc], Op::Pop) {
                                pc += 1;
                                pop!()
                            } else {
                                f.stack.last().unwrap().clone()
                            };
                        }
                        Op::Imm(i) => {
                            // A string statement is a comment. Skip it.
                            if matches!(bc.ops[pc], Op::Pop) {
                                pc += 1;
                            } else {
                                f.stack.push(prog.literals[*i as usize].clone());
                            }
                        }
                        Op::Num(n) => f.stack.push(Var::Int(*n as i64)),
                        Op::Pop => {
                            pop!();
                        }
                        Op::Jump(l) => pc = *l as usize,
                        Op::If(l) | Op::While(l) | Op::Eif(l) | Op::IfQues(l) => {
                            if !pop!().is_true() {
                                pc = *l as usize;
                            }
                        }
                        Op::WhileId(i, l) => {
                            let v = pop!();
                            let t = v.is_true();
                            f.env[*i as usize] = v;
                            if !t {
                                pc = *l as usize;
                            }
                        }
                        Op::And(l) | Op::Or(l) => {
                            let t = f.stack.last().unwrap().is_true();
                            if t == matches!(op, Op::Or(_)) {
                                pc = *l as usize;
                            } else {
                                pop!();
                            }
                        }
                        Op::ForList(i, l) => {
                            let n = f.stack.len();
                            let Var::Int(count) = f.stack[n - 1] else { unreachable!() };
                            let next = match &f.stack[n - 2] {
                                Var::List(l) => l.get(count as usize - 1).cloned(),
                                _ if f.debug => break 'op E_TYPE,
                                _ => None,
                            };
                            match next {
                                Some(v) => {
                                    f.env[*i as usize] = v;
                                    f.stack[n - 1] = Var::Int(count + 1);
                                }
                                None => {
                                    f.stack.truncate(n - 2);
                                    pc = *l as usize;
                                }
                            }
                        }
                        Op::ForRange(i, l) => {
                            let n = f.stack.len();
                            let (more, next) = match (&f.stack[n - 2], &f.stack[n - 1]) {
                                // A loop that ends at the largest integer stops there.
                                (Var::Int(a), Var::Int(b)) => (
                                    a <= b,
                                    a.checked_add(1).map_or(Var::None, Var::Int),
                                ),
                                (Var::Obj(a), Var::Obj(b)) => {
                                    (a <= b, a.checked_add(1).map_or(Var::None, Var::Obj))
                                }
                                (Var::None, _) => (false, Var::None),
                                _ if f.debug => break 'op E_TYPE,
                                _ => (false, Var::None),
                            };
                            if more {
                                f.env[*i as usize] = std::mem::replace(&mut f.stack[n - 2], next);
                            } else {
                                f.stack.truncate(n - 2);
                                pc = *l as usize;
                            }
                        }
                        Op::EmptyList => f.stack.push(Var::empty_list()),
                        Op::Singleton => {
                            let v = pop!();
                            f.stack.push(Var::list(vec![v]));
                        }
                        Op::CheckSplice => {
                            if !matches!(f.stack.last(), Some(Var::List(_))) {
                                pop!();
                                break 'op E_TYPE;
                            }
                        }
                        Op::AddTail => {
                            let v = pop!();
                            let Var::List(l) = pop!() else { break 'op E_TYPE };
                            give!(list_push(l, v))
                        }
                        Op::Append => {
                            let (b, a) = (pop!(), pop!());
                            let (Var::List(mut a), Var::List(b)) = (a, b) else {
                                break 'op E_TYPE;
                            };
                            if a.len() + b.len() > MAX_LIST {
                                break 'op E_QUOTA;
                            }
                            if a.is_empty() {
                                f.stack.push(Var::List(b));
                                continue 'step;
                            }
                            if let Some(x) = Arc::get_mut(&mut a) {
                                x.extend_from_slice(&b);
                                f.stack.push(Var::List(a));
                            } else {
                                f.stack.push(Var::list([&a[..], &b[..]].concat()));
                            }
                        }
                        Op::IndexSet => {
                            let (v, i, b) = (pop!(), pop!(), pop!());
                            give!(index_set(b, &i, v))
                        }
                        Op::RangeSet => {
                            let (v, t, fr, b) = (pop!(), pop!(), pop!(), pop!());
                            give!(range_set(&b, &fr, &t, &v))
                        }
                        Op::Ref => binary!(index),
                        Op::PushRef => {
                            let n = f.stack.len();
                            // Only lists nest, so a string here is a type error.
                            let r = match &f.stack[n - 2] {
                                b @ Var::List(_) => index(b, &f.stack[n - 1]),
                                _ => Err(E_TYPE),
                            };
                            give!(r)
                        }
                        Op::RangeRef => {
                            let (t, fr, b) = (pop!(), pop!(), pop!());
                            give!(range(&b, &fr, &t))
                        }
                        Op::Length(i) => match &f.stack[*i as usize] {
                            Var::Str(s) => {
                                let n = s.len() as i64;
                                f.stack.push(Var::Int(n));
                            }
                            Var::List(l) => {
                                let n = l.len() as i64;
                                f.stack.push(Var::Int(n));
                            }
                            _ => break 'op E_TYPE,
                        },
                        Op::PutTemp => f.temp = f.stack.last().unwrap().clone(),
                        Op::PushTemp => {
                            let v = std::mem::replace(&mut f.temp, Var::None);
                            f.stack.push(v);
                        }
                        Op::Eq => {
                            let (b, a) = (pop!(), pop!());
                            f.stack.push(Var::bool(a.equal(&b, false)));
                        }
                        Op::Ne => {
                            let (b, a) = (pop!(), pop!());
                            f.stack.push(Var::bool(!a.equal(&b, false)));
                        }
                        Op::Lt => comparison!(is_lt),
                        Op::Le => comparison!(is_le),
                        Op::Gt => comparison!(is_gt),
                        Op::Ge => comparison!(is_ge),
                        Op::In => {
                            let (l, v) = (pop!(), pop!());
                            let Var::List(l) = l else { break 'op E_TYPE };
                            f.stack.push(Var::Int(is_member(&v, &l, false) as i64));
                        }
                        Op::Add => binary!(add),
                        Op::Sub => binary!(sub),
                        Op::Mul => binary!(mul),
                        Op::Div => binary!(div),
                        Op::Mod => binary!(modulo),
                        Op::Exp => binary!(power),
                        Op::Not => {
                            let v = pop!();
                            f.stack.push(Var::bool(!v.is_true()));
                        }
                        Op::Neg => {
                            let r = match pop!() {
                                Var::Int(n) => Ok(Var::Int(wrap(n.wrapping_neg()))),
                                Var::Float(d) => Ok(Var::Float(-d)),
                                _ => Err(E_TYPE),
                            };
                            give!(r)
                        }
                        Op::GetProp => {
                            let (name, obj) = (pop!(), pop!());
                            give!(self.get_prop(&obj, &name, f.progr))
                        }
                        Op::PushGetProp => {
                            let n = f.stack.len();
                            let r = self.get_prop(&f.stack[n - 2], &f.stack[n - 1], f.progr);
                            give!(r)
                        }
                        Op::PutProp => {
                            let (v, name, obj) = (pop!(), pop!(), pop!());
                            match self.put_prop(&obj, &name, v.clone(), f.progr) {
                                Ok(None) => f.stack.push(v),
                                Ok(Some(was_wizard)) => {
                                    // Log each change of a wizard bit.
                                    f.stack.push(v);
                                    f.pc = pc;
                                    f.error_pc = at;
                                    let progr = f.progr;
                                    self.log_wizard_change(vm, &obj, progr, was_wizard);
                                    continue 'frame;
                                }
                                Err(e) => break 'op e,
                            }
                        }
                        Op::Fork(fv) | Op::ForkId(fv, _) => {
                            let time = pop!();
                            let r = match time {
                                Var::Int(n) if n < 0 => Err(E_INVARG),
                                Var::Int(n) => {
                                    let id = match op {
                                        Op::ForkId(_, id) => Some(*id as usize),
                                        _ => None,
                                    };
                                    self.fork_task(f, *fv as i32, n, id)
                                }
                                _ => Err(E_TYPE),
                            };
                            match r {
                                Err(e) if f.debug => break 'op e,
                                _ => {}
                            }
                        }
                        Op::CallVerb => {
                            let (args, verb, obj) = (pop!(), pop!(), pop!());
                            let (Var::List(_), Var::Str(name), Var::Obj(o)) = (&args, &verb, obj)
                            else {
                                break 'op E_TYPE;
                            };
                            f.pc = pc;
                            f.error_pc = at;
                            match self.call_verb(vm, o, name, args.clone(), false) {
                                Ok(()) => continue 'frame,
                                Err(e) => {
                                    // The borrow of the frame ended at the call.
                                    if self.op_error(vm, e) {
                                        return Outcome::Aborted;
                                    }
                                    continue 'frame;
                                }
                            }
                        }
                        Op::Return | Op::Return0 | Op::Done => {
                            let v = if let Op::Return = op { pop!() } else { Var::Int(0) };
                            f.pc = pc;
                            f.error_pc = at;
                            if let Some(o) = self.unwind(vm, Why::Return, v) {
                                return o;
                            }
                            if self.killed {
                                self.unwind(vm, Why::Abort, Var::Int(0));
                                return Outcome::Aborted;
                            }
                            continue 'frame;
                        }
                        Op::BiCall(func) => {
                            let args = pop!();
                            if !matches!(args, Var::List(_)) {
                                break 'op E_TYPE;
                            }
                            f.pc = pc;
                            f.error_pc = at;
                            let progr = f.progr;
                            let func = *func as usize;
                            let p = bf::call(self, vm, func, args, 1, BiData::None, progr);
                            if let Some(o) = self.after_builtin(vm, func, p) {
                                return o;
                            }
                            if self.killed {
                                self.unwind(vm, Why::Abort, Var::Int(0));
                                return Outcome::Aborted;
                            }
                            continue 'frame;
                        }
                        Op::Scatter(s) => {
                            let e = match f.stack.last() {
                                Some(Var::List(l)) => {
                                    let l = l.clone();
                                    match scatter(s, &l, &mut f.env) {
                                        Some(to) => {
                                            pc = to as usize;
                                            continue 'step;
                                        }
                                        None => E_ARGS,
                                    }
                                }
                                _ => E_TYPE,
                            };
                            pop!();
                            if f.debug {
                                break 'op e;
                            }
                            f.stack.push(Var::Err(e));
                            pc = s.done as usize;
                        }
                        Op::PushLabel(off) => f.stack.push(Var::Int(*off as i64)),
                        Op::TryFinally(off) => f.stack.push(Var::Finally(*off as i64)),
                        Op::Catch => f.stack.push(Var::Catch(1)),
                        Op::TryExcept(n) => f.stack.push(Var::Catch(*n as i64)),
                        Op::EndCatch(l) | Op::EndExcept(l) => {
                            let v = if let Op::EndCatch(_) = op { Some(pop!()) } else { None };
                            let Var::Catch(n) = pop!() else { panic!("no catch marker") };
                            let base = f.stack.len() - 2 * n as usize;
                            f.stack.truncate(base);
                            f.stack.extend(v);
                            pc = *l as usize;
                        }
                        Op::EndFinally => {
                            let Var::Finally(_) = pop!() else { panic!("no finally marker") };
                            f.stack.push(Var::Int(Why::FallThru as i64));
                            f.stack.push(Var::Int(0));
                        }
                        Op::Continue => {
                            let (v, why) = (pop!(), pop!());
                            let why = match why {
                                Var::Int(0) => continue 'step,
                                Var::Int(1) => Why::Raise,
                                Var::Int(2) => Why::Uncaught,
                                Var::Int(3) => Why::Return,
                                Var::Int(5) => Why::Exit,
                                w => panic!("bad reason {w:?} in finally"),
                            };
                            f.pc = pc;
                            f.error_pc = at;
                            if let Some(o) = self.unwind(vm, why, v) {
                                return o;
                            }
                            continue 'frame;
                        }
                        Op::Exit(st, l) | Op::ExitId(_, st, l) => {
                            let to = bc.offsets[*l as usize] as i64;
                            f.pc = pc;
                            f.error_pc = at;
                            let v = Var::list(vec![Var::Int(*st as i64), Var::Int(to)]);
                            self.unwind(vm, Why::Exit, v);
                            continue 'frame;
                        }
                    }
                    continue 'step;
                };
                // An error. With the `d` bit it is raised; without it, the
                // error value is the result of the operation.
                if !f.debug {
                    f.stack.push(Var::Err(err));
                    continue 'step;
                }
                f.pc = pc;
                f.error_pc = at;
                if self.raise(vm, Var::Err(err), err.message().into(), Var::Int(0)) {
                    return Outcome::Aborted;
                }
                continue 'frame;
            }
        }
    }

    /// Handle an error after the frame is saved. Returns true to stop.
    fn op_error(&mut self, vm: &mut Vm, e: ErrCode) -> bool {
        let f = vm.stack.last_mut().unwrap();
        if !f.debug {
            f.stack.push(Var::Err(e));
            return false;
        }
        self.raise(vm, Var::Err(e), e.message().into(), Var::Int(0))
    }

    fn get_prop(&self, obj: &Var, name: &Var, progr: Obj) -> R {
        let (Var::Obj(o), Var::Str(name)) = (obj, name) else { return Err(E_TYPE) };
        if !self.db.valid(*o) {
            return Err(E_INVIND);
        }
        let p = self.db.find_prop(*o, name).ok_or(E_PROPNF)?;
        if let PropRef::Slot { slot, .. } = p {
            if !self.db.prop_allows(*o, slot, progr, PF_READ) {
                return Err(E_PERM);
            }
        }
        Ok(self.db.prop_value(*o, p))
    }

    /// Set a property. Returns the old wizard bit if this call changed it.
    fn put_prop(
        &mut self,
        obj: &Var,
        name: &Var,
        v: Var,
        progr: Obj,
    ) -> Result<Option<bool>, ErrCode> {
        let (Var::Obj(o), Var::Str(name)) = (obj, name) else { return Err(E_TYPE) };
        let o = *o;
        let x = self.db.get(o).ok_or(E_INVIND)?;
        let wiz = self.db.is_wizard(progr);
        let owns = progr == x.owner || wiz;
        let mut changed = None;
        let mut flag = |db: &mut Db, f: u32, ok: bool| {
            if !ok {
                return Err(E_PERM);
            }
            if f == FLAG_WIZARD && db.is_wizard(o) != v.is_true() {
                changed = Some(db.is_wizard(o));
            }
            db.set_flag(o, f, v.is_true());
            Ok(())
        };
        match self.db.find_prop(o, name).ok_or(E_PROPNF)? {
            PropRef::Slot { slot, .. } => {
                if !self.db.prop_allows(o, slot, progr, PF_WRITE) {
                    return Err(E_PERM);
                }
                self.db.obj_mut(o).propvals[slot].value = v;
            }
            PropRef::Builtin(b) => match b {
                BuiltinProp::Name => {
                    let Var::Str(s) = v else { return Err(E_TYPE) };
                    if !wiz && (self.db.is_user(o) || !owns) {
                        return Err(E_PERM);
                    }
                    self.db.obj_mut(o).name = s;
                }
                BuiltinProp::Owner => {
                    let Var::Obj(w) = v else { return Err(E_TYPE) };
                    if !wiz {
                        return Err(E_PERM);
                    }
                    self.db.obj_mut(o).owner = w;
                }
                BuiltinProp::Programmer => flag(&mut self.db, FLAG_PROGRAMMER, wiz)?,
                BuiltinProp::Wizard => flag(&mut self.db, FLAG_WIZARD, wiz)?,
                BuiltinProp::R => flag(&mut self.db, FLAG_READ, owns)?,
                BuiltinProp::W => flag(&mut self.db, FLAG_WRITE, owns)?,
                BuiltinProp::F => flag(&mut self.db, FLAG_FERTILE, owns)?,
                BuiltinProp::Location | BuiltinProp::Contents => return Err(E_PERM),
            },
        }
        Ok(changed)
    }

    fn log_wizard_change(&mut self, vm: &Vm, obj: &Var, progr: Obj, was: bool) {
        let de = if was { "DE" } else { "" };
        self.log(&format!("{de}WIZARDED: {} by programmer #{progr}", obj.literal()));
        for l in vm.backtrace(if was { "Wizard bit unset." } else { "Wizard bit set." }) {
            self.log(&l);
        }
    }
}

fn trace_var(lines: Vec<String>) -> Var {
    Var::list(lines.into_iter().map(Var::str).collect())
}

/// Assign the targets of a scatter. Returns the next instruction, or `None`
/// if the list has the wrong length.
fn scatter(s: &ScatterOp, l: &List, env: &mut [Var]) -> Option<u32> {
    let n = s.items.len();
    let have_rest = s.rest != usize::MAX;
    if l.len() < s.nreq || (!have_rest && l.len() > n) {
        return None;
    }
    let mut optional = l.len() - s.nreq;
    let nrest = if have_rest && l.len() >= n { l.len() - n + 1 } else { 0 };
    let mut at = 0;
    let mut first_default = None;
    for (i, (id, label)) in s.items.iter().enumerate() {
        let slot = &mut env[*id as usize];
        if i == s.rest {
            *slot = Var::list(l[at..at + nrest].to_vec());
            at += nrest;
            continue;
        }
        match label {
            ScatLabel::Required => {}
            _ if optional > 0 => optional -= 1,
            ScatLabel::Default(d) => {
                first_default.get_or_insert(*d);
                continue;
            }
            ScatLabel::NoDefault => continue,
        }
        *slot = l[at].clone();
        at += 1;
    }
    Some(first_default.unwrap_or(s.done))
}
