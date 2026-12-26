//! The server state: tasks, connections and the main loop.
//!
//! One thread owns the `World` and runs one task at a time, as LambdaMOO did.
//! The network code runs elsewhere and sends jobs to this thread.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::bf::{self, verbs::eval_activation};
use crate::creds::Creds;
use crate::db::*;
use crate::dbio::{Snapshot, SnapTask};
use crate::parse_cmd::*;
use crate::parser::*;
use crate::program::Program;
use crate::regex::Pattern;
use crate::value::ErrCode::*;
use crate::value::*;
use crate::vm::*;

const FG_TICKS: i64 = 30000;
const BG_TICKS: i64 = 15000;
const FG_SECONDS: i64 = 5;
const BG_SECONDS: i64 = 3;
const MAX_STACK: i64 = 50;
const CONNECT_TIMEOUT: i64 = 300;
const OUT_OF_BAND: &str = "#$#";
pub const MAX_QUEUED_OUTPUT: usize = 65536;
const MAX_QUEUED_INPUT: usize = 65536;
/// The start time of a task that only `resume()` can wake.
pub const FOREVER: i64 = i32::MAX as i64;

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The output side of a connection. The network code implements it.
pub trait ConnOut: Send + Sync {
    /// Send a line. If the queue is full and `flush` is false, return false.
    fn line(&self, s: &str, flush: bool) -> bool;
    fn raw(&self, b: &[u8], flush: bool) -> bool;
    /// Turn the display of typed characters on or off.
    fn echo(&self, on: bool);
    /// Deliver input as raw bytes in `~XX` form, not as lines.
    fn binary(&self, _on: bool) {}
    /// Stop or start reading input.
    fn pause(&self, on: bool);
    fn close(&self);
    fn buffered(&self) -> usize;
}

/// Services that the world asks the network code for.
pub trait Hooks: Send {
    fn log(&mut self, line: &str);
    /// Open a listening point. Returns the canonical description and a name.
    fn listen(&mut self, oid: Obj, desc: &Var, print: bool) -> Result<(Var, String), ErrCode>;
    fn unlisten(&mut self, desc: &Var);
    /// Start an outbound connection, then call `World::outbound_ready`.
    fn connect(&mut self, task_id: i64, host: &str, port: u16);
}

/// A piece of work for the world thread.
pub type Job = Box<dyn FnOnce(&mut World) + Send>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskEnd {
    Finished,
    Aborted,
}
/// Called when the task that a command started ends.
pub type Done = Box<dyn FnOnce(TaskEnd) + Send>;

/// How a builtin asks for its task to be suspended.
#[derive(Clone, Debug)]
pub enum Suspend {
    Seconds(i64),
    Forever,
    Read(Obj),
    Connect(String, u16),
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub db_path: std::path::PathBuf,
    /// Make 2-character-salt DES hashes, as LambdaMOO did.
    pub classic_crypt: bool,
    /// Permit `open_network_connection()`.
    pub outbound: bool,
}

pub struct Conn {
    pub id: u64,
    pub player: Obj,
    pub listener: Obj,
    pub name: String,
    pub connected_at: Option<i64>,
    pub last_activity: i64,
    pub closing: bool,
    pub outbound: bool,
    pub binary: bool,
    pub echo: bool,
    pub print: bool,
    pub out: Arc<dyn ConnOut>,
}

pub struct Listener {
    pub oid: Obj,
    pub desc: Var,
    pub print: bool,
    pub name: String,
}

/// A forked or suspended task.
#[derive(Clone)]
pub enum Task {
    Forked { id: i64, act: Box<Activation>, vector: i32 },
    Suspended { vm: Vm, value: Var },
}
struct BgTask {
    start: i64,
    task: Task,
}
impl Task {
    pub fn id(&self) -> i64 {
        match self {
            Task::Forked { id, .. } => *id,
            Task::Suspended { vm, .. } => vm.task_id,
        }
    }
    fn progr(&self) -> Obj {
        match self {
            Task::Forked { act, .. } => act.progr,
            Task::Suspended { vm, .. } => vm.progr(),
        }
    }
    fn describe(&self, start: Var) -> Var {
        let (a, line) = match self {
            Task::Forked { act, vector, .. } => (&**act, act.prog.line(*vector, 0)),
            Task::Suspended { vm, .. } => (vm.top(), vm.top_line()),
        };
        describe(self.id(), start, a, line, self.progr())
    }
}
fn describe(id: i64, start: Var, a: &Activation, line: i64, owner: Obj) -> Var {
    Var::list(vec![
        Var::Int(id),
        start,
        Var::Int(0),
        Var::Int(BG_TICKS),
        Var::Obj(owner),
        Var::Obj(a.vloc),
        Var::Str(a.verbname.clone()),
        Var::Int(line),
        Var::Obj(a.this),
    ])
}

struct Input {
    line: String,
    done: Option<Done>,
}

struct Programming {
    obj: Obj,
    verb: String,
    text: String,
}

/// The tasks of one player or of one connection that is not logged in.
#[derive(Default)]
struct Queue {
    connected: bool,
    handler: Obj,
    input: VecDeque<Input>,
    input_len: usize,
    paused: bool,
    last_input_task: i64,
    bg: VecDeque<BgTask>,
    /// Seconds of use, which orders the active queues. `None` when idle.
    usage: Option<i64>,
    /// Tasks in `bg` and in the waiting list.
    num_bg: usize,
    hold_input: bool,
    prefix: String,
    suffix: String,
    flush_cmd: String,
    programming: Option<Programming>,
    reading: Option<Vm>,
}
impl Queue {
    fn out_of_input(&self) -> bool {
        !self.connected && self.input.is_empty()
    }
}

pub struct World {
    pub db: Db,
    pub opts: Options,
    pub creds: Arc<Mutex<Creds>>,
    pub conns: Vec<Conn>,
    pub listeners: Vec<Listener>,
    pub null_program: Arc<Program>,
    pub shutdown: Option<String>,
    pub checkpoint_wanted: bool,
    pub patterns: Vec<(MStr, bool, Pattern)>,
    pub protected: Vec<bool>,

    // State of the task that runs now.
    pub ticks: i64,
    pub deadline: Instant,
    pub killed: bool,
    pub result: Var,
    pub handler: Option<(&'static str, Var)>,

    queues: HashMap<Obj, Queue>,
    active: VecDeque<Obj>,
    waiting: VecDeque<BgTask>,
    /// Tasks that wait for the network code.
    external: HashMap<i64, Vm>,
    watchers: HashMap<i64, Done>,
    next_conn: Obj,
    next_id: u64,
    hooks: Box<dyn Hooks>,
    rng: [u64; 4],
    jobs: (Sender<Job>, Option<Receiver<Job>>),
    saving: Option<JoinHandle<()>>,
    next_checkpoint: Instant,
    /// Output for players without a connection, when something collects it.
    pub stray: Option<Vec<String>>,
    old_conns: Vec<(Obj, Obj)>,
}

impl World {
    pub fn new(
        snap: Snapshot,
        opts: Options,
        creds: Arc<Mutex<Creds>>,
        hooks: Box<dyn Hooks>,
    ) -> World {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).expect("random numbers from the system");
        let mut rng = [1u64; 4];
        for (r, s) in rng.iter_mut().zip(seed.chunks(8)) {
            *r = u64::from_le_bytes(s.try_into().unwrap()) | 1;
        }
        let (tx, rx) = channel();
        let mut w = World {
            db: Db::new(snap.objects, snap.users),
            opts,
            creds,
            conns: vec![],
            listeners: vec![],
            null_program: Arc::new(Program::empty()),
            shutdown: None,
            checkpoint_wanted: false,
            patterns: vec![],
            protected: vec![false; bf::TABLE.len()],
            ticks: 0,
            deadline: Instant::now(),
            killed: false,
            result: Var::Int(0),
            handler: None,
            queues: HashMap::new(),
            active: VecDeque::new(),
            waiting: VecDeque::new(),
            external: HashMap::new(),
            watchers: HashMap::new(),
            next_conn: NOTHING - 1,
            next_id: 1,
            hooks,
            rng,
            jobs: (tx, Some(rx)),
            saving: None,
            next_checkpoint: Instant::now() + Duration::from_secs(3600),
            stray: None,
            old_conns: snap.connections,
        };
        for t in snap.tasks {
            w.enqueue_waiting(BgTask { start: t.start, task: t.task });
        }
        w.load_server_options();
        w
    }

    /// A handle that sends jobs to the world thread.
    pub fn sender(&self) -> Sender<Job> {
        self.jobs.0.clone()
    }
    pub fn log(&mut self, s: &str) {
        self.hooks.log(s);
    }
    /// A number from 0 up to, but not including, `n`.
    pub fn random(&mut self, n: u64) -> u64 {
        let limit = u64::MAX - u64::MAX % n;
        loop {
            // xoshiro256**
            let s = &mut self.rng;
            let r = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
            let t = s[1] << 17;
            s[2] ^= s[0];
            s[3] ^= s[1];
            s[1] ^= s[2];
            s[0] ^= s[3];
            s[2] ^= t;
            s[3] = s[3].rotate_left(45);
            if r < limit {
                return r % n;
            }
        }
    }
    pub fn name_and_number(&self, o: Obj) -> String {
        match self.db.get(o) {
            Some(x) => format!("{} (#{o})", x.name.as_str()),
            None => format!("#{o}"),
        }
    }
    pub fn forget_credentials(&mut self, o: Obj) {
        self.creds.lock().unwrap().forget(o);
    }
    pub fn renumber_credentials(&mut self, old: Obj, new: Obj) {
        self.creds.lock().unwrap().renumber(old, new);
    }

    // ---- Server options ----

    fn option_on(&self, o: Obj, name: &str) -> Option<Var> {
        let opts = self.db.read(o, "server_options").or_else(|| self.db.read(SYSTEM, "server_options"));
        match opts {
            Some(Var::Obj(x)) => self.db.read(x, name),
            _ => None,
        }
    }
    pub fn flag_option(&self, name: &str) -> bool {
        self.option_on(SYSTEM, name).is_some_and(|v| v.is_true())
    }
    fn int_option(&self, name: &str, default: i64) -> i64 {
        match self.option_on(SYSTEM, name) {
            Some(Var::Int(n)) => n,
            _ => default,
        }
    }
    pub fn load_server_options(&mut self) {
        for (i, d) in bf::TABLE.iter().enumerate() {
            self.protected[i] = self.flag_option(&format!("protect_{}", d.name));
        }
    }

    // ---- Running tasks ----

    fn new_task_id(&mut self) -> i64 {
        self.random(i32::MAX as u64) as i64 + 1
    }

    /// Run a VM until it stops, then report an uncaught error.
    fn interpret(
        &mut self,
        mut vm: Vm,
        raise: Option<ErrCode>,
        fg: bool,
        db_trace: bool,
    ) -> (Outcome, Var) {
        let (tn, t, sn, s) = if fg {
            ("fg_ticks", FG_TICKS, "fg_seconds", FG_SECONDS)
        } else {
            ("bg_ticks", BG_TICKS, "bg_seconds", BG_SECONDS)
        };
        self.ticks = self.int_option(tn, t).max(100);
        let secs = self.int_option(sn, s).clamp(1, 3600);
        self.deadline = Instant::now() + Duration::from_secs(secs as u64);
        self.killed = false;
        self.handler = None;
        let (player, id) = (vm.stack[0].player, vm.task_id);
        let outcome = self.run(&mut vm, raise);
        let result = std::mem::take(&mut self.result);
        if let (Outcome::Aborted, Some((name, args))) = (outcome, self.handler.take()) {
            let trace = match &args {
                Var::List(l) => l.last().cloned(),
                _ => None,
            };
            let mut handled = false;
            if db_trace {
                if let Some(r) = self.db.find_callable(SYSTEM, &name.into()) {
                    let vm = self.server_vm(id, SYSTEM, name, args, r, player, "");
                    let (o, v) = self.interpret(vm, None, true, false);
                    handled = o == Outcome::Blocked || (o == Outcome::Done && v.is_true());
                }
            }
            if let (false, Some(Var::List(t))) = (handled, trace) {
                for l in t.iter() {
                    self.notify(player, &l.to_text());
                }
            }
        }
        if outcome != Outcome::Blocked {
            if let Some(d) = self.watchers.remove(&id) {
                d(end_of(outcome));
            }
        }
        (outcome, result)
    }

    /// A VM whose first activation is a verb that the server calls.
    #[allow(clippy::too_many_arguments)]
    fn server_vm(
        &mut self,
        id: i64,
        this: Obj,
        verb: &str,
        args: Var,
        r: VerbRef,
        player: Obj,
        argstr: &str,
    ) -> Vm {
        let v = self.db.verb(r);
        let prog = v.program.clone().unwrap_or_else(|| self.null_program.clone());
        let mut env = new_env(&prog);
        env[SLOT_PLAYER] = Var::Obj(player);
        env[SLOT_CALLER] = Var::Obj(NOTHING);
        env[SLOT_THIS] = Var::Obj(this);
        env[SLOT_DOBJ] = Var::Obj(NOTHING);
        env[SLOT_IOBJ] = Var::Obj(NOTHING);
        for s in [SLOT_DOBJSTR, SLOT_IOBJSTR, SLOT_PREPSTR] {
            env[s] = Var::str("");
        }
        env[SLOT_ARGSTR] = Var::str(argstr);
        env[SLOT_VERB] = Var::str(verb);
        env[SLOT_ARGS] = args;
        let act = self.root_activation(r, env, this, player, verb.into());
        let mut vm = Vm::new(id, self.stack_limit());
        vm.stack.push(act);
        vm
    }
    fn root_activation(
        &self,
        r: VerbRef,
        env: Vec<Var>,
        this: Obj,
        player: Obj,
        verb: MStr,
    ) -> Activation {
        let v = self.db.verb(r);
        Activation {
            prog: v.program.clone().unwrap_or_else(|| self.null_program.clone()),
            env,
            stack: vec![],
            pc: 0,
            error_pc: 0,
            temp: Var::None,
            this,
            player,
            progr: v.owner,
            vloc: r.0,
            verb,
            verbname: v.names.clone(),
            debug: v.flags() & VF_DEBUG != 0,
            bi: None,
        }
    }
    fn stack_limit(&self) -> usize {
        self.int_option("max_stack_depth", MAX_STACK).clamp(MAX_STACK, 100_000) as usize
    }

    /// Call a verb from the server. A missing verb gives zero.
    fn server_task(
        &mut self,
        player: Obj,
        what: Obj,
        verb: &str,
        args: Var,
        argstr: &str,
    ) -> (Outcome, Var, i64) {
        let id = self.new_task_id();
        if let Some(q) = self.queues.get_mut(&player) {
            if verb.starts_with("do_") && verb != "do_out_of_band_command" {
                q.last_input_task = id;
            }
        }
        match self.db.find_callable(what, &verb.into()) {
            Some(r) => {
                let vm = self.server_vm(id, what, verb, args, r, player, argstr);
                let (o, v) = self.interpret(vm, None, true, true);
                (o, v, id)
            }
            None => (Outcome::Done, Var::Int(0), id),
        }
    }
    fn call_notifier(&mut self, player: Obj, handler: Obj, verb: &str) {
        self.server_task(player, handler, verb, Var::list(vec![Var::Obj(player)]), "");
    }

    /// Run code as a player, with the player's own permissions.
    pub fn eval_as(&mut self, player: Obj, code: &str) -> Result<(Outcome, Var, i64), Vec<String>> {
        let prog = Program::compile(code)?;
        let id = self.new_task_id();
        let mut vm = Vm::new(id, self.stack_limit());
        vm.stack.push(eval_activation(prog, player, NOTHING, player, "Input to EVAL"));
        let (o, v) = self.interpret(vm, None, true, true);
        Ok((o, v, id))
    }

    /// Call `done` when a suspended task ends.
    pub fn watch(&mut self, id: i64, done: Done) {
        self.watchers.insert(id, done);
    }

    // ---- Suspended and forked tasks ----

    pub fn suspend_task(&mut self, vm: &mut Vm, s: Suspend) -> Result<(), ErrCode> {
        let take = |vm: &mut Vm| std::mem::replace(vm, Vm::new(0, 0));
        match s {
            Suspend::Read(who) => {
                let q = self.queues.get_mut(&who).ok_or(E_INVARG)?;
                if q.reading.is_some() || q.out_of_input() {
                    return Err(E_INVARG);
                }
                q.reading = Some(take(vm));
                if !q.input.is_empty() {
                    self.activate(who);
                }
            }
            Suspend::Connect(host, port) => {
                self.hooks.connect(vm.task_id, &host, port);
                let vm = take(vm);
                self.external.insert(vm.task_id, vm);
            }
            Suspend::Seconds(_) | Suspend::Forever => {
                self.check_task_limit(vm.progr())?;
                let start = match s {
                    Suspend::Seconds(n) => now().saturating_add(n).min(FOREVER),
                    _ => FOREVER,
                };
                let task = Task::Suspended { vm: take(vm), value: Var::Int(0) };
                self.enqueue_waiting(BgTask { start, task });
            }
        }
        Ok(())
    }
    pub fn fork_task(
        &mut self,
        a: &mut Activation,
        vector: i32,
        after: i64,
        id_slot: Option<usize>,
    ) -> Result<(), ErrCode> {
        self.check_task_limit(a.progr)?;
        let id = self.new_task_id();
        if let Some(s) = id_slot {
            a.env[s] = Var::Int(id);
        }
        let act = Activation {
            prog: a.prog.clone(),
            env: a.env.clone(),
            stack: vec![],
            pc: 0,
            error_pc: 0,
            temp: Var::None,
            verb: a.verb.clone(),
            verbname: a.verbname.clone(),
            bi: None,
            ..*a
        };
        let task = Task::Forked { id, act: Box::new(act), vector };
        self.enqueue_waiting(BgTask { start: now().saturating_add(after), task });
        Ok(())
    }
    fn check_task_limit(&self, who: Obj) -> Result<(), ErrCode> {
        let mut limit = match self.db.read(who, "queued_task_limit") {
            Some(Var::Int(n)) => n,
            _ => -1,
        };
        if limit < 0 {
            limit = self.int_option("queued_task_limit", -1);
        }
        if limit >= 0 && self.queue_length(who) as i64 >= limit { Err(E_QUOTA) } else { Ok(()) }
    }
    fn enqueue_waiting(&mut self, t: BgTask) {
        self.queue(t.task.progr()).num_bg += 1;
        let at = self.waiting.partition_point(|x| x.start <= t.start);
        self.waiting.insert(at, t);
    }

    fn queue(&mut self, who: Obj) -> &mut Queue {
        if !self.queues.contains_key(&who) {
            let flush_cmd = match self.option_on(SYSTEM, "default_flush_command") {
                Some(Var::Str(s)) => s.to_string(),
                Some(_) => String::new(),
                None => ".flush".into(),
            };
            self.queues.insert(who, Queue { flush_cmd, ..Queue::default() });
        }
        self.queues.get_mut(&who).unwrap()
    }
    /// Put a queue in the active list, at the front of its usage level.
    fn activate(&mut self, who: Obj) {
        let front = self.active.front().and_then(|o| self.queues[o].usage).unwrap_or(0);
        let q = self.queue(who);
        if q.usage.is_none() {
            q.usage = Some(front);
            self.insert_active(who);
        }
    }
    fn insert_active(&mut self, who: Obj) {
        let u = self.queues[&who].usage;
        let at = self
            .active
            .iter()
            .position(|o| self.queues[o].usage > u)
            .unwrap_or(self.active.len());
        self.active.insert(at, who);
    }
    fn free_if_unused(&mut self, who: Obj) {
        if let Some(q) = self.queues.get(&who) {
            if q.usage.is_none() && q.out_of_input() && q.num_bg == 0 && q.reading.is_none() {
                self.queues.remove(&who);
            }
        }
    }

    pub fn queue_owners(&self) -> Vec<Obj> {
        let mut v: Vec<Obj> = self.queues.keys().copied().collect();
        v.sort_unstable();
        v
    }
    pub fn queue_length(&self, who: Obj) -> usize {
        self.queues.get(&who).map_or(0, |q| q.num_bg)
    }
    pub fn delimiters(&self, who: Obj) -> Option<(String, String)> {
        let q = self.queues.get(&who).filter(|q| q.connected)?;
        Some((q.prefix.clone(), q.suffix.clone()))
    }
    /// True if a task waits for this player to type a line.
    pub fn is_reading(&self, who: Obj) -> bool {
        self.queues.get(&who).is_some_and(|q| q.reading.is_some())
    }
    pub fn last_input_task(&self, who: Obj) -> i64 {
        self.queues.get(&who).map_or(0, |q| q.last_input_task)
    }

    pub fn queued_tasks(&self, who: Obj) -> Var {
        let all = self.db.is_wizard(who);
        let mut out = vec![];
        let mut owners = self.queue_owners();
        owners.sort_by_key(|o| self.queues[o].usage.is_some());
        for o in owners {
            let q = &self.queues[&o];
            if let Some(vm) = q.reading.as_ref().filter(|_| all || o == who) {
                out.push(describe(vm.task_id, Var::Int(-1), vm.top(), vm.top_line(), o));
            }
            for t in q.bg.iter().filter(|t| all || t.task.progr() == who) {
                out.push(t.task.describe(Var::Int(t.start)));
            }
        }
        for t in self.waiting.iter().filter(|t| all || t.task.progr() == who) {
            out.push(t.task.describe(Var::Int(t.start)));
        }
        for vm in self.external.values().filter(|vm| all || vm.progr() == who) {
            let line = vm.top_line();
            out.push(describe(vm.task_id, Var::str("connecting"), vm.top(), line, vm.progr()));
        }
        Var::list(out)
    }
    pub fn find_suspended(&self, id: i64) -> Option<&Vm> {
        let bg = self.waiting.iter().chain(self.queues.values().flat_map(|q| &q.bg));
        bg.filter_map(|t| if let Task::Suspended { vm, .. } = &t.task { Some(vm) } else { None })
            .chain(self.queues.values().filter_map(|q| q.reading.as_ref()))
            .chain(self.external.values())
            .find(|vm| vm.task_id == id)
    }

    pub fn kill_task(&mut self, id: i64, who: Obj) -> Result<(), ErrCode> {
        let wiz = self.db.is_wizard(who);
        let may = |owner: Obj| if wiz || owner == who { Ok(()) } else { Err(E_PERM) };
        if let Some(i) = self.waiting.iter().position(|t| t.task.id() == id) {
            let owner = self.waiting[i].task.progr();
            may(owner)?;
            self.waiting.remove(i);
            self.queue(owner).num_bg -= 1;
            self.free_if_unused(owner);
        } else if let Some(vm) = self.external.get(&id) {
            may(vm.progr())?;
            self.external.remove(&id);
        } else {
            let is_reading = |q: &Queue| q.reading.as_ref().is_some_and(|v| v.task_id == id);
            let (owner, q) = self
                .queues
                .iter_mut()
                .find(|(_, q)| is_reading(q) || q.bg.iter().any(|t| t.task.id() == id))
                .ok_or(E_INVARG)?;
            let owner = *owner;
            may(owner)?;
            if is_reading(q) {
                q.reading = None;
            } else {
                q.bg.retain(|t| t.task.id() != id);
                q.num_bg -= 1;
            }
        }
        self.watchers.remove(&id);
        Ok(())
    }

    pub fn resume_task(&mut self, id: i64, v: Var, who: Obj) -> Result<(), ErrCode> {
        let wiz = self.db.is_wizard(who);
        let is_it = |t: &BgTask| matches!(&t.task, Task::Suspended { vm, .. } if vm.task_id == id);
        if let Some(i) = self.waiting.iter().position(is_it) {
            let owner = self.waiting[i].task.progr();
            if !wiz && who != owner {
                return Err(E_PERM);
            }
            let mut t = self.waiting.remove(i).unwrap();
            t.start = now();
            if let Task::Suspended { value, .. } = &mut t.task {
                *value = v;
            }
            self.activate(owner);
            self.queue(owner).bg.push_back(t);
            return Ok(());
        }
        for (owner, q) in &mut self.queues {
            if let Some(t) = q.bg.iter_mut().find(|t| is_it(t)) {
                if !wiz && who != *owner {
                    return Err(E_PERM);
                }
                if let Task::Suspended { value, .. } = &mut t.task {
                    *value = v;
                }
                return Ok(());
            }
        }
        Err(E_INVARG)
    }

    /// Make a task ready to run now, with a value from outside.
    fn make_ready(&mut self, vm: Vm, value: Var) {
        let owner = vm.progr();
        self.activate(owner);
        let q = self.queue(owner);
        q.num_bg += 1;
        q.bg.push_back(BgTask { start: 0, task: Task::Suspended { vm, value } });
    }

    fn resume_vm(&mut self, mut vm: Vm, v: Var) {
        let raise = if let Var::Err(e) = v {
            Some(e)
        } else {
            vm.stack.last_mut().unwrap().stack.push(v);
            None
        };
        self.interpret(vm, raise, false, true);
    }

    // ---- Input ----

    pub fn enqueue_input(&mut self, who: Obj, line: String, front: bool, done: Option<Done>) {
        let q = self.queue(who);
        q.input_len += line.len();
        let i = Input { line, done };
        if front {
            q.input.push_front(i);
        } else {
            q.input.push_back(i);
        }
        let go = !q.hold_input || q.reading.is_some();
        if !q.paused && q.connected && q.input_len > MAX_QUEUED_INPUT {
            q.paused = true;
            self.pause_input(who, true);
        }
        if go {
            self.activate(who);
        }
    }
    fn dequeue_input(&mut self, who: Obj) -> Option<Input> {
        let q = self.queues.get_mut(&who)?;
        let i = q.input.pop_front()?;
        q.input_len -= i.line.len();
        if q.paused && q.input_len < MAX_QUEUED_INPUT / 2 {
            q.paused = false;
            self.pause_input(who, false);
        }
        Some(i)
    }
    fn pause_input(&self, who: Obj, on: bool) {
        if let Some(c) = self.conn(who) {
            c.out.pause(on);
        }
    }
    pub fn read_now(&mut self, who: Obj) -> Result<Var, ErrCode> {
        if self.queues.get(&who).is_none_or(Queue::out_of_input) {
            return Err(E_INVARG);
        }
        Ok(self.dequeue_input(who).map_or(Var::Int(0), |i| Var::str(i.line)))
    }
    pub fn flush_input(&mut self, who: Obj, show: bool) {
        let any = self.queues.get(&who).is_some_and(|q| !q.input.is_empty());
        if any && show {
            self.notify(who, ">> Flushing the following pending input:");
        }
        while let Some(i) = self.dequeue_input(who) {
            if show {
                self.notify(who, &format!(">>     {}", i.line));
            }
        }
        if show {
            let m = if any { ">> (Done flushing)" } else { ">> No pending input to flush..." };
            self.notify(who, m);
        }
    }

    /// Run one ready task. Returns false if there is none.
    pub fn run_ready_task(&mut self) -> bool {
        let t = now();
        while self.waiting.front().is_some_and(|w| w.start <= t) {
            let w = self.waiting.pop_front().unwrap();
            let owner = w.task.progr();
            self.activate(owner);
            self.queue(owner).bg.push_back(w);
        }
        while let Some(&who) = self.active.front() {
            let start = now();
            let ran = self.run_from(who);
            // A login changes the number of the queue, and moves its place.
            let who = if self.active.front() == Some(&who) || self.active.is_empty() {
                who
            } else {
                self.active.front().copied().unwrap()
            };
            self.active.pop_front();
            let Some(q) = self.queues.get_mut(&who) else { continue };
            if ran {
                q.usage = Some(q.usage.unwrap_or(0) + now() - start);
                self.insert_active(who);
                return true;
            }
            q.usage = None;
            self.free_if_unused(who);
        }
        false
    }
    /// Run the first task of a queue.
    fn run_from(&mut self, who: Obj) -> bool {
        let q = self.queues.get_mut(&who).unwrap();
        if q.reading.is_some() && q.out_of_input() {
            let vm = q.reading.take().unwrap();
            self.resume_vm(vm, Var::Err(E_INVARG));
            return true;
        }
        loop {
            let q = self.queues.get_mut(&who).unwrap();
            let hold = q.hold_input && q.reading.is_none();
            if !hold {
                if let Some(i) = self.dequeue_input(who) {
                    if self.run_input(who, i) {
                        return true;
                    }
                    continue;
                }
            }
            let q = self.queues.get_mut(&who).unwrap();
            let Some(t) = q.bg.pop_front() else { return false };
            q.num_bg -= 1;
            match t.task {
                Task::Forked { id, act, vector } => {
                    let mut vm = Vm::new(id, self.stack_limit());
                    vm.root_vector = vector;
                    vm.stack.push(*act);
                    self.interpret(vm, None, false, true);
                }
                Task::Suspended { vm, value } => self.resume_vm(vm, value),
            }
            return true;
        }
    }
    fn run_input(&mut self, who: Obj, i: Input) -> bool {
        let Input { line, done } = i;
        if line.starts_with(OUT_OF_BAND) {
            let h = self.queues[&who].handler;
            self.server_task(who, h, "do_out_of_band_command", word_list(&line), &line);
            finish(done, TaskEnd::Finished);
            return true;
        }
        if let Some(vm) = self.queues.get_mut(&who).unwrap().reading.take() {
            let id = vm.task_id;
            self.resume_vm(vm, Var::str(line));
            if let Some(d) = done {
                // The line belongs to the task that read it.
                if self.is_queued(id) { self.watch(id, d) } else { d(TaskEnd::Finished) }
            }
            return true;
        }
        let (outcome, id) = if who >= 0 {
            match self.do_command(who, &line) {
                Some(r) => r,
                None => {
                    finish(done, TaskEnd::Finished);
                    return false;
                }
            }
        } else {
            self.do_login(who, &line)
        };
        match done {
            Some(d) if outcome == Outcome::Blocked => self.watch(id, d),
            d => finish(d, end_of(outcome)),
        }
        true
    }
    fn is_queued(&self, id: i64) -> bool {
        self.find_suspended(id).is_some()
    }

    /// Returns `None` if there was nothing to run.
    fn do_command(&mut self, who: Obj, line: &str) -> Option<(Outcome, i64)> {
        let q = self.queues.get_mut(&who).unwrap();
        if let Some(p) = &mut q.programming {
            if line == "." {
                let p = q.programming.take().unwrap();
                self.end_programming(who, p);
            } else {
                p.text.push_str(line);
                p.text.push('\n');
            }
            return Some((Outcome::Done, 0));
        }
        let c = parse_command(&self.db, line, who)?;
        if self.db.is_programmer(who) && verb_match(".pr*ogram", &c.verb) {
            match &c.args {
                Var::List(a) if a.len() == 1 => self.start_programming(who, &a[0].to_text()),
                _ => self.notify(who, "Usage:  .program object:verb"),
            }
            return Some((Outcome::Done, 0));
        }
        let q = self.queues.get_mut(&who).unwrap();
        match c.verb.as_str() {
            "PREFIX" | "OUTPUTPREFIX" => {
                q.prefix = c.argstr.to_string();
                return Some((Outcome::Done, 0));
            }
            "SUFFIX" | "OUTPUTSUFFIX" => {
                q.suffix = c.argstr.to_string();
                return Some((Outcome::Done, 0));
            }
            _ => {}
        }
        let handler = q.handler;
        if !q.prefix.is_empty() {
            let p = q.prefix.clone();
            self.notify(who, &p);
        }
        let (o, v, id) = self.server_task(who, handler, "do_command", word_list(line), line);
        let mut outcome = o;
        if o == Outcome::Done && !v.is_true() {
            match self.find_command(who, &c) {
                Some((this, r)) => {
                    let mut env = new_env(self.db.verb(r).program.as_ref().unwrap_or(&self.null_program));
                    env[SLOT_PLAYER] = Var::Obj(who);
                    env[SLOT_CALLER] = Var::Obj(who);
                    env[SLOT_THIS] = Var::Obj(this);
                    env[SLOT_DOBJ] = Var::Obj(c.dobj);
                    env[SLOT_IOBJ] = Var::Obj(c.iobj);
                    env[SLOT_DOBJSTR] = Var::Str(c.dobjstr);
                    env[SLOT_IOBJSTR] = Var::Str(c.iobjstr);
                    env[SLOT_ARGSTR] = Var::Str(c.argstr);
                    env[SLOT_PREPSTR] = Var::Str(c.prepstr);
                    env[SLOT_VERB] = Var::Str(c.verb.clone());
                    env[SLOT_ARGS] = c.args;
                    let mut vm = Vm::new(id, self.stack_limit());
                    vm.stack.push(self.root_activation(r, env, this, who, c.verb));
                    outcome = self.interpret(vm, None, true, true).0;
                }
                None => {
                    self.notify(who, "I couldn't understand that.");
                    if let Some(q) = self.queues.get_mut(&who) {
                        q.last_input_task = 0;
                    }
                }
            }
        }
        if let Some(q) = self.queues.get(&who) {
            if !q.suffix.is_empty() {
                let s = q.suffix.clone();
                self.notify(who, &s);
            }
        }
        Some((outcome, id))
    }
    fn find_command(&mut self, who: Obj, c: &Command) -> Option<(Obj, VerbRef)> {
        let location = self.db.get(who).map_or(NOTHING, |x| x.location);
        for o in [who, location, c.dobj, c.iobj] {
            if !self.db.valid(o) {
                continue;
            }
            let spec = |x: Obj| {
                if x == o {
                    ASPEC_THIS
                } else if x == NOTHING {
                    ASPEC_NONE
                } else {
                    ASPEC_ANY
                }
            };
            if let Some(r) = self.db.find_command(o, &c.verb, spec(c.dobj), c.prep, spec(c.iobj)) {
                return Some((o, r));
            }
        }
        if !self.db.valid(location) {
            return None;
        }
        self.db.find_callable(location, &"huh".into()).map(|r| (location, r))
    }

    /// Look up an `object:verb` reference for `.program`.
    pub fn verb_to_program(&self, who: Obj, spec: &str) -> Result<(VerbRef, Obj, String), String> {
        let (obj, verb) = spec
            .split_once(':')
            .filter(|(_, v)| !v.is_empty())
            .ok_or("You must specify a verb; use the format object:verb.")?;
        let o = match obj.strip_prefix('$') {
            Some(n) => match self.db.read(SYSTEM, n) {
                Some(Var::Obj(o)) => o,
                _ => NOTHING,
            },
            None => match_object(&self.db, who, obj),
        };
        if !self.db.valid(o) {
            return Err(match o {
                FAILED_MATCH => format!("I don't see \"{obj}\" here."),
                AMBIGUOUS => format!("I don't know which \"{obj}\" you mean."),
                _ => format!("\"{obj}\" is not a valid object."),
            });
        }
        let r = self
            .described_verb(o, &Var::str(verb))
            .ok_or("That object does not have that verb definition.")?;
        if !self.db.verb_allows(r, who, VF_WRITE)
            || (self.flag_option("protect_set_verb_code") && !self.db.is_wizard(who))
        {
            return Err("Permission denied.".into());
        }
        Ok((r, o, verb.into()))
    }
    fn start_programming(&mut self, who: Obj, spec: &str) {
        match self.verb_to_program(who, spec) {
            Err(m) => self.notify(who, &m),
            Ok((r, o, verb)) => {
                let m = format!(
                    "Now programming {}:{}.  Use \".\" to end.",
                    self.db.obj(o).name.as_str(),
                    self.db.verb(r).names.as_str()
                );
                self.notify(who, &m);
                self.queue(who).programming =
                    Some(Programming { obj: r.0, verb, text: String::new() });
            }
        }
    }
    fn end_programming(&mut self, who: Obj, p: Programming) {
        if !self.db.valid(p.obj) {
            return self.notify(who, "That object appears to have disappeared ...");
        }
        let Some(r) = self.described_verb(p.obj, &Var::str(p.verb)) else {
            return self.notify(who, "That verb appears to have disappeared ...");
        };
        // The original did not check this again, so a player could keep the
        // right to change a verb after losing it.
        if !self.db.is_programmer(who) || !self.db.verb_allows(r, who, VF_WRITE) {
            return self.notify(who, "Permission denied.");
        }
        match Program::compile(&p.text) {
            Ok(prog) => {
                self.db.verb_mut(r).program = Some(Arc::new(prog));
                self.notify(who, "0 error(s).");
                self.notify(who, "Verb programmed.");
            }
            Err(e) => {
                e.iter().for_each(|m| self.notify(who, m));
                self.notify(who, &format!("{} error(s).", e.len()));
                self.notify(who, "Verb not programmed.");
            }
        }
    }

    // ---- Connections ----

    pub fn conn(&self, who: Obj) -> Option<&Conn> {
        self.conns.iter().find(|c| c.player == who)
    }
    fn conn_mut(&mut self, who: Obj) -> Option<&mut Conn> {
        self.conns.iter_mut().find(|c| c.player == who)
    }
    /// The connection, unless the server is about to close it.
    pub fn live_conn(&self, who: Obj) -> Option<&Conn> {
        self.conn(who).filter(|c| !c.closing)
    }
    pub fn player_of(&self, id: u64) -> Option<Obj> {
        self.conns.iter().find(|c| c.id == id).map(|c| c.player)
    }
    pub fn notify(&mut self, who: Obj, line: &str) {
        match self.live_conn(who) {
            Some(c) => {
                c.out.line(line, true);
            }
            None => self.stray_output(who, line),
        }
    }
    pub fn stray_output(&mut self, who: Obj, line: &str) {
        if let Some(s) = &mut self.stray {
            s.push(if who == NOTHING { line.into() } else { format!("#{who} <- {line}") });
        }
    }
    pub fn boot(&mut self, who: Obj) {
        if let Some(c) = self.conn_mut(who) {
            c.closing = true;
        }
    }

    /// Register a new connection. Returns its identifier.
    pub fn open(
        &mut self,
        out: Arc<dyn ConnOut>,
        name: String,
        listener: Obj,
        print: bool,
        outbound: bool,
    ) -> u64 {
        let (id, player) = (self.next_id, self.next_conn);
        self.next_id += 1;
        self.next_conn -= 1;
        let verb = if outbound { "CONNECT" } else { "ACCEPT" };
        self.log(&format!("{verb}: #{player} on {name}"));
        self.conns.insert(0, Conn {
            id,
            player,
            listener,
            name,
            connected_at: None,
            last_activity: now(),
            closing: false,
            outbound,
            binary: false,
            echo: true,
            print,
            out,
        });
        let q = self.queue(player);
        q.connected = true;
        q.handler = listener;
        id
    }
    /// Ask the core to show its login screen.
    pub fn greet(&mut self, id: u64) {
        if let Some(p) = self.player_of(id) {
            self.enqueue_input(p, String::new(), false, None);
        }
    }
    pub fn receive(&mut self, id: u64, line: String, done: Option<Done>) {
        let Some(c) = self.conns.iter_mut().find(|c| c.id == id) else { return };
        c.last_activity = now();
        let who = c.player;
        let f = &self.queue(who).flush_cmd;
        if !f.is_empty() && f.eq_ignore_ascii_case(&line) {
            self.flush_input(who, true);
            return finish(done, TaskEnd::Finished);
        }
        self.enqueue_input(who, line, false, done);
    }
    /// The client closed the connection.
    pub fn closed(&mut self, id: u64) {
        let Some(c) = self.conns.iter_mut().find(|c| c.id == id) else { return };
        c.closing = true;
        let (who, listener) = (c.player, c.listener);
        let m = format!("CLIENT DISCONNECTED: {} on {}", self.name_and_number(who), self.conn(who).unwrap().name);
        self.log(&m);
        self.call_notifier(who, listener, "user_client_disconnected");
        self.drop_conn(id);
    }
    fn drop_conn(&mut self, id: u64) {
        let Some(i) = self.conns.iter().position(|c| c.id == id) else { return };
        let c = self.conns.remove(i);
        c.out.close();
        if let Some(q) = self.queues.get_mut(&c.player) {
            q.connected = false;
            q.programming = None;
            if q.reading.is_some() {
                // Wake the reader. It gets an error if no input is left.
                self.activate(c.player);
            }
            self.free_if_unused(c.player);
        }
    }

    fn do_login(&mut self, who: Obj, line: &str) -> (Outcome, i64) {
        let max = self.db.max_object();
        let h = self.queues[&who].handler;
        let (o, v, id) = self.server_task(who, h, "do_login_command", word_list(line), line);
        if let (Outcome::Done, Var::Obj(p)) = (o, v) {
            if self.queues.get(&who).is_some_and(|q| q.connected) && self.db.is_user(p) {
                self.finish_login(who, p, p > max);
            }
        }
        (o, id)
    }

    /// Log in a connection whose client already proved who it is.
    ///
    /// If the core did not just check a password itself, it gets a say: the
    /// server calls `#0:do_credential_login(player)`. The core can record the
    /// login there. If the result is not the player, the login is refused.
    pub fn login(&mut self, id: u64, player: Obj, core_checked: bool) -> bool {
        let Some(who) = self.player_of(id).filter(|who| *who < 0 && self.db.is_user(player)) else {
            return false;
        };
        let hook = "do_credential_login";
        if !core_checked && self.db.find_callable(SYSTEM, &hook.into()).is_some() {
            let args = Var::list(vec![Var::Obj(player)]);
            let (o, v, _) = self.server_task(who, SYSTEM, hook, args, "");
            if o != Outcome::Done || !v.equal(&Var::Obj(player), true) {
                let m = format!("REFUSED: {} on {}", self.name_and_number(player), self.conn(who).map_or("", |c| &c.name));
                self.log(&m);
                self.notify(who, "*** The MOO did not accept this login. ***");
                self.boot(who);
                return false;
            }
        }
        self.finish_login(who, player, false);
        true
    }

    fn finish_login(&mut self, old: Obj, new: Obj, created: bool) {
        // Move the connection's queue to the player.
        let mut q = self.queues.remove(&old).unwrap_or_default();
        self.active.retain(|o| *o != old);
        let was_active = q.usage.take().is_some();
        if q.num_bg > 0 {
            // Tasks of the connection keep their own queue.
            let bg = std::mem::take(&mut q.bg);
            let ready = !bg.is_empty();
            let oq = self.queue(old);
            oq.num_bg = std::mem::take(&mut q.num_bg);
            oq.bg = bg;
            if ready {
                self.activate(old);
            }
        }
        if let Some(d) = self.queues.remove(&new) {
            self.active.retain(|o| *o != new);
            q.num_bg = d.num_bg;
            q.bg = d.bg;
        }
        let go = was_active || !q.bg.is_empty() || !q.input.is_empty();
        self.queues.insert(new, q);
        if go {
            self.activate(new);
            // The caller expects the queue that it runs at the front.
            self.active.retain(|o| *o != new);
            self.active.push_front(new);
        }
        self.player_connected(old, new, created);
    }

    fn player_connected(&mut self, old: Obj, new: Obj, created: bool) {
        let existing = self.conn(new).map(|c| (c.id, c.listener, c.print, c.name.clone()));
        let c = self.conn_mut(old).expect("a connection that logs in");
        c.player = new;
        c.connected_at = Some(now());
        let (id, listener, name) = (c.id, c.listener, c.name.clone());
        let who = self.name_and_number(new);
        if let Some((eid, elistener, eprint, ename)) = existing {
            self.log(&format!("REDIRECTED: {who}, was {ename}, now {name}"));
            if eprint {
                self.send_message(eid, "redirect_from_msg", "*** Redirecting connection to new port ***");
            }
            self.send_message(id, "redirect_to_msg", "*** Redirecting old connection to this port ***");
            // Close the old connection, but keep the player's queue.
            if let Some(i) = self.conns.iter().position(|c| c.id == eid) {
                self.conns.remove(i).out.close();
            }
            if elistener == listener {
                self.call_notifier(new, listener, "user_reconnected");
            } else {
                self.call_notifier(new, elistener, "user_client_disconnected");
                self.call_notifier(new, listener, "user_connected");
            }
            return;
        }
        let (tag, msg, text, verb) = if created {
            ("CREATED", "create_msg", "*** Created ***", "user_created")
        } else {
            ("CONNECTED", "connect_msg", "*** Connected ***", "user_connected")
        };
        self.log(&format!("{tag}: {who} on {name}"));
        self.send_message(id, msg, text);
        self.call_notifier(new, listener, verb);
    }

    fn send_message(&mut self, id: u64, option: &str, default: &str) {
        let Some(c) = self.conns.iter().find(|c| c.id == id && c.print) else { return };
        match self.option_on(c.listener, option) {
            None => {
                c.out.line(default, true);
            }
            Some(Var::Str(s)) => {
                c.out.line(&s, true);
            }
            Some(Var::List(l)) => l.iter().for_each(|v| {
                if let Var::Str(s) = v {
                    c.out.line(s, true);
                }
            }),
            _ => {}
        }
    }

    /// Ask the core to check a name and a password. The core sees a normal
    /// connection that types `connect NAME PASSWORD`, so its own rules for
    /// blocked sites, guests and locked players apply.
    pub fn check_password(&mut self, conn_name: &str, user: &str, pass: &str) -> Result<Obj, Vec<String>> {
        let out = Arc::new(Collector::default());
        let id = self.open(out.clone(), conn_name.into(), SYSTEM, false, false);
        let who = self.player_of(id).unwrap();
        let mut words = vec![Var::str("connect"), Var::str(user)];
        if !pass.is_empty() {
            words.push(Var::str(pass));
        }
        let (o, v, _) = self.server_task(who, SYSTEM, "do_login_command", Var::list(words), "connect");
        self.call_notifier(who, SYSTEM, "user_client_disconnected");
        self.drop_conn(id);
        match (o, v) {
            (Outcome::Done, Var::Obj(p)) if self.db.is_user(p) => Ok(p),
            _ => Err(std::mem::take(&mut *out.0.lock().unwrap())),
        }
    }
    /// True if `name` is the player's name or one of the aliases.
    pub fn is_named(&self, player: Obj, name: &str) -> bool {
        let Some(x) = self.db.get(player) else { return false };
        x.name.eq_ignore_ascii_case(name)
            || match self.db.read(player, "aliases") {
                Some(Var::List(l)) => l.iter().any(
                    |a| matches!(a, Var::Str(s) if s.eq_ignore_ascii_case(name)),
                ),
                _ => false,
            }
    }

    pub fn set_option(&mut self, who: Obj, name: &str, v: &Var) -> Result<(), ErrCode> {
        let on = v.is_true();
        let c = self.conn_mut(who).filter(|c| !c.closing).ok_or(E_INVARG)?;
        match name.to_ascii_lowercase().as_str() {
            "binary" => {
                c.binary = on;
                c.out.binary(on);
            }
            "client-echo" => {
                c.echo = on;
                c.out.echo(on);
            }
            "hold-input" => {
                let q = self.queue(who);
                q.hold_input = on;
                if !on && !q.input.is_empty() {
                    self.activate(who);
                }
            }
            "flush-command" => self.queue(who).flush_cmd = if let Var::Str(s) = v { s.to_string() } else { String::new() },
            _ => return Err(E_INVARG),
        }
        Ok(())
    }
    pub fn options(&self, who: Obj) -> Vec<(&'static str, Var)> {
        let (Some(c), Some(q)) = (self.conn(who), self.queues.get(&who)) else { return vec![] };
        vec![
            ("binary", Var::bool(c.binary)),
            ("flush-command", Var::str(q.flush_cmd.clone())),
            ("hold-input", Var::bool(q.hold_input)),
            ("client-echo", Var::bool(c.echo)),
        ]
    }

    pub fn listen(&mut self, oid: Obj, desc: Var, print: bool) -> Result<Var, ErrCode> {
        let (desc, name) = self.hooks.listen(oid, &desc, print)?;
        self.log(&format!("LISTEN: #{oid} now listening on {name}"));
        self.listeners.push(Listener { oid, desc: desc.clone(), print, name });
        Ok(desc)
    }
    pub fn unlisten(&mut self, desc: &Var) -> Result<(), ErrCode> {
        let i = self.listeners.iter().position(|l| l.desc.equal(desc, false)).ok_or(E_INVARG)?;
        let l = self.listeners.remove(i);
        self.hooks.unlisten(&l.desc);
        self.log(&format!("UNLISTEN: #{} no longer listening on {}", l.oid, l.name));
        Ok(())
    }
    /// Finish `open_network_connection()`. Returns the connection identifier.
    pub fn outbound_ready(
        &mut self,
        task_id: i64,
        r: Result<(Arc<dyn ConnOut>, String), ErrCode>,
    ) -> Option<u64> {
        let vm = self.external.remove(&task_id)?;
        let (id, v) = match r {
            Ok((out, name)) => {
                let id = self.open(out, name, SYSTEM, false, true);
                (Some(id), Var::Obj(self.player_of(id).unwrap()))
            }
            Err(e) => (None, Var::Err(e)),
        };
        self.make_ready(vm, v);
        id
    }

    /// Close connections that timed out, were booted, or lost their player.
    fn reap(&mut self) {
        let t = now();
        let mut gone: Vec<(u64, &str, &str, &str)> = vec![];
        for c in &self.conns {
            let limit = || match self.option_on(c.listener, "connect_timeout") {
                None => CONNECT_TIMEOUT,
                Some(Var::Int(n)) if n > 0 => n,
                _ => i64::MAX,
            };
            if c.closing {
                gone.push((c.id, "DISCONNECTED", "boot_msg", "*** Disconnected ***"));
            } else if c.connected_at.is_some() && !self.db.valid(c.player) {
                gone.push((c.id, "RECYCLED", "recycle_msg", "*** Recycled ***"));
            } else if c.connected_at.is_none() && !c.outbound && t - c.last_activity > limit() {
                gone.push((c.id, "TIMEOUT", "timeout_msg", "*** Timed-out waiting for login. ***"));
            }
        }
        for (id, tag, msg, text) in gone {
            let c = self.conns.iter().find(|c| c.id == id).unwrap();
            let (who, listener, name) = (c.player, c.listener, c.name.clone());
            if tag != "RECYCLED" {
                self.call_notifier(who, listener, "user_disconnected");
            }
            let m = format!("{tag}: {} on {name}", self.name_and_number(who));
            self.log(&m);
            self.send_message(id, msg, text);
            self.drop_conn(id);
        }
    }

    // ---- Checkpoints and the main loop ----

    pub fn snapshot(&self) -> Snapshot {
        // Queued tasks are saved in the order in which they would run.
        let tasks = self
            .waiting
            .iter()
            .chain(self.active.iter().flat_map(|o| &self.queues[o].bg))
            .map(|t| SnapTask { start: t.start, task: t.task.clone() })
            .collect();
        Snapshot {
            objects: self.db.objects.clone(),
            users: self.db.users.clone(),
            tasks,
            connections: self.conns.iter().map(|c| (c.player, c.listener)).collect(),
        }
    }

    fn start_checkpoint(&mut self) {
        self.checkpoint_wanted = false;
        if self.saving.as_ref().is_some_and(|h| !h.is_finished()) {
            // The previous one still runs. Try again when it ends.
            self.next_checkpoint = Instant::now() + Duration::from_secs(5);
            return;
        }
        self.server_task(NOTHING, SYSTEM, "checkpoint_started", Var::empty_list(), "");
        let snap = self.snapshot();
        let path = self.opts.db_path.clone();
        let tx = self.sender();
        self.log(&format!("CHECKPOINTING on {} ...", path.display()));
        let h = std::thread::Builder::new()
            .name("checkpoint".into())
            .stack_size(STACK)
            .spawn(move || {
                let r = snap.save(&path);
                let _ = tx.send(Box::new(move |w: &mut World| {
                    match &r {
                        Ok(n) => w.log(&format!("CHECKPOINTING finished: {n} bytes")),
                        Err(e) => w.log(&format!("*** CHECKPOINT FAILED: {e}")),
                    }
                    let ok = Var::list(vec![Var::bool(r.is_ok())]);
                    w.server_task(NOTHING, SYSTEM, "checkpoint_finished", ok, "");
                }));
            });
        self.saving = h.ok();
        self.schedule_checkpoint();
    }
    fn schedule_checkpoint(&mut self) {
        let n = match self.db.read(SYSTEM, "dump_interval") {
            Some(Var::Int(n)) if (60..1 << 31).contains(&n) => n as u64,
            _ => 3600,
        };
        self.next_checkpoint = Instant::now() + Duration::from_secs(n);
    }

    /// Run until something asks for a shutdown, then save the database.
    pub fn main_loop(&mut self) -> std::io::Result<()> {
        let rx = self.jobs.1.take().expect("the loop runs once");
        for (who, listener) in std::mem::take(&mut self.old_conns) {
            self.call_notifier(who, listener, "user_disconnected");
        }
        self.server_task(NOTHING, SYSTEM, "server_started", Var::empty_list(), "");
        self.schedule_checkpoint();
        while self.shutdown.is_none() {
            while let Ok(job) = rx.try_recv() {
                job(self);
            }
            if self.checkpoint_wanted || Instant::now() >= self.next_checkpoint {
                self.start_checkpoint();
            }
            let ran = self.run_ready_task();
            self.reap();
            if ran {
                continue;
            }
            match rx.recv_timeout(self.idle_time()) {
                Ok(job) => job(self),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => unreachable!("the world has a sender"),
            }
        }
        let why = self.shutdown.clone().unwrap();
        self.log(&format!("SHUTDOWN: {why}"));
        for c in &self.conns {
            c.out.line(&format!("*** Shutting down: {why} ***"), true);
            c.out.close();
        }
        if let Some(h) = self.saving.take() {
            let _ = h.join();
        }
        let n = self.snapshot().save(&self.opts.db_path)?;
        self.log(&format!("DUMPING on {} finished: {n} bytes", self.opts.db_path.display()));
        Ok(())
    }
    /// How long the loop can sleep. Waiting tasks start on a whole second.
    fn idle_time(&self) -> Duration {
        let max = Duration::from_secs(1);
        let Some(t) = self.waiting.front() else { return max };
        let start = UNIX_EPOCH + Duration::from_secs(t.start.max(0) as u64);
        start.duration_since(SystemTime::now()).unwrap_or_default().min(max)
    }
}

/// Stack size for threads that walk nested values and programs. Linux refuses
/// one that is larger than the memory of a small machine.
pub const STACK: usize = 256 << 20;

fn end_of(o: Outcome) -> TaskEnd {
    if o == Outcome::Aborted { TaskEnd::Aborted } else { TaskEnd::Finished }
}
fn finish(d: Option<Done>, e: TaskEnd) {
    if let Some(d) = d {
        d(e);
    }
}

/// Keeps output lines in memory.
#[derive(Default)]
pub struct Collector(pub Mutex<Vec<String>>);
impl ConnOut for Collector {
    fn line(&self, s: &str, _: bool) -> bool {
        self.0.lock().unwrap().push(s.into());
        true
    }
    fn raw(&self, b: &[u8], f: bool) -> bool {
        self.line(&String::from_utf8_lossy(b), f)
    }
    fn echo(&self, _: bool) {}
    fn pause(&self, _: bool) {}
    fn close(&self) {}
    fn buffered(&self) -> usize {
        0
    }
}

/// Hooks for programs that have no network.
pub struct NoHooks {
    pub verbose: bool,
}
impl Hooks for NoHooks {
    fn log(&mut self, line: &str) {
        if self.verbose {
            eprintln!("{line}");
        }
    }
    fn listen(&mut self, _: Obj, _: &Var, _: bool) -> Result<(Var, String), ErrCode> {
        Err(E_PERM)
    }
    fn unlisten(&mut self, _: &Var) {}
    fn connect(&mut self, _: i64, _: &str, _: u16) {}
}
