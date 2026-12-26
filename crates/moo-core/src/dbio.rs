//! Reads and writes LambdaMOO database files.
//!
//! It reads format versions 0 to 4 and writes version 4, so a stock
//! LambdaMOO 1.8 server can load the result.

use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use crate::bf::{self, BiData};
use crate::db::*;
use crate::parser::{self, *};
use crate::program::{Program, MAIN};
use crate::value::*;
use crate::vm::*;
use crate::world::Task;

/// A copy of the server state that another thread can write out.
#[derive(Default)]
pub struct Snapshot {
    pub objects: Vec<Option<Arc<Object>>>,
    pub users: Vec<Obj>,
    pub tasks: Vec<SnapTask>,
    /// Connections as (player, listener), so that the next start can call
    /// `user_disconnected` for each one.
    pub connections: Vec<(Obj, Obj)>,
}
pub struct SnapTask {
    pub start: i64,
    pub task: Task,
}

const HEADER: &str = "** LambdaMOO Database, Format Version ";

// ---- Reading ----

type Res<T> = Result<T, String>;

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    line: usize,
    version: u32,
}

/// Old databases can have Latin-1 text. New ones have UTF-8.
fn text(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.into(),
        Err(_) => b.iter().map(|c| *c as char).collect(),
    }
}

impl<'a> Reader<'a> {
    fn bytes(&mut self) -> Res<&'a [u8]> {
        if self.pos >= self.data.len() {
            return Err("unexpected end of file".into());
        }
        let rest = &self.data[self.pos..];
        let n = rest.iter().position(|c| *c == b'\n').unwrap_or(rest.len());
        self.pos += n + 1;
        self.line += 1;
        Ok(rest[..n].strip_suffix(b"\r").unwrap_or(&rest[..n]))
    }
    fn eof(&self) -> bool {
        self.data[self.pos.min(self.data.len())..].iter().all(u8::is_ascii_whitespace)
    }
    fn string(&mut self) -> Res<String> {
        self.bytes().map(text)
    }
    fn num(&mut self) -> Res<i64> {
        let s = self.string()?;
        s.trim().parse().map_err(|_| format!("bad number \"{s}\""))
    }
    /// The integers on a line, without any other words.
    fn nums(&mut self, want: usize) -> Res<Vec<i64>> {
        let s = self.string()?;
        let v: Vec<i64> = s
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter_map(|w| w.parse().ok())
            .collect();
        if v.len() < want { Err(format!("expected {want} numbers in \"{s}\"")) } else { Ok(v) }
    }
    /// The count in a line such as "3 queued tasks".
    fn count(&mut self, what: &str) -> Res<usize> {
        let s = self.string()?;
        s.trim()
            .strip_suffix(what)
            .and_then(|n| n.trim().parse().ok())
            .ok_or(format!("expected a count of {what}, found \"{s}\""))
    }

    fn var(&mut self) -> Res<Var> {
        let t = self.num()?;
        self.var_of(t)
    }
    fn var_of(&mut self, t: i64) -> Res<Var> {
        Ok(match t {
            -1 if self.version == V_PREHISTORY => Var::None,
            0 => Var::Int(self.num()?),
            1 => Var::Obj(self.num()?),
            2 => Var::str(self.string()?),
            3 => {
                let n = self.num()?;
                Var::Err(ErrCode::from_num(n).ok_or(format!("bad error code {n}"))?)
            }
            4 => {
                let n = self.num()?;
                let mut v = Vec::with_capacity(n.clamp(0, 1 << 16) as usize);
                for _ in 0..n {
                    v.push(self.var()?);
                }
                Var::list(v)
            }
            5 => Var::Clear,
            6 => Var::None,
            7 => Var::Catch(self.num()?),
            8 => Var::Finally(self.num()?),
            9 => {
                let s = self.string()?;
                Var::Float(s.trim().parse().map_err(|_| format!("bad float \"{s}\""))?)
            }
            t => return Err(format!("unknown value type {t}")),
        })
    }

    /// The text of a program, up to the line that has only a period.
    fn program_text(&mut self) -> Res<String> {
        let mut s = String::new();
        loop {
            let l = self.bytes()?;
            if l == b"." {
                return Ok(s);
            }
            s.push_str(&text(l));
            s.push('\n');
        }
    }
    fn program(&mut self, version: u32, what: &str) -> Res<Program> {
        let t = self.program_text()?;
        compile(&t, version).map(|p| p.0).map_err(|e| format!("cannot parse {what}: {e}"))
    }

    fn object(&mut self, id: Obj) -> Res<Option<(Object, Links)>> {
        let s = self.string()?;
        let head = s.strip_prefix('#').ok_or(format!("expected object #{id}, found \"{s}\""))?;
        let (n, rest) = head.split_once(' ').unwrap_or((head, ""));
        if n.trim().parse() != Ok(id) {
            return Err(format!("expected object #{id}, found \"{s}\""));
        }
        if rest.trim() == "recycled" {
            return Ok(None);
        }
        let name = self.string()?.into();
        self.string()?;
        let mut o = Object { name, ..Object::new() };
        o.flags = self.num()? as u32;
        o.owner = self.num()?;
        o.location = self.num()?;
        let mut l = Links { contents: self.num()?, next: self.num()?, child: 0, sibling: 0 };
        o.parent = self.num()?;
        l.child = self.num()?;
        l.sibling = self.num()?;
        for _ in 0..self.num()? {
            o.verbs.push(Verb {
                names: self.string()?.into(),
                owner: self.num()?,
                perms: self.num()? as u32,
                prep: self.num()?,
                program: None,
            });
        }
        for _ in 0..self.num()? {
            o.propdefs.push(self.string()?.into());
        }
        for _ in 0..self.num()? {
            let value = self.var()?;
            o.propvals.push(PropVal { value, owner: self.num()?, perms: self.num()? as u32 });
        }
        Ok(Some((o, l)))
    }

    /// The identity fields of an activation.
    fn identity(&mut self) -> Res<Activation> {
        self.var()?;
        let n = self.nums(9)?;
        for _ in 0..4 {
            self.string()?;
        }
        Ok(Activation {
            prog: Arc::new(Program::empty()),
            env: vec![],
            stack: vec![],
            pc: 0,
            error_pc: 0,
            temp: Var::None,
            this: n[0],
            player: n[3],
            progr: n[5],
            vloc: n[6],
            debug: n[8] != 0,
            verb: self.string()?.into(),
            verbname: self.string()?.into(),
            bi: None,
        })
    }
    fn env(&mut self) -> Res<Vec<(String, Var)>> {
        (0..self.count("variables")?).map(|_| Ok((self.string()?, self.var()?))).collect()
    }

    fn activation(&mut self, vector: i32) -> Res<Activation> {
        let version = if self.version < V_FLOAT {
            self.version
        } else {
            let s = self.string()?;
            s.strip_prefix("language version ")
                .and_then(|v| v.trim().parse().ok())
                .filter(|v| *v <= V_CURRENT)
                .ok_or(format!("bad language version \"{s}\""))?
        };
        let prog = self.program(version, "a suspended task")?;
        let env = self.env()?;
        let mut stack = vec![];
        for _ in 0..self.count("rt_stack slots in use")? {
            stack.push(self.var()?);
        }
        let mut a = self.identity()?;
        a.temp = self.var()?;
        let n = self.nums(2)?;
        let (pc, bi_pc) = (n[0] as usize, n[1] as u8);
        let error_pc = n.get(2).map_or(pc, |x| *x as usize);
        if vector >= prog.forks.len() as i32 {
            return Err(format!("no fork vector {vector} in a suspended task"));
        }
        let bc = prog.vector(vector);
        a.pc = bc.index_of(pc).ok_or(format!("bad program counter {pc}"))?;
        // The error position can be inside an instruction pair that the
        // original folded into one step, so take the nearest one.
        a.error_pc = bc.offsets.partition_point(|o| *o as usize <= error_pc).max(1) - 1;
        if bi_pc != 0 {
            let name = self.string()?;
            let func = bf::lookup(&name).ok_or(format!("unknown builtin {name}"))?;
            let data = self.builtin_data(&name)?;
            // Release 1.8.0p3 saved a wrong value for tail calls.
            let patch = self.version == V_FLOAT
                && bi_pc == 2
                && matches!(data, BiData::None)
                && name != "eval";
            a.bi = Some(BiFrame { func, pc: if patch { 0 } else { bi_pc }, data });
        }
        a.env = order_env(env, &prog);
        a.stack = stack;
        a.prog = Arc::new(prog);
        Ok(a)
    }
    fn builtin_data(&mut self, name: &str) -> Res<BiData> {
        Ok(match name {
            "move" => {
                let n = self.nums(2)?;
                BiData::Move { what: n[0], to: n[1] }
            }
            "create" => BiData::Create(self.nums(1)?[0]),
            "recycle" => BiData::Recycle(self.nums(1)?[0]),
            "call_function" => {
                let s = self.string()?;
                let inner = s
                    .strip_prefix("bf_call_function data: fname = ")
                    .ok_or(format!("bad call_function state \"{s}\""))?;
                let func = bf::lookup(inner).ok_or(format!("unknown builtin {inner}"))?;
                BiData::CallFunction { func, data: Box::new(self.builtin_data(inner)?) }
            }
            _ => BiData::None,
        })
    }

    fn tasks(&mut self) -> Res<Vec<SnapTask>> {
        let mut out = vec![];
        for _ in 0..self.count("clocks")? {
            self.string()?;
        }
        for _ in 0..self.count("queued tasks")? {
            let n = self.nums(4)?;
            let mut a = self.identity()?;
            let env = self.env()?;
            let mut p = self.program(self.version, "a forked task")?;
            p.first_line = n[1].max(1) as u32;
            a.env = order_env(env, &p);
            a.prog = Arc::new(p);
            let task = Task::Forked { id: n[3], act: Box::new(a), vector: MAIN };
            out.push(SnapTask { start: n[2], task });
        }
        if self.eof() {
            return Ok(out);
        }
        for _ in 0..self.count("suspended tasks")? {
            let s = self.string()?;
            let n: Vec<i64> = s.split_whitespace().filter_map(|w| w.parse().ok()).collect();
            let [start, id, ty @ ..] = &n[..] else {
                return Err(format!("bad suspended task header \"{s}\""));
            };
            let value = if let Some(t) = ty.first() { self.var_of(*t)? } else { Var::Int(0) };
            let h = self.nums(3)?;
            let mut vm = Vm::new(*id, h.get(3).map_or(50, |m| *m as usize));
            vm.root_vector = h[1] as i32;
            for i in 0..=h[0] {
                vm.stack.push(self.activation(if i == 0 { vm.root_vector } else { MAIN })?);
            }
            out.push(SnapTask { start: *start, task: Task::Suspended { vm, value } });
        }
        Ok(out)
    }

    fn connections(&mut self) -> Res<Vec<(Obj, Obj)>> {
        if self.eof() {
            return Ok(vec![]);
        }
        let s = self.string()?;
        let listeners = s.trim().ends_with("with listeners");
        let n: usize = s
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
            .ok_or(format!("bad connection count \"{s}\""))?;
        (0..n)
            .map(|_| {
                let v = self.nums(if listeners { 2 } else { 1 })?;
                Ok((v[0], if listeners { v[1] } else { SYSTEM }))
            })
            .collect()
    }
}

struct Links {
    contents: Obj,
    next: Obj,
    child: Obj,
    sibling: Obj,
}

fn compile(src: &str, version: u32) -> Result<(Program, Vec<String>), String> {
    let mut p = parser::parse(src, version, true).map_err(|e| e.join("; "))?;
    let w = std::mem::take(&mut p.warnings);
    Ok((Program::from_parsed(p, version), w))
}

/// Put saved variables in the slots that the program gives them now.
fn order_env(saved: Vec<(String, Var)>, p: &Program) -> Vec<Var> {
    p.names
        .iter()
        .map(|n| {
            let hit = saved.iter().find(|(s, _)| s.eq_ignore_ascii_case(n));
            hit.map_or(Var::None, |(_, v)| v.clone())
        })
        .collect()
}

/// Read a database. The second value is a list of warnings.
pub fn read(data: &[u8]) -> Result<(Snapshot, Vec<String>), String> {
    let mut r = Reader { data, pos: 0, line: 0, version: 0 };
    let mut warnings = vec![];
    let out = read_all(&mut r, &mut warnings);
    out.map(|s| (s, warnings)).map_err(|e| format!("line {}: {e}", r.line))
}

fn read_all(r: &mut Reader, warnings: &mut Vec<String>) -> Res<Snapshot> {
    if r.data.starts_with(b"** ") {
        let s = r.string()?;
        let v = s.strip_prefix(HEADER).and_then(|v| v.split_whitespace().next()?.parse().ok());
        r.version = v
            .filter(|v| *v <= V_CURRENT)
            .ok_or(format!("this is not a LambdaMOO database of version 0 to 4: \"{s}\""))?;
    }
    let (nobjs, nprogs) = (r.num()?, r.num()?);
    r.num()?;
    let mut users = vec![];
    for _ in 0..r.num()? {
        users.push(r.num()?);
    }
    let mut objs = vec![];
    for i in 0..nobjs {
        objs.push(r.object(i).map_err(|e| format!("object #{i}: {e}"))?);
    }
    let mut objects = link(objs, warnings)?;

    // Compile the verbs on all processors.
    let mut sources = vec![];
    for _ in 0..nprogs {
        let s = r.string()?;
        let at = s.strip_prefix('#').and_then(|s| s.split_once(':'));
        let at = at.and_then(|(o, v)| Some((o.parse().ok()?, v.trim().parse().ok()?)));
        let (o, v): (usize, usize) = at.ok_or(format!("bad verb header \"{s}\""))?;
        let ok = objects.get(o).and_then(Option::as_ref).is_some_and(|x| v < x.verbs.len());
        if !ok {
            return Err(format!("no such verb #{o}:{v}"));
        }
        sources.push((o, v, r.program_text()?));
    }
    let version = r.version;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let chunk = sources.len().div_ceil(threads).max(1);
    let programs: Vec<_> = std::thread::scope(|s| {
        let hs: Vec<_> = sources
            .chunks(chunk)
            .map(|c| {
                let work = move || -> Vec<_> {
                    c.iter().map(|(o, v, t)| (*o, *v, compile(t, version))).collect()
                };
                std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(s, work).unwrap()
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    for (o, v, p) in programs {
        let verb = &mut objects[o].as_mut().unwrap().verbs[v];
        let what = format!("#{o}:{}", verb.names.as_str());
        let (p, w) = p.map_err(|e| format!("cannot parse verb {what}: {e}"))?;
        warnings.extend(w.into_iter().map(|w| format!("{what}: {w}")));
        verb.program = Some(Arc::new(p));
    }
    let tasks = r.tasks()?;
    let connections = r.connections()?;
    Ok(Snapshot {
        objects: objects.into_iter().map(|o| o.map(Arc::new)).collect(),
        users,
        tasks,
        connections,
    })
}

/// Turn the linked lists of the file into vectors, and check them.
fn link(objs: Vec<Option<(Object, Links)>>, warnings: &mut Vec<String>) -> Res<Vec<Option<Object>>> {
    let get = |o: Obj| usize::try_from(o).ok().and_then(|i| objs.get(i)).and_then(Option::as_ref);
    let mut lists = vec![];
    for (i, o) in objs.iter().enumerate() {
        let mut chains = (vec![], vec![]);
        if let Some((_, l)) = o {
            let walk = |first: Obj, next: fn(&Links) -> Obj, what: &str| -> Res<Vec<Obj>> {
                let mut v = vec![];
                let mut at = first;
                while let Some((_, l)) = get(at) {
                    v.push(at);
                    if v.len() > objs.len() {
                        return Err(format!("the {what} list of #{i} is a loop"));
                    }
                    at = next(l);
                }
                Ok(v)
            };
            chains = (walk(l.contents, |l| l.next, "contents")?, walk(l.child, |l| l.sibling, "child")?);
        }
        lists.push(chains);
    }
    let valid: Vec<bool> = objs.iter().map(Option::is_some).collect();
    let is_valid = |o: Obj| usize::try_from(o).is_ok_and(|i| valid.get(i) == Some(&true));
    let mut out: Vec<Option<Object>> = objs
        .into_iter()
        .zip(lists)
        .map(|(o, (contents, children))| {
            o.map(|(mut o, _)| {
                o.contents = contents;
                o.children = children;
                o
            })
        })
        .collect();
    for (i, o) in out.iter_mut().enumerate() {
        let Some(o) = o else { continue };
        for (f, what) in [(&mut o.parent, "parent"), (&mut o.location, "location")] {
            if *f != NOTHING && !is_valid(*f) {
                warnings.push(format!("#{i}.{what} was #{f}, which is not valid"));
                *f = NOTHING;
            }
        }
    }
    let id = |i: usize| i as Obj;
    for i in 0..out.len() {
        let Some(o) = &out[i] else { continue };
        let at = |x: Obj| out[x as usize].as_ref().unwrap();
        for c in &o.children {
            if at(*c).parent != id(i) {
                return Err(format!("#{c} is in the child list of #{i}, but has another parent"));
            }
        }
        for c in &o.contents {
            if at(*c).location != id(i) {
                return Err(format!("#{c} is in the contents of #{i}, but has another location"));
            }
        }
        if o.parent != NOTHING && !at(o.parent).children.contains(&id(i)) {
            return Err(format!("#{i} is not in the child list of its parent"));
        }
        if o.location != NOTHING && !at(o.location).contents.contains(&id(i)) {
            return Err(format!("#{i} is not in the contents of its location"));
        }
        // Follow both chains upward to find loops, and count the properties.
        let (mut p, mut l, mut steps, mut props) = (id(i), o.location, 0, 0);
        while p != NOTHING {
            props += at(p).propdefs.len();
            p = at(p).parent;
            steps += 1;
            if steps > out.len() {
                return Err(format!("the ancestors of #{i} are a loop"));
            }
        }
        steps = 0;
        while l != NOTHING {
            l = at(l).location;
            steps += 1;
            if steps > out.len() {
                return Err(format!("the locations of #{i} are a loop"));
            }
        }
        if props != o.propvals.len() {
            return Err(format!("#{i} has {} property values, not {props}", o.propvals.len()));
        }
    }
    Ok(out)
}

pub fn load(path: &Path) -> io::Result<(Snapshot, Vec<String>)> {
    let data = std::fs::read(path)?;
    let bad = |e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path.display()));
    read(&data).map_err(bad)
}

// ---- Writing ----

fn write_var(w: &mut impl Write, v: &Var) -> io::Result<()> {
    writeln!(w, "{}", v.type_code())?;
    match v {
        Var::Clear | Var::None => Ok(()),
        Var::Str(s) => writeln!(w, "{}", s.as_str()),
        Var::Int(n) | Var::Obj(n) | Var::Catch(n) | Var::Finally(n) => writeln!(w, "{n}"),
        Var::Err(e) => writeln!(w, "{}", *e as u8),
        Var::Float(f) => writeln!(w, "{}", fmt_g(*f, 19)),
        Var::List(l) => {
            writeln!(w, "{}", l.len())?;
            l.iter().try_for_each(|v| write_var(w, v))
        }
    }
}
fn write_program(w: &mut impl Write, p: &Program, vector: i32) -> io::Result<()> {
    for l in p.unparse_vector(vector) {
        writeln!(w, "{l}")?;
    }
    writeln!(w, ".")
}
fn write_env(w: &mut impl Write, a: &Activation) -> io::Result<()> {
    writeln!(w, "{} variables", a.env.len())?;
    for (n, v) in a.prog.names.iter().zip(&a.env) {
        writeln!(w, "{}", n.as_str())?;
        write_var(w, v)?;
    }
    Ok(())
}
fn write_identity(w: &mut impl Write, a: &Activation) -> io::Result<()> {
    write_var(w, &Var::Int(-111))?;
    let Activation { this, player, progr, vloc, .. } = a;
    writeln!(w, "{this} -7 -8 {player} -9 {progr} {vloc} -10 {}", a.debug as u32 * VF_DEBUG)?;
    write!(w, "No\nMore\nParse\nInfos\n")?;
    writeln!(w, "{}\n{}", a.verb.as_str(), a.verbname.as_str())
}
fn write_builtin_data(w: &mut impl Write, d: &BiData) -> io::Result<()> {
    match d {
        BiData::None => Ok(()),
        BiData::Move { what, to } => writeln!(w, "bf_move data: what = {what}, where = {to}"),
        BiData::Create(o) => writeln!(w, "bf_create data: oid = {o}"),
        BiData::Recycle(o) => writeln!(w, "bf_recycle data: oid = {o}, cont = 0"),
        BiData::CallFunction { func, data } => {
            writeln!(w, "bf_call_function data: fname = {}", bf::TABLE[*func].name)?;
            write_builtin_data(w, data)
        }
    }
}
fn write_activation(w: &mut impl Write, a: &Activation, vector: i32) -> io::Result<()> {
    writeln!(w, "language version {}", a.prog.version)?;
    write_program(w, &a.prog, MAIN)?;
    write_env(w, a)?;
    writeln!(w, "{} rt_stack slots in use", a.stack.len())?;
    a.stack.iter().try_for_each(|v| write_var(w, v))?;
    write_identity(w, a)?;
    write_var(w, &a.temp)?;
    let off = &a.prog.vector(vector).offsets;
    let bi = a.bi.as_ref().filter(|b| b.pc != 0);
    writeln!(w, "{} {} {}", off[a.pc], bi.map_or(0, |b| b.pc), off[a.error_pc])?;
    if let Some(b) = bi {
        writeln!(w, "{}", bf::TABLE[b.func].name)?;
        write_builtin_data(w, &b.data)?;
    }
    Ok(())
}

impl Snapshot {
    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        writeln!(w, "{HEADER}{V_CURRENT} **")?;
        let objs = || self.objects.iter().enumerate();
        let nprogs: usize =
            objs().flat_map(|(_, o)| o).flat_map(|o| &o.verbs).filter(|v| v.program.is_some()).count();
        writeln!(w, "{}\n{nprogs}\n0\n{}", self.objects.len(), self.users.len())?;
        for u in &self.users {
            writeln!(w, "{u}")?;
        }
        // The file has linked lists. Find the successor of each object.
        let n = self.objects.len();
        let (mut next, mut sibling) = (vec![NOTHING; n], vec![NOTHING; n]);
        for (_, o) in objs() {
            let Some(o) = o else { continue };
            o.contents.windows(2).for_each(|p| next[p[0] as usize] = p[1]);
            o.children.windows(2).for_each(|p| sibling[p[0] as usize] = p[1]);
        }
        let first = |v: &Vec<Obj>| v.first().copied().unwrap_or(NOTHING);
        for (i, o) in objs() {
            let Some(o) = o else {
                writeln!(w, "#{i} recycled")?;
                continue;
            };
            writeln!(w, "#{i}\n{}\n", o.name.as_str())?;
            writeln!(w, "{}\n{}\n{}", o.flags, o.owner, o.location)?;
            writeln!(w, "{}\n{}", first(&o.contents), next[i])?;
            writeln!(w, "{}\n{}\n{}", o.parent, first(&o.children), sibling[i])?;
            writeln!(w, "{}", o.verbs.len())?;
            for v in &o.verbs {
                writeln!(w, "{}\n{}\n{}\n{}", v.names.as_str(), v.owner, v.perms, v.prep)?;
            }
            writeln!(w, "{}", o.propdefs.len())?;
            for p in &o.propdefs {
                writeln!(w, "{}", p.as_str())?;
            }
            writeln!(w, "{}", o.propvals.len())?;
            for p in &o.propvals {
                write_var(w, &p.value)?;
                writeln!(w, "{}\n{}", p.owner, p.perms)?;
            }
        }
        for (i, o) in objs() {
            for (v, verb) in o.iter().flat_map(|o| o.verbs.iter().enumerate()) {
                if let Some(p) = &verb.program {
                    writeln!(w, "#{i}:{v}")?;
                    write_program(w, p, MAIN)?;
                }
            }
        }
        self.write_tasks(w)?;
        writeln!(w, "{} active connections with listeners", self.connections.len())?;
        for (p, l) in &self.connections {
            writeln!(w, "{p} {l}")?;
        }
        w.flush()
    }

    fn write_tasks(&self, w: &mut impl Write) -> io::Result<()> {
        writeln!(w, "0 clocks")?;
        let forked = |t: &&SnapTask| matches!(t.task, Task::Forked { .. });
        let nf = self.tasks.iter().filter(forked).count();
        writeln!(w, "{nf} queued tasks")?;
        for t in &self.tasks {
            if let Task::Forked { id, act, vector } = &t.task {
                writeln!(w, "0 {} {} {id}", act.prog.line(*vector, 0), t.start)?;
                write_identity(w, act)?;
                write_env(w, act)?;
                write_program(w, &act.prog, *vector)?;
            }
        }
        writeln!(w, "{} suspended tasks", self.tasks.len() - nf)?;
        for t in &self.tasks {
            if let Task::Suspended { vm, value } = &t.task {
                write!(w, "{} {} ", t.start, vm.task_id)?;
                write_var(w, value)?;
                writeln!(w, "{} {} 0 {}", vm.stack.len() - 1, vm.root_vector, vm.max_stack)?;
                for (i, a) in vm.stack.iter().enumerate() {
                    write_activation(w, a, vm.vector_of(i))?;
                }
            }
        }
        Ok(())
    }

    /// Write to a temporary file, then replace the database in one step.
    /// The previous version stays as `NAME.bak`. Returns the size in bytes.
    pub fn save(&self, path: &Path) -> io::Result<u64> {
        let with = |ext: &str| {
            let mut n = path.as_os_str().to_owned();
            n.push(ext);
            std::path::PathBuf::from(n)
        };
        let tmp = with(".tmp");
        let f = std::fs::File::create(&tmp)?;
        let mut w = io::BufWriter::with_capacity(1 << 20, f);
        self.write(&mut w)?;
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        let n = f.metadata()?.len();
        if path.exists() {
            let bak = with(".bak");
            let _ = std::fs::remove_file(&bak);
            // A hard link, so that `path` always exists.
            std::fs::hard_link(path, &bak).or_else(|_| std::fs::copy(path, &bak).map(|_| ()))?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(n)
    }
}
