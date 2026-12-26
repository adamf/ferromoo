//! Tasks, permissions and the call stack.

use super::*;

pub fn call_function(c: &mut Call) -> BfResult {
    let (func, arg, data) = match std::mem::replace(&mut c.data, BiData::None) {
        BiData::CallFunction { func, data } => (func, std::mem::take(&mut c.arg), *data),
        _ => {
            let name = c.str(0);
            let Some(f) = lookup(&name) else {
                return Ok(Package::Raise(
                    Var::Err(E_INVARG),
                    "Unknown built-in function".into(),
                    Var::Str(name),
                ));
            };
            (f, Var::list(c.args()[1..].to_vec()), BiData::None)
        }
    };
    Ok(match super::call(c.w, c.vm, func, arg, c.pc, data, c.progr) {
        Package::Call(0, _) => Package::tail_call(),
        Package::Call(pc, data) => {
            Package::Call(pc, BiData::CallFunction { func, data: Box::new(data) })
        }
        p => p,
    })
}
pub fn raise(c: &mut Call) -> BfResult {
    let code = c.args()[0].clone();
    let msg = if c.n() > 1 { c.str(1) } else { code.to_text().into() };
    Ok(Package::Raise(code, msg, c.get(2).cloned().unwrap_or_default()))
}
pub fn suspend(c: &mut Call) -> BfResult {
    if c.n() == 0 {
        return Ok(Package::Suspend(Suspend::Forever));
    }
    if c.int(0) < 0 {
        return Err(E_INVARG);
    }
    Ok(Package::Suspend(Suspend::Seconds(c.int(0))))
}
pub fn read(c: &mut Call) -> BfResult {
    let conn = if c.n() >= 1 { c.obj(0) } else { c.vm.stack[0].player };
    if c.n() >= 1 {
        let owns = c.w.db.get(conn).is_some_and(|x| x.owner == c.progr);
        if !owns {
            c.need_wizard()?;
        }
    } else if !c.wizard() || c.w.last_input_task(conn) != c.vm.task_id {
        return Err(E_PERM);
    }
    if c.truth(1) {
        return ret(c.w.read_now(conn)?);
    }
    Ok(Package::Suspend(Suspend::Read(conn)))
}
pub fn seconds_left(c: &mut Call) -> BfResult {
    let d = c.w.deadline.saturating_duration_since(std::time::Instant::now());
    int(d.as_secs() as i64)
}
pub fn ticks_left(c: &mut Call) -> BfResult {
    int(c.w.ticks)
}
pub fn pass(c: &mut Call) -> BfResult {
    let (this, verb) = (c.vm.top().this, c.vm.top().verb.clone());
    c.w.call_verb(c.vm, this, &verb, std::mem::take(&mut c.arg), true)?;
    Ok(Package::tail_call())
}
pub fn set_task_perms(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    c.need_self(o)?;
    c.vm.stack.last_mut().unwrap().progr = o;
    done()
}
pub fn caller_perms(c: &mut Call) -> BfResult {
    let n = c.vm.stack.len();
    ret(Var::Obj(if n < 2 { NOTHING } else { c.vm.stack[n - 2].progr }))
}
pub fn callers(c: &mut Call) -> BfResult {
    ret(c.vm.stack_list(0, false, c.truth(0)))
}
pub fn task_stack(c: &mut Call) -> BfResult {
    let id = c.int(0);
    let vm = c.w.find_suspended(id).ok_or(E_INVARG)?;
    c.need_self(vm.progr())?;
    ret(vm.stack_list(0, true, c.truth(1)))
}
fn describe(d: &BfDef) -> Var {
    let mut types: Vec<Var> = d.types.iter().map(|t| Var::Int(*t)).collect();
    types.truncate(if d.max < 0 { d.min } else { d.max as usize });
    Var::list(vec![
        Var::str(d.name),
        Var::Int(d.min as i64),
        Var::Int(d.max),
        Var::list(types),
    ])
}
pub fn function_info(c: &mut Call) -> BfResult {
    if c.n() == 0 {
        return ret(Var::list(TABLE.iter().map(describe).collect()));
    }
    ret(describe(&TABLE[lookup(&c.str(0)).ok_or(E_INVARG)?]))
}
pub fn load_server_options(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    c.w.load_server_options();
    done()
}

pub fn task_id(c: &mut Call) -> BfResult {
    int(c.vm.task_id)
}
pub fn queued_tasks(c: &mut Call) -> BfResult {
    ret(c.w.queued_tasks(c.progr))
}
pub fn kill_task(c: &mut Call) -> BfResult {
    let id = c.int(0);
    if id == c.vm.task_id {
        c.w.killed = true;
    } else {
        c.w.kill_task(id, c.progr)?;
    }
    done()
}
pub fn resume(c: &mut Call) -> BfResult {
    let v = c.get(1).cloned().unwrap_or_default();
    c.w.resume_task(c.int(0), v, c.progr)?;
    done()
}
pub fn output_delimiters(c: &mut Call) -> BfResult {
    let p = c.obj(0);
    c.need_self(p)?;
    let (a, b) = c.w.delimiters(p).ok_or(E_INVARG)?;
    ret(Var::list(vec![Var::str(a), Var::str(b)]))
}
pub fn queue_info(c: &mut Call) -> BfResult {
    if c.n() == 0 {
        return ret(Var::list(c.w.queue_owners().into_iter().map(Var::Obj).collect()));
    }
    int(c.w.queue_length(c.obj(0)) as i64)
}
pub fn force_input(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    c.need_self(o)?;
    let (line, front) = (c.str(1).to_string(), c.truth(2));
    c.w.enqueue_input(o, line, front, None);
    done()
}
pub fn flush_input(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    c.need_self(o)?;
    c.w.flush_input(o, c.truth(1));
    done()
}

