//! Objects and properties.

use super::values::to_integer;
use super::*;
use crate::db::*;

fn one(o: Obj) -> Var {
    Var::list(vec![Var::Obj(o)])
}

pub fn toobj(c: &mut Call) -> BfResult {
    ret(Var::Obj(to_integer(&c.args()[0], false)?))
}
pub fn typeof_fn(c: &mut Call) -> BfResult {
    int(c.args()[0].type_code())
}
pub fn valid(c: &mut Call) -> BfResult {
    ret(Var::bool(c.w.db.valid(c.obj(0))))
}
pub fn max_object(c: &mut Call) -> BfResult {
    ret(Var::Obj(c.w.db.max_object()))
}

pub fn move_fn(c: &mut Call) -> BfResult {
    let (what, to) = match c.data {
        BiData::Move { what, to } => (what, to),
        _ => (c.obj(0), c.obj(1)),
    };
    let data = BiData::Move { what, to };
    let mut pc = c.pc;
    if pc <= 2 {
        let accepts = if pc == 1 {
            if !c.w.db.valid(what) || (!c.w.db.valid(to) && to != NOTHING) {
                return Err(E_INVARG);
            }
            if !c.w.db.controls(c.progr, what) {
                return Err(E_PERM);
            }
            if to == NOTHING {
                true
            } else {
                match c.w.call_verb(c.vm, to, &"accept".into(), one(what), false) {
                    Ok(()) => return Ok(Package::Call(2, data)),
                    Err(E_VERBNF) => false,
                    Err(e) => return Err(e),
                }
            }
        } else {
            c.arg.is_true()
        };
        if !accepts && !c.wizard() {
            return Err(E_NACC);
        }
        // The `accept` verb can change the objects, so look at them again.
        let db = &c.w.db;
        if !db.valid(what) || (to != NOTHING && !db.valid(to)) || db.obj(what).location == to {
            return done();
        }
        let mut o = to;
        while o != NOTHING {
            if o == what {
                return Err(E_RECMOVE);
            }
            o = db.obj(o).location;
        }
        let from = db.obj(what).location;
        c.w.db.change_location(what, to);
        match c.w.call_verb(c.vm, from, &"exitfunc".into(), one(what), false) {
            Ok(()) => return Ok(Package::Call(3, data)),
            Err(E_MAXREC) => return Err(E_MAXREC),
            Err(_) => pc = 3,
        }
    }
    if pc == 3 {
        let db = &c.w.db;
        if db.valid(to) && db.valid(what) && db.obj(what).location == to {
            match c.w.call_verb(c.vm, to, &"enterfunc".into(), one(what), false) {
                Ok(()) => return Ok(Package::Call(4, data)),
                Err(E_MAXREC) => return Err(E_MAXREC),
                Err(_) => {}
            }
        }
    }
    done()
}

impl World {
    /// Take one from the owner's quota, or return false.
    fn take_quota(&mut self, who: Obj) -> bool {
        match self.quota(who) {
            Some((_, n)) if n <= 0 => false,
            Some((slot, n)) => {
                self.db.obj_mut(who).propvals[slot].value = Var::Int(n - 1);
                true
            }
            None => true,
        }
    }
    fn return_quota(&mut self, who: Obj) {
        if let Some((slot, n)) = self.quota(who) {
            self.db.obj_mut(who).propvals[slot].value = Var::Int(wrap(n.wrapping_add(1)));
        }
    }
    fn quota(&self, who: Obj) -> Option<(usize, i64)> {
        if !self.db.valid(who) {
            return None;
        }
        let p = self.db.find_prop(who, &"ownership_quota".into())?;
        match (p, self.db.prop_value(who, p)) {
            (PropRef::Slot { slot, .. }, Var::Int(n)) => Some((slot, n)),
            _ => None,
        }
    }
}

pub fn create(c: &mut Call) -> BfResult {
    if let BiData::Create(o) = c.data {
        return ret(Var::Obj(o));
    }
    let parent = c.obj(0);
    let owner = if c.n() == 2 { c.obj(1) } else { c.progr };
    let db = &c.w.db;
    let parent_ok = if db.valid(parent) {
        db.object_allows(parent, c.progr, FLAG_FERTILE)
    } else {
        parent == NOTHING
    };
    if !parent_ok || (owner != c.progr && !c.wizard()) {
        return Err(E_PERM);
    }
    if !c.w.take_quota(owner) {
        return Err(E_QUOTA);
    }
    let o = c.w.db.create();
    c.w.db.obj_mut(o).owner = if owner == NOTHING { o } else { owner };
    c.w.db.change_parent(o, parent);
    match c.w.call_verb(c.vm, o, &"initialize".into(), Var::empty_list(), false) {
        Ok(()) => Ok(Package::Call(2, BiData::Create(o))),
        Err(E_MAXREC) => Err(E_MAXREC),
        Err(_) => ret(Var::Obj(o)),
    }
}

pub fn recycle(c: &mut Call) -> BfResult {
    let o = match c.data {
        BiData::Recycle(o) => o,
        _ => {
            let o = c.obj(0);
            if !c.w.db.valid(o) {
                return Err(E_INVARG);
            }
            if !c.w.db.controls(c.progr, o) {
                return Err(E_PERM);
            }
            if c.w.call_verb(c.vm, o, &"recycle".into(), Var::empty_list(), false).is_ok() {
                return Ok(Package::Call(2, BiData::Recycle(o)));
            }
            o
        }
    };
    if !c.w.db.valid(o) {
        return done();
    }
    // Move the contents out, then the object. Each move can run `exitfunc`,
    // which can move something back in, so start again after each call.
    loop {
        let x = c.w.db.obj(o);
        let what = match x.contents.first() {
            Some(i) => *i,
            None if x.location != NOTHING => o,
            None => break,
        };
        let from = c.w.db.obj(what).location;
        c.w.db.change_location(what, NOTHING);
        if c.w.call_verb(c.vm, from, &"exitfunc".into(), one(what), false).is_ok() {
            return Ok(Package::Call(2, BiData::Recycle(o)));
        }
    }
    let parent = c.w.db.obj(o).parent;
    while let Some(k) = c.w.db.obj(o).children.first().copied() {
        c.w.db.change_parent(k, parent);
    }
    c.w.db.change_parent(o, NOTHING);
    let owner = c.w.db.obj(o).owner;
    c.w.return_quota(owner);
    c.w.db.destroy(o);
    c.w.forget_credentials(o);
    done()
}

pub fn object_bytes(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    let o = c.obj(0);
    if !c.w.db.valid(o) {
        return Err(E_INVIND);
    }
    int(c.w.db.object_bytes(o) as i64)
}
pub fn parent(c: &mut Call) -> BfResult {
    ret(Var::Obj(c.w.db.get(c.obj(0)).ok_or(E_INVARG)?.parent))
}
pub fn children(c: &mut Call) -> BfResult {
    let x = c.w.db.get(c.obj(0)).ok_or(E_INVARG)?;
    ret(Var::list(x.children.iter().map(|o| Var::Obj(*o)).collect()))
}
pub fn chparent(c: &mut Call) -> BfResult {
    let (o, p) = (c.obj(0), c.obj(1));
    let db = &mut c.w.db;
    if !db.valid(o) || (!db.valid(p) && p != NOTHING) {
        return Err(E_INVARG);
    }
    if !db.controls(c.progr, o) || (db.valid(p) && !db.object_allows(p, c.progr, FLAG_FERTILE)) {
        return Err(E_PERM);
    }
    if db.ancestry(p).any(|(a, _)| a == o) {
        return Err(E_RECMOVE);
    }
    if !db.change_parent(o, p) {
        return Err(E_INVARG);
    }
    done()
}
pub fn players(c: &mut Call) -> BfResult {
    ret(Var::list(c.w.db.users.iter().map(|o| Var::Obj(*o)).collect()))
}
pub fn is_player(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    if !c.w.db.valid(o) {
        return Err(E_INVARG);
    }
    ret(Var::bool(c.w.db.is_user(o)))
}
pub fn set_player_flag(c: &mut Call) -> BfResult {
    let (o, on) = (c.obj(0), c.truth(1));
    if !c.w.db.valid(o) {
        return Err(E_INVARG);
    }
    c.need_wizard()?;
    if !on {
        c.w.boot(o);
        c.w.forget_credentials(o);
    }
    c.w.db.set_flag(o, FLAG_USER, on);
    done()
}
pub fn renumber(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    if !c.w.db.valid(o) {
        return Err(E_INVARG);
    }
    c.need_wizard()?;
    let new = c.w.db.renumber(o);
    c.w.renumber_credentials(o, new);
    ret(Var::Obj(new))
}
pub fn reset_max_object(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    c.w.db.reset_max_object();
    done()
}

// ---- Properties ----

pub fn properties(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    let x = c.w.db.get(o).ok_or(E_INVARG)?;
    if !c.w.db.object_allows(o, c.progr, FLAG_READ) {
        return Err(E_PERM);
    }
    ret(Var::list(x.propdefs.iter().map(|p| Var::Str(p.clone())).collect()))
}
pub fn property_info(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    let db = &c.w.db;
    if !db.valid(o) {
        return Err(E_INVARG);
    }
    let Some(PropRef::Slot { slot, .. }) = db.find_prop(o, &c.str(1)) else {
        return Err(E_PROPNF);
    };
    if !db.prop_allows(o, slot, c.progr, PF_READ) {
        return Err(E_PERM);
    }
    let p = db.propval(o, slot);
    let mut s = String::new();
    for (f, ch) in [(PF_READ, 'r'), (PF_WRITE, 'w'), (PF_CHOWN, 'c')] {
        if p.perms & f != 0 {
            s.push(ch);
        }
    }
    ret(Var::list(vec![Var::Obj(p.owner), Var::str(s)]))
}
/// Check a property description: owner, permissions and optional new name.
fn prop_spec(db: &Db, v: &[Var]) -> Result<(Obj, u32, Option<MStr>), ErrCode> {
    let (owner, perms, name) = match v {
        [Var::Obj(o), Var::Str(p)] => (*o, p, None),
        [Var::Obj(o), Var::Str(p), Var::Str(n)] => (*o, p, Some(n.clone())),
        _ => return Err(E_TYPE),
    };
    if !db.valid(owner) {
        return Err(E_INVARG);
    }
    let mut f = 0;
    for ch in perms.chars() {
        f |= match ch {
            'r' | 'R' => PF_READ,
            'w' | 'W' => PF_WRITE,
            'c' | 'C' => PF_CHOWN,
            _ => return Err(E_INVARG),
        };
    }
    Ok((owner, f, name))
}
pub fn set_property_info(c: &mut Call) -> BfResult {
    let (o, name) = (c.obj(0), c.str(1));
    if !c.w.db.valid(o) {
        return Err(E_INVARG);
    }
    let (owner, perms, new_name) = prop_spec(&c.w.db, &c.list(2))?;
    let Some(PropRef::Slot { slot, .. }) = c.w.db.find_prop(o, &name) else {
        return Err(E_PROPNF);
    };
    if !c.w.db.prop_allows(o, slot, c.progr, PF_WRITE)
        || (!c.wizard() && c.w.db.propval(o, slot).owner != owner)
    {
        return Err(E_PERM);
    }
    if let Some(n) = new_name {
        if !c.w.db.rename_prop(o, &name, &n) {
            return Err(E_INVARG);
        }
    }
    let p = &mut c.w.db.obj_mut(o).propvals[slot];
    p.owner = owner;
    p.perms = perms;
    done()
}
pub fn add_property(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    let (owner, perms, name) = prop_spec(&c.w.db, &c.list(3))?;
    if name.is_some() {
        return Err(E_TYPE);
    }
    if !c.w.db.valid(o) {
        return Err(E_INVARG);
    }
    if !c.w.db.object_allows(o, c.progr, FLAG_WRITE) || (c.progr != owner && !c.wizard()) {
        return Err(E_PERM);
    }
    let v = c.args()[2].clone();
    if !c.w.db.add_prop(o, c.str(1), v, owner, perms) {
        return Err(E_INVARG);
    }
    done()
}
pub fn delete_property(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    if !c.w.db.valid(o) {
        return Err(E_INVARG);
    }
    if !c.w.db.object_allows(o, c.progr, FLAG_WRITE) {
        return Err(E_PERM);
    }
    if !c.w.db.delete_prop(o, &c.str(1)) {
        return Err(E_PROPNF);
    }
    done()
}
pub fn clear_property(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    if !c.w.db.valid(o) {
        return Err(E_INVARG);
    }
    let PropRef::Slot { definer, slot } = c.w.db.find_prop(o, &c.str(1)).ok_or(E_PROPNF)? else {
        return Err(E_PERM);
    };
    if c.progr != c.w.db.propval(o, slot).owner && !c.wizard() {
        return Err(E_PERM);
    }
    if definer == o {
        return Err(E_INVARG);
    }
    c.w.db.obj_mut(o).propvals[slot].value = Var::Clear;
    done()
}
pub fn is_clear_property(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    if !c.w.db.valid(o) {
        return Err(E_INVARG);
    }
    match c.w.db.find_prop(o, &c.str(1)).ok_or(E_PROPNF)? {
        PropRef::Builtin(_) => int(0),
        PropRef::Slot { slot, .. } => {
            if !c.w.db.prop_allows(o, slot, c.progr, PF_READ) {
                return Err(E_PERM);
            }
            ret(Var::bool(matches!(c.w.db.propval(o, slot).value, Var::Clear)))
        }
    }
}
