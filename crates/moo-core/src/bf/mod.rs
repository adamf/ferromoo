//! The table of builtin functions, and the code that calls them.

pub mod net;
mod objects;
mod tasks;
pub mod values;
pub(crate) mod verbs;

use crate::value::ErrCode::*;
use crate::value::*;
use crate::vm::Vm;
use crate::world::{Suspend, World};

/// State that a builtin keeps while a verb that it called runs.
#[derive(Clone, Debug)]
pub enum BiData {
    None,
    Move { what: Obj, to: Obj },
    Create(Obj),
    Recycle(Obj),
    CallFunction { func: usize, data: Box<BiData> },
}

/// The result of a builtin.
#[derive(Debug)]
pub enum Package {
    Return(Var),
    /// Code, message and value.
    Raise(Var, MStr, Var),
    /// The function pushed an activation. Call it again with this state.
    Call(u8, BiData),
    Suspend(Suspend),
}

impl Package {
    pub fn error(e: ErrCode) -> Package {
        Package::Raise(Var::Err(e), e.message().into(), Var::Int(0))
    }
    pub fn tail_call() -> Package {
        Package::Call(0, BiData::None)
    }
}

/// Lets a builtin use `?` on errors.
pub type BfResult = Result<Package, ErrCode>;

pub fn ret(v: Var) -> BfResult {
    Ok(Package::Return(v))
}
pub fn int(n: i64) -> BfResult {
    ret(Var::Int(n))
}
pub fn done() -> BfResult {
    int(0)
}

/// The arguments of a call.
pub struct Call<'a> {
    pub w: &'a mut World,
    pub vm: &'a mut Vm,
    /// The argument list, or the result of a verb if `pc` is not 1.
    pub arg: Var,
    pub pc: u8,
    pub data: BiData,
    pub progr: Obj,
}

impl Call<'_> {
    pub fn args(&self) -> &[Var] {
        match &self.arg {
            Var::List(l) => l,
            _ => &[],
        }
    }
    pub fn n(&self) -> usize {
        self.args().len()
    }
    pub fn get(&self, i: usize) -> Option<&Var> {
        self.args().get(i)
    }
    // The table checks the types before the call, so these cannot fail.
    pub fn obj(&self, i: usize) -> Obj {
        if let Some(Var::Obj(o)) = self.get(i) { *o } else { NOTHING }
    }
    pub fn int(&self, i: usize) -> i64 {
        if let Some(Var::Int(n)) = self.get(i) { *n } else { 0 }
    }
    pub fn float(&self, i: usize) -> f64 {
        if let Some(Var::Float(n)) = self.get(i) { *n } else { 0.0 }
    }
    pub fn str(&self, i: usize) -> MStr {
        if let Some(Var::Str(s)) = self.get(i) { s.clone() } else { "".into() }
    }
    pub fn list(&self, i: usize) -> List {
        if let Some(Var::List(l)) = self.get(i) { l.clone() } else { Default::default() }
    }
    pub fn truth(&self, i: usize) -> bool {
        self.get(i).is_some_and(Var::is_true)
    }
    pub fn wizard(&self) -> bool {
        self.w.db.is_wizard(self.progr)
    }
    pub fn need_wizard(&self) -> Result<(), ErrCode> {
        if self.wizard() { Ok(()) } else { Err(E_PERM) }
    }
    /// The caller must be a wizard, or be the object itself.
    pub fn need_self(&self, o: Obj) -> Result<(), ErrCode> {
        if self.progr == o || self.wizard() { Ok(()) } else { Err(E_PERM) }
    }
}

type BfFn = fn(&mut Call) -> BfResult;

pub struct BfDef {
    pub name: &'static str,
    pub min: usize,
    /// -1 means any number.
    pub max: i64,
    pub types: &'static [i64],
    pub func: BfFn,
}

const ANY: i64 = -1;
const NUM: i64 = -2;
const INT: i64 = T_INT;
const OBJ: i64 = T_OBJ;
const STR: i64 = T_STR;
const LIST: i64 = T_LIST;
const FLT: i64 = T_FLOAT;

macro_rules! table {
    ($($name:literal $min:literal $max:literal [$($t:expr),*] $f:path;)*) => {
        pub static TABLE: &[BfDef] = &[
            $(BfDef { name: $name, min: $min, max: $max, types: &[$($t),*], func: $f }),*
        ];
    };
}

table! {
    "disassemble" 2 2 [OBJ, ANY] verbs::disassemble;
    "log_cache_stats" 0 0 [] verbs::log_cache_stats;
    "verb_cache_stats" 0 0 [] verbs::verb_cache_stats;

    "call_function" 1 -1 [STR] tasks::call_function;
    "raise" 1 3 [ANY, STR, ANY] tasks::raise;
    "suspend" 0 1 [INT] tasks::suspend;
    "read" 0 2 [OBJ, ANY] tasks::read;
    "seconds_left" 0 0 [] tasks::seconds_left;
    "ticks_left" 0 0 [] tasks::ticks_left;
    "pass" 0 -1 [] tasks::pass;
    "set_task_perms" 1 1 [OBJ] tasks::set_task_perms;
    "caller_perms" 0 0 [] tasks::caller_perms;
    "callers" 0 1 [ANY] tasks::callers;
    "task_stack" 1 2 [INT, ANY] tasks::task_stack;
    "function_info" 0 1 [STR] tasks::function_info;
    "load_server_options" 0 0 [] tasks::load_server_options;

    "value_bytes" 1 1 [ANY] values::value_bytes;
    "value_hash" 1 1 [ANY] values::value_hash;
    "string_hash" 1 1 [STR] values::string_hash;
    "binary_hash" 1 1 [STR] values::binary_hash;
    "decode_binary" 1 2 [STR, ANY] values::decode_binary;
    "encode_binary" 0 -1 [] values::encode_binary;
    "length" 1 1 [ANY] values::length;
    "setadd" 2 2 [LIST, ANY] values::setadd;
    "setremove" 2 2 [LIST, ANY] values::setremove;
    "listappend" 2 3 [LIST, ANY, INT] values::listappend;
    "listinsert" 2 3 [LIST, ANY, INT] values::listinsert;
    "listdelete" 2 2 [LIST, INT] values::listdelete;
    "listset" 3 3 [LIST, ANY, INT] values::listset;
    "equal" 2 2 [ANY, ANY] values::equal;
    "is_member" 2 2 [ANY, LIST] values::is_member_fn;
    "tostr" 0 -1 [] values::tostr;
    "toliteral" 1 1 [ANY] values::toliteral;
    "match" 2 3 [STR, STR, ANY] values::match_fn;
    "rmatch" 2 3 [STR, STR, ANY] values::rmatch;
    "substitute" 2 2 [STR, LIST] values::substitute;
    "crypt" 1 2 [STR, STR] values::crypt;
    "index" 2 3 [STR, STR, ANY] values::index;
    "rindex" 2 3 [STR, STR, ANY] values::rindex;
    "strcmp" 2 2 [STR, STR] values::strcmp;
    "strsub" 3 4 [STR, STR, STR, ANY] values::strsub;
    "chr" 1 1 [INT] values::chr;
    "ord" 1 1 [STR] values::ord;

    "server_log" 1 2 [STR, ANY] net::server_log;

    "toint" 1 1 [ANY] values::toint;
    "tonum" 1 1 [ANY] values::toint;
    "tofloat" 1 1 [ANY] values::tofloat;
    "min" 1 -1 [NUM] values::min;
    "max" 1 -1 [NUM] values::max;
    "abs" 1 1 [NUM] values::abs;
    "random" 0 1 [INT] values::random;
    "time" 0 0 [] values::time;
    "ctime" 0 1 [INT] values::ctime;
    "floatstr" 2 3 [FLT, INT, ANY] values::floatstr;
    "sqrt" 1 1 [FLT] values::sqrt;
    "sin" 1 1 [FLT] values::sin;
    "cos" 1 1 [FLT] values::cos;
    "tan" 1 1 [FLT] values::tan;
    "asin" 1 1 [FLT] values::asin;
    "acos" 1 1 [FLT] values::acos;
    "atan" 1 2 [FLT, FLT] values::atan;
    "sinh" 1 1 [FLT] values::sinh;
    "cosh" 1 1 [FLT] values::cosh;
    "tanh" 1 1 [FLT] values::tanh;
    "exp" 1 1 [FLT] values::exp;
    "log" 1 1 [FLT] values::log;
    "log10" 1 1 [FLT] values::log10;
    "ceil" 1 1 [FLT] values::ceil;
    "floor" 1 1 [FLT] values::floor;
    "trunc" 1 1 [FLT] values::trunc;

    "toobj" 1 1 [ANY] objects::toobj;
    "typeof" 1 1 [ANY] objects::typeof_fn;
    "create" 1 2 [OBJ, OBJ] objects::create;
    "recycle" 1 1 [OBJ] objects::recycle;
    "object_bytes" 1 1 [OBJ] objects::object_bytes;
    "valid" 1 1 [OBJ] objects::valid;
    "parent" 1 1 [OBJ] objects::parent;
    "children" 1 1 [OBJ] objects::children;
    "chparent" 2 2 [OBJ, OBJ] objects::chparent;
    "max_object" 0 0 [] objects::max_object;
    "players" 0 0 [] objects::players;
    "is_player" 1 1 [OBJ] objects::is_player;
    "set_player_flag" 2 2 [OBJ, ANY] objects::set_player_flag;
    "move" 2 2 [OBJ, OBJ] objects::move_fn;
    "properties" 1 1 [OBJ] objects::properties;
    "property_info" 2 2 [OBJ, STR] objects::property_info;
    "set_property_info" 3 3 [OBJ, STR, LIST] objects::set_property_info;
    "add_property" 4 4 [OBJ, STR, ANY, LIST] objects::add_property;
    "delete_property" 2 2 [OBJ, STR] objects::delete_property;
    "clear_property" 2 2 [OBJ, STR] objects::clear_property;
    "is_clear_property" 2 2 [OBJ, STR] objects::is_clear_property;

    "server_version" 0 0 [] net::server_version;
    "renumber" 1 1 [OBJ] objects::renumber;
    "reset_max_object" 0 0 [] objects::reset_max_object;
    "memory_usage" 0 0 [] net::memory_usage;
    "shutdown" 0 1 [STR] net::shutdown;
    "dump_database" 0 0 [] net::dump_database;
    "db_disk_size" 0 0 [] net::db_disk_size;
    "open_network_connection" 0 -1 [] net::open_network_connection;
    "connected_players" 0 1 [ANY] net::connected_players;
    "connected_seconds" 1 1 [OBJ] net::connected_seconds;
    "idle_seconds" 1 1 [OBJ] net::idle_seconds;
    "connection_name" 1 1 [OBJ] net::connection_name;
    "notify" 2 3 [OBJ, STR, ANY] net::notify;
    "boot_player" 1 1 [OBJ] net::boot_player;
    "set_connection_option" 3 3 [OBJ, STR, ANY] net::set_connection_option;
    "connection_option" 2 2 [OBJ, STR] net::connection_options;
    "connection_options" 1 1 [OBJ] net::connection_options;
    "listen" 2 3 [OBJ, ANY, ANY] net::listen;
    "unlisten" 1 1 [ANY] net::unlisten;
    "listeners" 0 0 [] net::listeners;
    "buffered_output_length" 0 1 [OBJ] net::buffered_output_length;

    "task_id" 0 0 [] tasks::task_id;
    "queued_tasks" 0 0 [] tasks::queued_tasks;
    "kill_task" 1 1 [INT] tasks::kill_task;
    "output_delimiters" 1 1 [OBJ] tasks::output_delimiters;
    "queue_info" 0 1 [OBJ] tasks::queue_info;
    "resume" 1 2 [INT, ANY] tasks::resume;
    "force_input" 2 3 [OBJ, STR, ANY] tasks::force_input;
    "flush_input" 1 2 [OBJ, ANY] tasks::flush_input;

    "verbs" 1 1 [OBJ] verbs::verbs;
    "verb_info" 2 2 [OBJ, ANY] verbs::verb_info;
    "set_verb_info" 3 3 [OBJ, ANY, LIST] verbs::set_verb_info;
    "verb_args" 2 2 [OBJ, ANY] verbs::verb_args;
    "set_verb_args" 3 3 [OBJ, ANY, LIST] verbs::set_verb_args;
    "add_verb" 3 3 [OBJ, LIST, LIST] verbs::add_verb;
    "delete_verb" 2 2 [OBJ, ANY] verbs::delete_verb;
    "verb_code" 2 4 [OBJ, ANY, ANY, ANY] verbs::verb_code;
    "set_verb_code" 3 3 [OBJ, ANY, LIST] verbs::set_verb_code;
    "eval" 1 1 [STR] verbs::eval;

    "create_token" 1 2 [OBJ, STR] net::create_token;
    "add_ssh_key" 2 2 [OBJ, STR] net::add_ssh_key;
    "credentials" 1 1 [OBJ] net::credentials;
    "revoke_credential" 2 2 [OBJ, STR] net::revoke_credential;
}

pub fn lookup(name: &str) -> Option<usize> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static MAP: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    let map = MAP.get_or_init(|| TABLE.iter().enumerate().map(|(i, d)| (d.name, i)).collect());
    map.get(name.to_ascii_lowercase().as_str()).copied()
}

/// Call a builtin, or continue one after a verb that it called returns.
pub fn call(
    w: &mut World,
    vm: &mut Vm,
    f: usize,
    arg: Var,
    pc: u8,
    data: BiData,
    progr: Obj,
) -> Package {
    let def = &TABLE[f];
    if pc == 1 {
        if w.protected[f] && vm.top().this != SYSTEM {
            // $server_options.protect_NAME sends the call to #0:bf_NAME.
            let name = MStr::new(format!("bf_{}", def.name));
            match w.call_verb(vm, SYSTEM, &name, arg.clone(), false) {
                Ok(()) => return Package::tail_call(),
                Err(E_MAXREC) => return Package::error(E_MAXREC),
                Err(_) if !w.db.is_wizard(progr) => return Package::error(E_PERM),
                Err(_) => {}
            }
        }
        let Var::List(args) = &arg else { return Package::error(E_TYPE) };
        if args.len() < def.min || (def.max >= 0 && args.len() as i64 > def.max) {
            return Package::error(E_ARGS);
        }
        for (a, t) in args.iter().zip(def.types) {
            let code = a.type_code();
            if !(*t == ANY || *t == code || (*t == NUM && (code == INT || code == FLT))) {
                return Package::error(E_TYPE);
            }
        }
    }
    let mut c = Call { w, vm, arg, pc, data, progr };
    (def.func)(&mut c).unwrap_or_else(Package::error)
}
