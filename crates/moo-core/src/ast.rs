//! The syntax tree. The unparser prints it back to source text.

use crate::value::Var;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinOp {
    Or, And, Eq, Ne, Lt, Le, Gt, Ge, In, Add, Sub, Mul, Div, Mod, Exp,
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub splice: bool,
    pub expr: Expr,
}

#[derive(Clone, Debug)]
pub enum ScatKind {
    Required,
    Optional(Option<Expr>),
    Rest,
}

#[derive(Clone, Debug)]
pub struct Scat {
    pub id: usize,
    pub kind: ScatKind,
}

#[derive(Clone, Debug)]
pub enum Expr {
    Const(Var),
    Id(usize),
    Prop(Box<Expr>, Box<Expr>),
    Verb(Box<Expr>, Box<Expr>, Vec<Arg>),
    Index(Box<Expr>, Box<Expr>),
    Range(Box<Expr>, Box<Expr>, Box<Expr>),
    Length,
    Assign(Box<Expr>, Box<Expr>),
    Scatter(Vec<Scat>),
    Call(usize, Vec<Arg>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Negate(Box<Expr>),
    Not(Box<Expr>),
    List(Vec<Arg>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    /// Expression, codes (`None` for ANY), and default expression.
    Catch(Box<Expr>, Option<Vec<Arg>>, Option<Box<Expr>>),
}

#[derive(Clone, Debug)]
pub struct ExceptArm {
    pub id: Option<usize>,
    pub codes: Option<Vec<Arg>>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Cond { arms: Vec<(Expr, Vec<Stmt>)>, otherwise: Vec<Stmt> },
    ForList { id: usize, list: Expr, body: Vec<Stmt> },
    ForRange { id: usize, from: Expr, to: Expr, body: Vec<Stmt> },
    While { id: Option<usize>, cond: Expr, body: Vec<Stmt> },
    Fork { id: Option<usize>, time: Expr, body: Vec<Stmt> },
    Expr(Expr),
    Return(Option<Expr>),
    TryExcept { body: Vec<Stmt>, arms: Vec<ExceptArm> },
    TryFinally { body: Vec<Stmt>, handler: Vec<Stmt> },
    Break(Option<usize>),
    Continue(Option<usize>),
}

impl Stmt {
    /// The number of lines that the unparser writes for this statement.
    pub fn lines(&self) -> usize {
        match self {
            Stmt::Cond { arms, otherwise } => {
                let e = if otherwise.is_empty() { 0 } else { 1 + lines(otherwise) };
                1 + arms.iter().map(|(_, b)| 1 + lines(b)).sum::<usize>() + e
            }
            Stmt::ForList { body, .. }
            | Stmt::ForRange { body, .. }
            | Stmt::While { body, .. }
            | Stmt::Fork { body, .. } => 2 + lines(body),
            Stmt::TryExcept { body, arms } => {
                2 + lines(body) + arms.iter().map(|a| 1 + lines(&a.body)).sum::<usize>()
            }
            Stmt::TryFinally { body, handler } => 3 + lines(body) + lines(handler),
            _ => 1,
        }
    }
}

pub fn lines(body: &[Stmt]) -> usize {
    body.iter().map(Stmt::lines).sum()
}

/// Find the body of fork vector `n`. The compiler numbers a fork after the
/// forks that are inside it.
pub fn fork_body(body: &[Stmt], n: usize) -> Option<&[Stmt]> {
    fn walk<'a>(body: &'a [Stmt], n: &mut usize) -> Option<&'a [Stmt]> {
        for s in body {
            let subs: Vec<&'a Vec<Stmt>> = match s {
                Stmt::Cond { arms, otherwise } => {
                    arms.iter().map(|a| &a.1).chain([otherwise]).collect()
                }
                Stmt::ForList { body, .. }
                | Stmt::ForRange { body, .. }
                | Stmt::While { body, .. }
                | Stmt::Fork { body, .. } => vec![body],
                Stmt::TryExcept { body, arms } => {
                    [body].into_iter().chain(arms.iter().map(|a| &a.body)).collect()
                }
                Stmt::TryFinally { body, handler } => vec![body, handler],
                _ => vec![],
            };
            for b in subs {
                if let Some(r) = walk(b, n) {
                    return Some(r);
                }
            }
            if let Stmt::Fork { body, .. } = s {
                if *n == 0 {
                    return Some(body);
                }
                *n -= 1;
            }
        }
        None
    }
    let mut n = n;
    walk(body, &mut n)
}
