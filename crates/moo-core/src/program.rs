//! The compiler: syntax tree to instructions.
//!
//! Each instruction corresponds to one opcode of LambdaMOO 1.8. `offsets`
//! holds the byte position that the opcode has in the original encoding.
//! Tick counts, and the program counters in saved tasks, depend on that match.

use crate::ast::*;
use crate::parser::{self, Parsed, V_CURRENT};
use crate::unparse;
use crate::value::*;

#[derive(Clone, Debug)]
pub struct ScatterOp {
    pub nreq: usize,
    /// Index of the `@` target, or `usize::MAX`.
    pub rest: usize,
    pub items: Vec<(u32, ScatLabel)>,
    pub done: u32,
}
#[derive(Clone, Copy, Debug)]
pub enum ScatLabel {
    Required,
    NoDefault,
    Default(u32),
}

/// A jump target is an instruction index after `finish` runs.
type Label = u32;

#[derive(Clone, Debug)]
pub enum Op {
    // One tick each, with a limit check.
    If(Label), While(Label), Eif(Label), IfQues(Label),
    Fork(u32), ForkId(u32, u32),
    ForList(u32, Label), ForRange(u32, Label),
    IndexSet, PushGetProp, GetProp, CallVerb, PutProp, BiCall(u16), Ref, RangeRef,
    Singleton, CheckSplice,
    Mul, Div, Mod, Add, Sub, Eq, Ne, Lt, Le, Gt, Ge, In,
    And(Label), Or(Label), Neg, Not, Put(u32),
    // No ticks.
    Push(u32), Imm(u32), EmptyList, AddTail, Append, PushRef, PutTemp, PushTemp,
    Jump(Label), Return, Return0, Done, Pop, Num(i16),
    RangeSet, Length(u32),
    /// The operand is a byte offset, because it stays on the stack.
    PushLabel(Label),
    EndCatch(Label), EndExcept(Label), EndFinally, Continue,
    // One tick each, without a limit check.
    Catch, TryExcept(u8),
    /// The operand is a byte offset.
    TryFinally(Label),
    WhileId(u32, Label), Exit(u32, Label), ExitId(u32, u32, Label),
    Scatter(Box<ScatterOp>), Exp,
}

impl Op {
    /// Returns (ticks, whether the limits are checked).
    #[inline]
    pub fn ticks(&self) -> (bool, bool) {
        use Op::*;
        match self {
            Push(_) | Imm(_) | EmptyList | AddTail | Append | PushRef | PutTemp | PushTemp
            | Jump(_) | Return | Return0 | Done | Pop | Num(_) | RangeSet | Length(_)
            | PushLabel(_) | EndCatch(_) | EndExcept(_) | EndFinally | Continue => (false, false),
            Catch | TryExcept(_) | TryFinally(_) | WhileId(..) | Exit(..) | ExitId(..)
            | Scatter(_) | Exp => (true, false),
            _ => (true, true),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Bytecode {
    pub ops: Vec<Op>,
    /// Byte offset of each instruction, and the total size at the end.
    pub offsets: Vec<u32>,
    /// Line number of each instruction in the unparsed program.
    pub lines: Vec<u32>,
}

impl Bytecode {
    /// The instruction that starts at a byte offset.
    pub fn index_of(&self, off: usize) -> Option<usize> {
        self.offsets.binary_search(&(off as u32)).ok().filter(|i| *i < self.ops.len())
    }
}

#[derive(Debug)]
pub struct Program {
    pub version: u32,
    pub first_line: u32,
    pub body: Vec<Stmt>,
    pub names: Vec<MStr>,
    pub literals: Vec<Var>,
    pub main: Bytecode,
    pub forks: Vec<Bytecode>,
}

/// The vector number of the main program.
pub const MAIN: i32 = -1;

impl Program {
    pub fn compile(src: &str) -> Result<Program, Vec<String>> {
        parser::parse(src, V_CURRENT, false).map(|p| Program::from_parsed(p, V_CURRENT))
    }

    pub fn from_parsed(p: Parsed, version: u32) -> Program {
        let mut g = Global::default();
        let main = compile_vector(&p.body, &mut g, 1);
        Program {
            version,
            first_line: 1,
            body: p.body,
            names: p.names,
            literals: g.literals,
            main,
            forks: g.forks,
        }
    }
    pub fn empty() -> Program {
        Program::compile("").unwrap()
    }
    pub fn vector(&self, v: i32) -> &Bytecode {
        if v < 0 { &self.main } else { &self.forks[v as usize] }
    }
    pub fn line(&self, vector: i32, pc: usize) -> i64 {
        let l = &self.vector(vector).lines;
        let n = l.get(pc).or(l.last()).copied().unwrap_or(1);
        (n + self.first_line - 1) as i64
    }
    pub fn unparse(&self, parens: bool, indent: bool) -> Vec<String> {
        unparse::unparse(&self.body, &self.names, parens, indent)
    }
    /// The source text of one vector, as the database stores it.
    pub fn unparse_vector(&self, v: i32) -> Vec<String> {
        let body = if v < 0 { &self.body[..] } else { fork_body(&self.body, v as usize).unwrap() };
        unparse::unparse(body, &self.names, true, false)
    }
    pub fn bytes(&self) -> usize {
        let v = |b: &Bytecode| 40 + *b.offsets.last().unwrap_or(&0) as usize;
        80 + v(&self.main)
            + self.forks.iter().map(v).sum::<usize>()
            + self.literals.iter().map(Var::bytes).sum::<usize>()
            + self.names.iter().map(|n| 9 + n.as_str().len()).sum::<usize>()
    }
}

#[derive(Default)]
struct Global {
    literals: Vec<Var>,
    forks: Vec<Bytecode>,
    /// A count over all vectors. The original used it, by mistake, to choose
    /// the operand size of each vector. Saved program counters rely on that.
    var_refs: usize,
}

/// Operand counts of one instruction, for the size calculation.
#[derive(Clone, Copy, Default)]
struct Size {
    raw: u16,
    lits: u8,
    forks: u8,
    vars: u16,
    labels: u16,
}

struct LoopInfo {
    id: Option<usize>,
    top: Label,
    top_stack: u32,
    bottom: Label,
    bottom_stack: u32,
}

struct Gen<'a> {
    g: &'a mut Global,
    ops: Vec<Op>,
    sizes: Vec<Size>,
    lines: Vec<u32>,
    /// Instruction index for each label. Labels are allocated in order.
    labels: Vec<u32>,
    line: u32,
    max_literal: usize,
    max_fork: usize,
    max_var: usize,
    stack: u32,
    max_stack: u32,
    saved: Option<u32>,
    loops: Vec<LoopInfo>,
}

fn ref_size(max: usize) -> u32 {
    if max <= 256 { 1 } else if max <= 65536 { 2 } else { 4 }
}

/// Integers in this range had their own opcodes.
const NUM_LOW: i64 = -10;
const NUM_HIGH: i64 = 132;
const READY_VARS: usize = 32;

fn compile_vector(body: &[Stmt], g: &mut Global, line: u32) -> Bytecode {
    let mut s = Gen {
        g,
        ops: vec![],
        sizes: vec![],
        lines: vec![],
        labels: vec![],
        line,
        max_literal: 0,
        max_fork: 0,
        max_var: 0,
        stack: 0,
        max_stack: 0,
        saved: None,
        loops: vec![],
    };
    s.stmts(body);
    s.op(Op::Done, 1);
    s.finish()
}

impl Gen<'_> {
    // ---- Emission ----

    fn emit(&mut self, op: Op, size: Size) {
        self.ops.push(op);
        self.sizes.push(size);
        self.lines.push(self.line);
    }
    fn op(&mut self, op: Op, raw: u16) {
        self.emit(op, Size { raw, ..Size::default() });
    }
    fn op_label(&mut self, op: Op, raw: u16) {
        self.emit(op, Size { raw, labels: 1, ..Size::default() });
    }
    fn var_ref(&mut self, id: usize) {
        self.max_var = self.max_var.max(id);
        self.g.var_refs += 1;
    }
    fn var_op(&mut self, op: Op, id: usize) {
        if id >= READY_VARS {
            self.var_ref(id);
            self.emit(op, Size { raw: 2, vars: 1, ..Size::default() });
        } else {
            self.op(op, 1);
        }
    }
    fn new_label(&mut self) -> Label {
        self.labels.push(u32::MAX);
        self.labels.len() as u32 - 1
    }
    fn here(&mut self) -> Label {
        let l = self.new_label();
        self.define(l);
        l
    }
    fn define(&mut self, l: Label) {
        self.labels[l as usize] = self.ops.len() as u32;
    }
    fn push(&mut self, n: u32) {
        self.stack += n;
        self.max_stack = self.max_stack.max(self.stack);
    }
    fn pop(&mut self, n: u32) {
        self.stack -= n;
    }

    fn finish(mut self) -> Bytecode {
        let g = &*self.g;
        let lit = ref_size(self.max_literal.max(g.literals.len())) - 1;
        let frk = ref_size(self.max_fork.max(g.forks.len())) - 1;
        let var = ref_size(self.max_var.max(g.var_refs)) - 1;
        let (mut size, mut nlabels) = (0u32, 0u32);
        for s in &self.sizes {
            size += s.raw as u32 + s.lits as u32 * lit + s.forks as u32 * frk + s.vars as u32 * var;
            nlabels += s.labels as u32;
        }
        let label = if size <= 256 {
            0
        } else if size + nlabels <= 65536 {
            1
        } else {
            3
        };
        let mut offsets = Vec::with_capacity(self.ops.len() + 1);
        let mut off = 0;
        for s in &self.sizes {
            offsets.push(off);
            off += s.raw as u32
                + s.lits as u32 * lit
                + s.forks as u32 * frk
                + s.vars as u32 * var
                + s.labels as u32 * label;
        }
        offsets.push(off);
        let labels = &self.labels;
        let ix = |l: &mut Label| *l = labels[*l as usize];
        for op in &mut self.ops {
            match op {
                Op::If(l) | Op::While(l) | Op::Eif(l) | Op::IfQues(l) | Op::ForList(_, l)
                | Op::ForRange(_, l) | Op::And(l) | Op::Or(l) | Op::Jump(l) | Op::EndCatch(l)
                | Op::EndExcept(l) | Op::WhileId(_, l) | Op::Exit(_, l) | Op::ExitId(_, _, l) => {
                    ix(l)
                }
                Op::PushLabel(l) | Op::TryFinally(l) => {
                    *l = offsets[labels[*l as usize] as usize];
                }
                Op::Scatter(s) => {
                    for (_, l) in &mut s.items {
                        if let ScatLabel::Default(l) = l {
                            ix(l);
                        }
                    }
                    ix(&mut s.done);
                }
                _ => {}
            }
        }
        self.ops.shrink_to_fit();
        Bytecode { ops: self.ops, offsets, lines: self.lines }
    }

    // ---- Expressions ----

    fn literal(&mut self, v: &Var) {
        if let Var::Int(n) = v {
            if (NUM_LOW..=NUM_HIGH).contains(n) {
                self.op(Op::Num(*n as i16), 1);
                return self.push(1);
            }
        }
        let lits = &mut self.g.literals;
        // 0.0 and -0.0 are equal, but they are not the same literal.
        let same = |l: &Var| match (l, v) {
            (Var::Float(a), Var::Float(b)) => a.to_bits() == b.to_bits(),
            _ => l.equal(v, true),
        };
        let i = lits.iter().position(same).unwrap_or_else(|| {
            lits.push(v.clone());
            lits.len() - 1
        });
        self.max_literal = self.max_literal.max(i);
        self.emit(Op::Imm(i as u32), Size { raw: 2, lits: 1, ..Size::default() });
        self.push(1);
    }

    fn args(&mut self, args: &[Arg]) {
        if args.is_empty() {
            self.op(Op::EmptyList, 1);
            return self.push(1);
        }
        for (i, a) in args.iter().enumerate() {
            self.expr(&a.expr);
            let op = match (i, a.splice) {
                (0, false) => Op::Singleton,
                (0, true) => Op::CheckSplice,
                (_, false) => Op::AddTail,
                (_, true) => Op::Append,
            };
            self.op(op, 1);
            if i > 0 {
                self.pop(1);
            }
        }
    }

    fn codes(&mut self, c: &Option<Vec<Arg>>) {
        match c {
            Some(a) => self.args(a),
            None => {
                self.op(Op::Num(0), 1);
                self.push(1);
            }
        }
    }

    /// Compile index expressions with `$` bound to the value on top.
    fn indexed(&mut self, f: impl FnOnce(&mut Self)) {
        let old = self.saved.replace(self.stack - 1);
        f(self);
        self.saved = old;
    }

    fn lvalue(&mut self, e: &Expr, indexed_above: bool) {
        match e {
            Expr::Range(base, from, to) => {
                self.lvalue(base, true);
                self.indexed(|s| {
                    s.expr(from);
                    s.expr(to);
                });
            }
            Expr::Index(base, i) => {
                self.lvalue(base, true);
                self.indexed(|s| s.expr(i));
                if indexed_above {
                    self.op(Op::PushRef, 1);
                    self.push(1);
                }
            }
            Expr::Id(id) => {
                if indexed_above {
                    self.var_op(Op::Push(*id as u32), *id);
                    self.push(1);
                }
            }
            Expr::Prop(o, p) => {
                self.expr(o);
                self.expr(p);
                if indexed_above {
                    self.op(Op::PushGetProp, 1);
                    self.push(1);
                }
            }
            _ => unreachable!("the parser checks assignment targets"),
        }
    }

    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Const(v) => self.literal(v),
            Expr::Id(id) => {
                self.var_op(Op::Push(*id as u32), *id);
                self.push(1);
            }
            Expr::Binary(op @ (BinOp::And | BinOp::Or), a, b) => {
                self.expr(a);
                let end = self.new_label();
                self.op_label(if *op == BinOp::And { Op::And(end) } else { Op::Or(end) }, 2);
                self.pop(1);
                self.expr(b);
                self.define(end);
            }
            Expr::Negate(a) => {
                self.expr(a);
                self.op(Op::Neg, 1);
            }
            Expr::Not(a) => {
                self.expr(a);
                self.op(Op::Not, 1);
            }
            Expr::Binary(op, a, b) => {
                self.expr(a);
                self.expr(b);
                let (op, n) = match op {
                    BinOp::Eq => (Op::Eq, 1),
                    BinOp::Ne => (Op::Ne, 1),
                    BinOp::Lt => (Op::Lt, 1),
                    BinOp::Le => (Op::Le, 1),
                    BinOp::Gt => (Op::Gt, 1),
                    BinOp::Ge => (Op::Ge, 1),
                    BinOp::In => (Op::In, 1),
                    BinOp::Add => (Op::Add, 1),
                    BinOp::Sub => (Op::Sub, 1),
                    BinOp::Mul => (Op::Mul, 1),
                    BinOp::Div => (Op::Div, 1),
                    BinOp::Mod => (Op::Mod, 1),
                    BinOp::Exp => (Op::Exp, 2),
                    BinOp::And | BinOp::Or => unreachable!(),
                };
                self.op(op, n);
                self.pop(1);
            }
            Expr::Prop(a, b) => {
                self.expr(a);
                self.expr(b);
                self.op(Op::GetProp, 1);
                self.pop(1);
            }
            Expr::Index(a, i) => {
                self.expr(a);
                self.indexed(|s| s.expr(i));
                self.op(Op::Ref, 1);
                self.pop(1);
            }
            Expr::Range(a, f, t) => {
                self.expr(a);
                self.indexed(|s| {
                    s.expr(f);
                    s.expr(t);
                });
                self.op(Op::RangeRef, 1);
                self.pop(2);
            }
            Expr::Length => {
                let at = self.saved.expect("the parser checks `$' context");
                self.op(Op::Length(at), 3);
                self.push(1);
            }
            Expr::List(a) => self.args(a),
            Expr::Call(f, a) => {
                self.args(a);
                self.op(Op::BiCall(*f as u16), 2);
            }
            Expr::Verb(o, v, a) => {
                self.expr(o);
                self.expr(v);
                self.args(a);
                self.op(Op::CallVerb, 1);
                self.pop(2);
            }
            Expr::Cond(c, a, b) => {
                self.expr(c);
                let (els, end) = (self.new_label(), self.new_label());
                self.op_label(Op::IfQues(els), 2);
                self.pop(1);
                self.expr(a);
                self.op_label(Op::Jump(end), 2);
                self.pop(1);
                self.define(els);
                self.expr(b);
                self.define(end);
            }
            Expr::Assign(l, r) => match &**l {
                Expr::Scatter(sc) => self.scatter(sc, r),
                l => self.assign(l, r),
            },
            Expr::Scatter(_) => unreachable!("a scatter is always inside an assignment"),
            Expr::Catch(e, codes, dflt) => {
                self.codes(codes);
                let (handler, end) = (self.new_label(), self.new_label());
                self.op_label(Op::PushLabel(handler), 3);
                self.push(1);
                self.op(Op::Catch, 2);
                self.push(1);
                self.expr(e);
                self.op_label(Op::EndCatch(end), 3);
                self.pop(3);
                self.define(handler);
                // The exception tuple is on the stack in place of the value.
                match dflt {
                    Some(d) => {
                        self.op(Op::Pop, 1);
                        self.pop(1);
                        self.expr(d);
                    }
                    None => {
                        self.op(Op::Num(1), 1);
                        self.op(Op::Ref, 1);
                    }
                }
                self.define(end);
            }
        }
    }

    fn scatter(&mut self, sc: &[Scat], rhs: &Expr) {
        self.expr(rhs);
        let nreq = sc.iter().filter(|s| matches!(s.kind, ScatKind::Required)).count();
        let rest = sc
            .iter()
            .rposition(|s| matches!(s.kind, ScatKind::Rest))
            .unwrap_or(usize::MAX);
        let mut items = vec![];
        for s in sc {
            self.var_ref(s.id);
            let l = match &s.kind {
                ScatKind::Optional(None) => ScatLabel::NoDefault,
                ScatKind::Optional(Some(_)) => ScatLabel::Default(self.new_label()),
                _ => ScatLabel::Required,
            };
            items.push((s.id as u32, l));
        }
        let done = self.new_label();
        let n = items.len();
        let labels: Vec<ScatLabel> = items.iter().map(|i| i.1).collect();
        // Opcode (2 bytes), three counts, a variable and a label for each
        // target, and the final label.
        let raw = 5 + 2 * n as u16 + 1;
        self.emit(
            Op::Scatter(Box::new(ScatterOp { nreq, rest, items, done })),
            Size { raw, vars: n as u16, labels: n as u16 + 1, ..Size::default() },
        );
        for (s, l) in sc.iter().zip(labels) {
            if let (ScatKind::Optional(Some(e)), ScatLabel::Default(l)) = (&s.kind, l) {
                self.define(l);
                self.expr(e);
                self.var_op(Op::Put(s.id as u32), s.id);
                self.op(Op::Pop, 1);
                self.pop(1);
            }
        }
        self.define(done);
    }
    fn assign(&mut self, l: &Expr, r: &Expr) {
        self.lvalue(l, false);
        self.expr(r);
        let mut e = l;
        let indexed = matches!(e, Expr::Range(..) | Expr::Index(..));
        if indexed {
            self.op(Op::PutTemp, 1);
        }
        loop {
            match e {
                Expr::Range(b, ..) => {
                    self.op(Op::RangeSet, 2);
                    self.pop(3);
                    e = b;
                }
                Expr::Index(b, _) => {
                    self.op(Op::IndexSet, 1);
                    self.pop(2);
                    e = b;
                }
                Expr::Id(id) => {
                    self.var_op(Op::Put(*id as u32), *id);
                    break;
                }
                Expr::Prop(..) => {
                    self.op(Op::PutProp, 1);
                    self.pop(2);
                    break;
                }
                _ => unreachable!(),
            }
        }
        if indexed {
            self.op(Op::Pop, 1);
            self.op(Op::PushTemp, 1);
        }
    }

    // ---- Statements ----
    //
    // `self.line` follows the layout that the unparser prints.

    fn stmts(&mut self, body: &[Stmt]) {
        for s in body {
            self.stmt(s);
            self.line += 1;
        }
    }

    fn block(&mut self, body: &[Stmt]) {
        self.line += 1;
        self.stmts(body);
    }

    fn enter_loop(&mut self, id: Option<usize>, top: Label, bottom: Label, extra: u32) {
        self.loops.push(LoopInfo {
            id,
            top,
            top_stack: self.stack,
            bottom,
            bottom_stack: self.stack - extra,
        });
    }

    /// The instructions of one statement. Leaves `line` on its last line.
    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Cond { arms, otherwise } => {
                let end = self.new_label();
                for (i, (c, b)) in arms.iter().enumerate() {
                    self.expr(c);
                    let els = self.new_label();
                    self.op_label(if i == 0 { Op::If(els) } else { Op::Eif(els) }, 2);
                    self.pop(1);
                    self.block(b);
                    self.op_label(Op::Jump(end), 2);
                    self.define(els);
                }
                if !otherwise.is_empty() {
                    self.block(otherwise);
                }
                self.define(end);
            }
            Stmt::ForList { id, list, body } => {
                self.expr(list);
                self.op(Op::Num(1), 1);
                self.push(1);
                self.for_loop(*id, body, true);
            }
            Stmt::ForRange { id, from, to, body } => {
                self.expr(from);
                self.expr(to);
                self.for_loop(*id, body, false);
            }
            Stmt::While { id, cond, body } => {
                let top = self.here();
                self.expr(cond);
                let end = self.new_label();
                match id {
                    None => self.op_label(Op::While(end), 2),
                    Some(id) => {
                        self.var_ref(*id);
                        self.emit(
                            Op::WhileId(*id as u32, end),
                            Size { raw: 4, vars: 1, labels: 1, ..Size::default() },
                        );
                    }
                }
                self.pop(1);
                self.enter_loop(*id, top, end, 0);
                self.block(body);
                self.loops.pop();
                self.op_label(Op::Jump(top), 2);
                self.define(end);
            }
            Stmt::Fork { id, time, body } => {
                self.expr(time);
                let code = compile_vector(body, self.g, self.line + 1);
                let f = self.g.forks.len();
                self.g.forks.push(code);
                self.max_fork = self.max_fork.max(f);
                match id {
                    None => {
                        self.emit(Op::Fork(f as u32), Size { raw: 2, forks: 1, ..Size::default() })
                    }
                    Some(id) => {
                        self.var_ref(*id);
                        self.emit(
                            Op::ForkId(f as u32, *id as u32),
                            Size { raw: 3, forks: 1, vars: 1, ..Size::default() },
                        );
                    }
                }
                self.pop(1);
                self.line += 1 + lines(body) as u32;
            }
            Stmt::Expr(e) => {
                self.expr(e);
                self.op(Op::Pop, 1);
                self.pop(1);
            }
            Stmt::Return(Some(e)) => {
                self.expr(e);
                self.op(Op::Return, 1);
                self.pop(1);
            }
            Stmt::Return(None) => self.op(Op::Return0, 1),
            Stmt::TryExcept { body, arms } => {
                let start = self.line;
                let mut handlers = vec![];
                let mut l = start + 1 + lines(body) as u32;
                for a in arms {
                    // An error in the codes belongs to the `except` line.
                    self.line = l;
                    self.codes(&a.codes);
                    let h = self.new_label();
                    self.op_label(Op::PushLabel(h), 3);
                    self.push(1);
                    handlers.push(h);
                    l += 1 + lines(&a.body) as u32;
                }
                self.line = start;
                self.op(Op::TryExcept(arms.len() as u8), 3);
                self.push(1);
                self.block(body);
                let end = self.new_label();
                self.op_label(Op::EndExcept(end), 3);
                self.pop(2 * arms.len() as u32 + 1);
                for (i, (a, h)) in arms.iter().zip(handlers).enumerate() {
                    self.define(h);
                    self.push(1);
                    if let Some(id) = a.id {
                        self.var_op(Op::Put(id as u32), id);
                    }
                    self.op(Op::Pop, 1);
                    self.pop(1);
                    self.block(&a.body);
                    if i + 1 < arms.len() {
                        self.op_label(Op::Jump(end), 2);
                    }
                }
                self.define(end);
            }
            Stmt::TryFinally { body, handler } => {
                let h = self.new_label();
                self.op_label(Op::TryFinally(h), 3);
                self.push(1);
                self.block(body);
                self.op(Op::EndFinally, 2);
                self.pop(1);
                self.define(h);
                self.push(2);
                self.block(handler);
                self.op(Op::Continue, 2);
                self.pop(2);
            }
            Stmt::Break(id) | Stmt::Continue(id) => {
                let l = match id {
                    None => self.loops.last(),
                    Some(i) => self.loops.iter().rev().find(|l| l.id == Some(*i)),
                }
                .expect("the parser checks loop names");
                let (st, label) = if matches!(s, Stmt::Continue(_)) {
                    (l.top_stack, l.top)
                } else {
                    (l.bottom_stack, l.bottom)
                };
                match id {
                    None => self.op_label(Op::Exit(st, label), 4),
                    Some(i) => {
                        self.var_ref(*i);
                        self.emit(
                            Op::ExitId(*i as u32, st, label),
                            Size { raw: 5, vars: 1, labels: 1, ..Size::default() },
                        );
                    }
                }
            }
        }
    }

    fn for_loop(&mut self, id: usize, body: &[Stmt], list: bool) {
        let top = self.here();
        let end = self.new_label();
        self.var_ref(id);
        let op = if list { Op::ForList(id as u32, end) } else { Op::ForRange(id as u32, end) };
        self.emit(op, Size { raw: 3, vars: 1, labels: 1, ..Size::default() });
        self.enter_loop(Some(id), top, end, 2);
        self.block(body);
        self.loops.pop();
        self.op_label(Op::Jump(top), 2);
        self.define(end);
        self.pop(2);
    }
}
