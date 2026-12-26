//! Prints a syntax tree as MOO source, in the same layout as LambdaMOO.

use crate::ast::*;
use crate::bf;
use crate::parser::is_keyword;
use crate::value::*;

struct Unparser<'a> {
    names: &'a [MStr],
    parens: bool,
    indent: bool,
    out: Vec<String>,
}

pub fn unparse(body: &[Stmt], names: &[MStr], parens: bool, indent: bool) -> Vec<String> {
    let mut u = Unparser { names, parens, indent, out: vec![] };
    u.stmts(body, 0);
    u.out
}

fn prec(e: &Expr) -> u8 {
    match e {
        Expr::Assign(..) => 1,
        Expr::Cond(..) => 2,
        Expr::Binary(op, ..) => op_prec(*op),
        Expr::Negate(_) | Expr::Not(_) => 8,
        Expr::Prop(..) | Expr::Verb(..) | Expr::Index(..) | Expr::Range(..) => 9,
        _ => 10,
    }
}
fn op_prec(op: BinOp) -> u8 {
    use BinOp::*;
    match op {
        Or | And => 3,
        Eq | Ne | Lt | Le | Gt | Ge | In => 4,
        Add | Sub => 5,
        Mul | Div | Mod => 6,
        Exp => 7,
    }
}
fn op_text(op: BinOp) -> &'static str {
    use BinOp::*;
    match op {
        Or => " || ", And => " && ", Eq => " == ", Ne => " != ", Lt => " < ", Le => " <= ",
        Gt => " > ", Ge => " >= ", In => " in ", Add => " + ", Sub => " - ", Mul => " * ",
        Div => " / ", Mod => " % ", Exp => " ^ ",
    }
}

/// If the expression is a string that can be written as a bare identifier.
fn as_ident(e: &Expr) -> Option<&str> {
    let Expr::Const(Var::Str(s)) = e else { return None };
    let b = s.as_bytes();
    let ok = !b.is_empty()
        && !b[0].is_ascii_digit()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
        && !is_keyword(s);
    ok.then_some(s.as_str())
}

impl Unparser<'_> {
    fn line(&mut self, ind: usize, s: &str) {
        let pad = if self.indent { ind } else { 0 };
        self.out.push(format!("{:pad$}{s}", ""));
    }

    fn stmts(&mut self, body: &[Stmt], ind: usize) {
        for s in body {
            self.stmt(s, ind);
        }
    }

    fn stmt(&mut self, s: &Stmt, ind: usize) {
        let names = self.names;
        match s {
            Stmt::Cond { arms, otherwise } => {
                for (i, (c, b)) in arms.iter().enumerate() {
                    let kw = if i == 0 { "if" } else { "elseif" };
                    let t = format!("{kw} ({})", self.text(c));
                    self.line(ind, &t);
                    self.stmts(b, ind + 2);
                }
                if !otherwise.is_empty() {
                    self.line(ind, "else");
                    self.stmts(otherwise, ind + 2);
                }
                self.line(ind, "endif");
            }
            Stmt::ForList { id, list, body } => {
                let t = format!("for {} in ({})", names[*id].as_str(), self.text(list));
                self.block(ind, &t, body, "endfor");
            }
            Stmt::ForRange { id, from, to, body } => {
                let t = format!(
                    "for {} in [{}..{}]",
                    names[*id].as_str(),
                    self.text(from),
                    self.text(to)
                );
                self.block(ind, &t, body, "endfor");
            }
            Stmt::While { id, cond, body } => {
                let n = id.map_or(String::new(), |i| format!("{} ", names[i].as_str()));
                let t = format!("while {n}({})", self.text(cond));
                self.block(ind, &t, body, "endwhile");
            }
            Stmt::Fork { id, time, body } => {
                let n = id.map_or(String::new(), |i| format!("{} ", names[i].as_str()));
                let t = format!("fork {n}({})", self.text(time));
                self.block(ind, &t, body, "endfork");
            }
            Stmt::Expr(e) => {
                let t = format!("{};", self.text(e));
                self.line(ind, &t);
            }
            Stmt::Return(None) => self.line(ind, "return;"),
            Stmt::Return(Some(e)) => {
                let t = format!("return {};", self.text(e));
                self.line(ind, &t);
            }
            Stmt::TryExcept { body, arms } => {
                self.line(ind, "try");
                self.stmts(body, ind + 2);
                for a in arms {
                    let n = a.id.map_or(String::new(), |i| format!("{} ", names[i].as_str()));
                    let mut t = format!("except {n}(");
                    self.codes(&mut t, &a.codes);
                    t.push(')');
                    self.line(ind, &t);
                    self.stmts(&a.body, ind + 2);
                }
                self.line(ind, "endtry");
            }
            Stmt::TryFinally { body, handler } => {
                self.line(ind, "try");
                self.stmts(body, ind + 2);
                self.block(ind, "finally", handler, "endtry");
            }
            Stmt::Break(id) | Stmt::Continue(id) => {
                let kw = if matches!(s, Stmt::Break(_)) { "break" } else { "continue" };
                let t = match id {
                    Some(i) => format!("{kw} {};", names[*i].as_str()),
                    None => format!("{kw};"),
                };
                self.line(ind, &t);
            }
        }
    }
    fn block(&mut self, ind: usize, head: &str, body: &[Stmt], end: &str) {
        self.line(ind, head);
        self.stmts(body, ind + 2);
        self.line(ind, end);
    }

    fn text(&self, e: &Expr) -> String {
        let mut s = String::new();
        self.expr(&mut s, e);
        s
    }
    fn bracket(&self, o: &mut String, limit: u8, e: &Expr) {
        // `limit` is the lowest precedence that needs no parentheses.
        if (self.parens && prec(e) < 9) || prec(e) < limit {
            o.push('(');
            self.expr(o, e);
            o.push(')');
        } else {
            self.expr(o, e);
        }
    }
    fn args(&self, o: &mut String, args: &[Arg]) {
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                o.push_str(", ");
            }
            if a.splice {
                o.push('@');
            }
            self.expr(o, &a.expr);
        }
    }
    fn codes(&self, o: &mut String, c: &Option<Vec<Arg>>) {
        match c {
            Some(a) => self.args(o, a),
            None => o.push_str("ANY"),
        }
    }
    fn member(&self, o: &mut String, sep: char, obj: &Expr, name: &Expr) {
        let id = as_ident(name);
        if let (Expr::Const(Var::Obj(0)), Some(id)) = (obj, id) {
            o.push('$');
            o.push_str(id);
            return;
        }
        self.bracket(o, 9, obj);
        if sep == '.' && matches!(obj, Expr::Const(Var::Int(_))) {
            // Without the space, the number would read as a float.
            o.push(' ');
        }
        o.push(sep);
        match id {
            Some(id) => o.push_str(id),
            None => {
                o.push('(');
                self.expr(o, name);
                o.push(')');
            }
        }
    }

    fn expr(&self, o: &mut String, e: &Expr) {
        match e {
            Expr::Const(v) => {
                v.write_literal(o);
            }
            Expr::Id(i) => o.push_str(&self.names[*i]),
            Expr::Prop(a, b) => self.member(o, '.', a, b),
            Expr::Verb(a, b, args) => {
                self.member(o, ':', a, b);
                o.push('(');
                self.args(o, args);
                o.push(')');
            }
            Expr::Index(a, i) => {
                self.bracket(o, 9, a);
                o.push('[');
                self.expr(o, i);
                o.push(']');
            }
            Expr::Range(a, f, t) => {
                self.bracket(o, 9, a);
                o.push('[');
                self.expr(o, f);
                o.push_str("..");
                self.expr(o, t);
                o.push(']');
            }
            Expr::Length => o.push('$'),
            Expr::Assign(a, b) => {
                self.expr(o, a);
                o.push_str(" = ");
                self.expr(o, b);
            }
            Expr::Scatter(sc) => {
                o.push('{');
                for (i, s) in sc.iter().enumerate() {
                    if i > 0 {
                        o.push_str(", ");
                    }
                    match &s.kind {
                        ScatKind::Required => o.push_str(&self.names[s.id]),
                        ScatKind::Rest => {
                            o.push('@');
                            o.push_str(&self.names[s.id]);
                        }
                        ScatKind::Optional(d) => {
                            o.push('?');
                            o.push_str(&self.names[s.id]);
                            if let Some(d) = d {
                                o.push_str(" = ");
                                self.expr(o, d);
                            }
                        }
                    }
                }
                o.push('}');
            }
            Expr::Call(f, args) => {
                o.push_str(bf::TABLE[*f].name);
                o.push('(');
                self.args(o, args);
                o.push(')');
            }
            Expr::Binary(op, a, b) => {
                let p = op_prec(*op);
                let right = *op == BinOp::Exp;
                self.bracket(o, if right { p + 1 } else { p }, a);
                o.push_str(op_text(*op));
                self.bracket(o, if right { p } else { p + 1 }, b);
            }
            Expr::Negate(a) => {
                o.push('-');
                self.bracket(o, 8, a);
            }
            Expr::Not(a) => {
                o.push('!');
                self.bracket(o, 8, a);
            }
            Expr::List(args) => {
                o.push('{');
                self.args(o, args);
                o.push('}');
            }
            Expr::Cond(c, a, b) => {
                self.bracket(o, 3, c);
                o.push_str(" ? ");
                self.expr(o, a);
                o.push_str(" | ");
                self.bracket(o, 3, b);
            }
            Expr::Catch(e, codes, d) => {
                o.push('`');
                self.expr(o, e);
                o.push_str(" ! ");
                self.codes(o, codes);
                if let Some(d) = d {
                    o.push_str(" => ");
                    self.expr(o, d);
                }
                o.push('\'');
            }
        }
    }
}
