//! MOO regular expressions, for `match()` and `rmatch()`.
//!
//! This is the matching model of the original engine: a backtracking matcher
//! that tries greedy alternatives in order, with registers that are not
//! restored when the matcher backtracks. The general-purpose Rust engines
//! have no back-references and give other results for some patterns.

#[derive(Clone, Debug)]
enum Node {
    Char(char),
    Any,
    Set(bool, Vec<(char, char)>),
    Bol,
    Eol,
    WordBeg,
    WordEnd,
    WordBound,
    NotWordBound,
    Word(bool),
    Open(usize),
    Close(usize),
    Backref(usize),
    /// Try the next instruction, then the target.
    Split(usize),
    Jump(usize),
    End,
}

pub struct Pattern {
    code: Vec<Node>,
    fold: bool,
}

pub enum Outcome {
    /// 1-based inclusive ranges for the match and the nine groups.
    Match([(i64, i64); 10]),
    NoMatch,
    TooComplex,
}

/// The search stops after this many steps. The original stopped only when
/// the task ran out of seconds.
const MAX_STEPS: u64 = 20_000_000;
const MAX_FAILURES: usize = 100_000;

fn word(c: char) -> bool {
    c.is_alphanumeric()
}

struct Compiler<'a> {
    p: &'a [char],
    i: usize,
    fold: bool,
    code: Vec<Node>,
    regs: usize,
    depth: usize,
}

impl Pattern {
    pub fn new(pat: &str, case: bool) -> Option<Pattern> {
        let fold = !case;
        let p: Vec<char> = pat.chars().collect();
        let mut c = Compiler { p: &p, i: 0, fold, code: vec![], regs: 1, depth: 0 };
        c.alternatives()?;
        if c.i < p.len() {
            return None;
        }
        c.code.push(Node::End);
        Some(Pattern { code: c.code, fold })
    }

    /// Search the subject. `reverse` starts from the last position.
    pub fn search(&self, subject: &[char], reverse: bool) -> Outcome {
        let s: Vec<char> = if self.fold {
            subject.iter().map(|c| c.to_ascii_lowercase()).collect()
        } else {
            subject.to_vec()
        };
        let mut steps = 0;
        for k in 0..=s.len() {
            let at = if reverse { s.len() - k } else { k };
            match self.try_at(&s, at, &mut steps) {
                Ok(None) => {}
                Ok(Some((end, regs))) => {
                    let mut out = [(0, -1); 10];
                    out[0] = (at as i64 + 1, end as i64);
                    for i in 1..10 {
                        if let Some((a, b)) = regs[i] {
                            out[i] = (a as i64 + 1, b as i64);
                        }
                    }
                    return Outcome::Match(out);
                }
                Err(()) => return Outcome::TooComplex,
            }
        }
        Outcome::NoMatch
    }

    #[allow(clippy::type_complexity)]
    fn try_at(
        &self,
        s: &[char],
        start: usize,
        steps: &mut u64,
    ) -> Result<Option<(usize, [Option<(usize, usize)>; 10])>, ()> {
        let mut regs = [None; 10];
        let mut open = [0usize; 10];
        let mut fails: Vec<(usize, usize)> = vec![];
        let (mut pc, mut t) = (0, start);
        loop {
            *steps += 1;
            if *steps > MAX_STEPS {
                return Err(());
            }
            let before = t.checked_sub(1).map(|i| word(s[i]));
            let after = s.get(t).map(|c| word(*c));
            let ok = match &self.code[pc] {
                Node::End => return Ok(Some((t, regs))),
                Node::Char(c) => s.get(t) == Some(c) && {
                    t += 1;
                    true
                },
                Node::Any => t < s.len() && {
                    t += 1;
                    true
                },
                Node::Set(neg, rs) => match s.get(t) {
                    Some(c) if rs.iter().any(|(a, b)| a <= c && c <= b) != *neg => {
                        t += 1;
                        true
                    }
                    _ => false,
                },
                Node::Word(w) => after == Some(*w) && {
                    t += 1;
                    true
                },
                Node::Bol => t == 0,
                Node::Eol => t == s.len(),
                Node::WordBeg => after == Some(true) && before != Some(true),
                Node::WordEnd => before == Some(true) && after != Some(true),
                Node::WordBound => before.is_none() || after.is_none() || before != after,
                Node::NotWordBound => before.is_some() && before == after,
                Node::Open(r) => {
                    open[*r] = t;
                    true
                }
                Node::Close(r) => {
                    regs[*r] = Some((open[*r], t));
                    true
                }
                Node::Backref(r) => match regs[*r] {
                    Some((a, b)) if a <= b && s[t..].starts_with(&s[a..b]) => {
                        t += b - a;
                        true
                    }
                    _ => false,
                },
                Node::Split(alt) => {
                    if fails.len() >= MAX_FAILURES {
                        return Err(());
                    }
                    fails.push((*alt, t));
                    true
                }
                Node::Jump(to) => {
                    pc = *to;
                    continue;
                }
            };
            if ok {
                pc += 1;
            } else if let Some((p, x)) = fails.pop() {
                (pc, t) = (p, x);
            } else {
                return Ok(None);
            }
        }
    }
}

impl Compiler<'_> {
    fn peek(&self) -> Option<char> {
        self.p.get(self.i).copied()
    }
    fn folded(&self, c: char) -> char {
        if self.fold { c.to_ascii_lowercase() } else { c }
    }
    fn at_quoted(&self, c: char) -> bool {
        self.peek() == Some('%') && self.p.get(self.i + 1) == Some(&c)
    }

    fn alternatives(&mut self) -> Option<()> {
        let start = self.code.len();
        self.sequence()?;
        let mut jumps = vec![];
        let mut from = start;
        while self.at_quoted('|') {
            self.i += 2;
            // Before this branch, add a choice that goes to the next branch.
            self.insert(from, |end| Node::Split(end + 2));
            jumps.push(self.code.len());
            self.code.push(Node::Jump(0));
            from = self.code.len();
            self.sequence()?;
        }
        let end = self.code.len();
        for j in jumps {
            self.code[j] = Node::Jump(end);
        }
        Some(())
    }

    /// Insert an instruction and move the jump targets after it. `f` gets the
    /// length of the code before the insertion.
    fn insert(&mut self, at: usize, f: impl FnOnce(usize) -> Node) {
        let node = f(self.code.len());
        for n in &mut self.code[at..] {
            if let Node::Split(t) | Node::Jump(t) = n {
                if *t >= at {
                    *t += 1;
                }
            }
        }
        self.code.insert(at, node);
    }

    fn sequence(&mut self) -> Option<()> {
        let mut first = true;
        loop {
            let Some(c) = self.peek() else { return Some(()) };
            if self.at_quoted('|') || self.at_quoted(')') {
                return Some(());
            }
            let start = self.code.len();
            self.i += 1;
            match c {
                '*' | '+' | '?' if first => return None,
                '^' => {
                    if !first {
                        return None;
                    }
                    self.code.push(Node::Bol);
                }
                '$' => {
                    if !(self.peek().is_none() || self.at_quoted('|') || self.at_quoted(')')) {
                        return None;
                    }
                    self.code.push(Node::Eol);
                }
                '.' => self.code.push(Node::Any),
                '[' => self.set()?,
                '%' => {
                    let q = self.peek()?;
                    self.i += 1;
                    match q {
                        '(' => {
                            self.depth += 1;
                            if self.depth > 100 {
                                return None;
                            }
                            let r = self.regs;
                            self.regs += 1;
                            if r < 10 {
                                self.code.push(Node::Open(r));
                            }
                            self.alternatives()?;
                            if !self.at_quoted(')') {
                                return None;
                            }
                            self.i += 2;
                            self.depth -= 1;
                            if r < 10 {
                                self.code.push(Node::Close(r));
                            }
                        }
                        '1'..='9' => self.code.push(Node::Backref(q as usize - '0' as usize)),
                        '0' => return None,
                        'b' => self.code.push(Node::WordBound),
                        'B' => self.code.push(Node::NotWordBound),
                        '<' => self.code.push(Node::WordBeg),
                        '>' => self.code.push(Node::WordEnd),
                        'w' => self.code.push(Node::Word(true)),
                        'W' => self.code.push(Node::Word(false)),
                        c => {
                            let c = self.folded(c);
                            self.code.push(Node::Char(c));
                        }
                    }
                }
                c => {
                    let c = self.folded(c);
                    self.code.push(Node::Char(c));
                }
            }
            first = false;
            self.postfix(start);
        }
    }

    fn postfix(&mut self, start: usize) {
        while let Some(c @ ('*' | '+' | '?')) = self.peek() {
            self.i += 1;
            if self.code.len() == start {
                continue;
            }
            match c {
                '?' => self.insert(start, |end| Node::Split(end + 1)),
                '*' => {
                    self.insert(start, |end| Node::Split(end + 2));
                    self.code.push(Node::Jump(start));
                }
                _ => {
                    // body; split end; jump body
                    let end = self.code.len();
                    self.code.push(Node::Split(end + 2));
                    self.code.push(Node::Jump(start));
                }
            }
        }
    }

    fn set(&mut self) -> Option<()> {
        let mut neg = false;
        if self.peek()? == '^' {
            neg = true;
            self.i += 1;
        }
        let mut rs = vec![];
        let mut first = true;
        let (mut prev, mut range) = (None, false);
        loop {
            let c = self.folded(self.peek()?);
            self.i += 1;
            if c == ']' && !first {
                break;
            }
            first = false;
            if range {
                rs.push((prev.take().unwrap(), c));
                range = false;
            } else if prev.is_some() && c == '-' {
                range = true;
            } else {
                rs.push((c, c));
                prev = Some(c);
            }
        }
        if range {
            rs.push(('-', '-'));
        }
        self.code.push(Node::Set(neg, rs));
        Some(())
    }
}
