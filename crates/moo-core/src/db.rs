//! The object database: objects, properties, verbs and their permissions.

use std::collections::HashMap;
use std::sync::Arc;

use crate::parse_cmd::words;
use crate::program::Program;
use crate::value::*;

pub const FLAG_USER: u32 = 1 << 0;
pub const FLAG_PROGRAMMER: u32 = 1 << 1;
pub const FLAG_WIZARD: u32 = 1 << 2;
pub const FLAG_READ: u32 = 1 << 4;
pub const FLAG_WRITE: u32 = 1 << 5;
pub const FLAG_FERTILE: u32 = 1 << 7;

pub const PF_READ: u32 = 1;
pub const PF_WRITE: u32 = 2;
pub const PF_CHOWN: u32 = 4;

pub const VF_READ: u32 = 1;
pub const VF_WRITE: u32 = 2;
pub const VF_EXEC: u32 = 4;
pub const VF_DEBUG: u32 = 8;
const VF_MASK: u32 = 15;

pub const ASPEC_NONE: u32 = 0;
pub const ASPEC_ANY: u32 = 1;
pub const ASPEC_THIS: u32 = 2;

pub const PREP_ANY: i64 = -2;
pub const PREP_NONE: i64 = -1;

/// The database stores the index of a preposition. Add new ones at the end.
const PREPS: [&str; 15] = [
    "with/using",
    "at/to",
    "in front of",
    "in/inside/into",
    "on top of/on/onto/upon",
    "out of/from inside/from",
    "over",
    "through",
    "under/underneath/beneath",
    "behind",
    "beside",
    "for/about",
    "is",
    "as",
    "off/off of",
];

#[derive(Clone, Debug)]
pub struct Verb {
    pub names: MStr,
    pub owner: Obj,
    /// Permission bits, then the direct and indirect object specifiers.
    pub perms: u32,
    pub prep: i64,
    pub program: Option<Arc<Program>>,
}

impl Verb {
    pub fn flags(&self) -> u32 {
        self.perms & VF_MASK
    }
    pub fn dobj(&self) -> u32 {
        (self.perms >> 4) & 3
    }
    pub fn iobj(&self) -> u32 {
        (self.perms >> 6) & 3
    }
    pub fn set_flags(&mut self, f: u32) {
        self.perms = (self.perms & !VF_MASK) | f;
    }
    pub fn set_args(&mut self, dobj: u32, prep: i64, iobj: u32) {
        self.perms = (self.perms & VF_MASK) | (dobj << 4) | (iobj << 6);
        self.prep = prep;
    }
}

#[derive(Clone, Debug)]
pub struct PropVal {
    pub value: Var,
    pub owner: Obj,
    pub perms: u32,
}

#[derive(Clone, Debug)]
pub struct Object {
    pub name: MStr,
    pub flags: u32,
    pub owner: Obj,
    pub location: Obj,
    pub contents: Vec<Obj>,
    pub parent: Obj,
    pub children: Vec<Obj>,
    pub verbs: Vec<Verb>,
    /// Names of the properties defined on this object.
    pub propdefs: Vec<MStr>,
    /// Values for this object's own properties, then its parent's, and so on.
    pub propvals: Vec<PropVal>,
}

impl Object {
    pub fn new() -> Object {
        Object {
            name: "".into(),
            flags: 0,
            owner: NOTHING,
            location: NOTHING,
            contents: vec![],
            parent: NOTHING,
            children: vec![],
            verbs: vec![],
            propdefs: vec![],
            propvals: vec![],
        }
    }
}
impl Default for Object {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BuiltinProp {
    Name, Owner, Programmer, Wizard, R, W, F, Location, Contents,
}

#[derive(Clone, Copy, Debug)]
pub enum PropRef {
    Builtin(BuiltinProp),
    /// Definer, and position in the object's own `propvals`.
    Slot { definer: Obj, slot: usize },
}

/// A verb: the object that defines it, and its position there.
pub type VerbRef = (Obj, usize);

#[derive(Default)]
pub struct Db {
    /// `None` marks a recycled object. The `Arc` lets a checkpoint thread
    /// keep the old version of an object while a task changes it.
    pub objects: Vec<Option<Arc<Object>>>,
    pub users: Vec<Obj>,
    verb_cache: HashMap<(Obj, u32), (MStr, Option<VerbRef>)>,
    pub cache_stats: [i64; 4],
}

impl Db {
    pub fn new(objects: Vec<Option<Arc<Object>>>, users: Vec<Obj>) -> Db {
        Db { objects, users, ..Db::default() }
    }

    // ---- Objects ----

    #[inline]
    pub fn get(&self, o: Obj) -> Option<&Object> {
        usize::try_from(o).ok().and_then(|i| self.objects.get(i)).and_then(|o| o.as_deref())
    }
    #[inline]
    pub fn valid(&self, o: Obj) -> bool {
        self.get(o).is_some()
    }
    /// The object. The caller has checked that it is valid.
    #[inline]
    pub fn obj(&self, o: Obj) -> &Object {
        self.get(o).expect("valid object")
    }
    pub fn obj_mut(&mut self, o: Obj) -> &mut Object {
        Arc::make_mut(self.objects[o as usize].as_mut().expect("valid object"))
    }
    pub fn max_object(&self) -> Obj {
        self.objects.len() as Obj - 1
    }
    pub fn has_flag(&self, o: Obj, f: u32) -> bool {
        self.get(o).is_some_and(|x| x.flags & f != 0)
    }
    #[inline]
    pub fn is_wizard(&self, o: Obj) -> bool {
        self.has_flag(o, FLAG_WIZARD)
    }
    pub fn is_programmer(&self, o: Obj) -> bool {
        self.has_flag(o, FLAG_PROGRAMMER)
    }
    pub fn is_user(&self, o: Obj) -> bool {
        self.has_flag(o, FLAG_USER)
    }
    pub fn controls(&self, who: Obj, what: Obj) -> bool {
        self.is_wizard(who) || who == self.obj(what).owner
    }
    pub fn object_allows(&self, o: Obj, who: Obj, f: u32) -> bool {
        self.obj(o).flags & f != 0 || self.controls(who, o)
    }
    pub fn set_flag(&mut self, o: Obj, f: u32, on: bool) {
        let x = self.obj_mut(o);
        if on {
            x.flags |= f;
        } else {
            x.flags &= !f;
        }
        if f == FLAG_USER {
            self.users.retain(|u| on || *u != o);
            if on && !self.users.contains(&o) {
                self.users.push(o);
            }
        }
    }

    pub fn create(&mut self) -> Obj {
        self.objects.push(Some(Arc::new(Object::new())));
        self.max_object()
    }
    /// Remove an object that has no relations left.
    pub fn destroy(&mut self, o: Obj) {
        self.clear_verb_cache();
        self.users.retain(|u| *u != o);
        self.objects[o as usize] = None;
    }
    pub fn reset_max_object(&mut self) {
        while matches!(self.objects.last(), Some(None)) {
            self.objects.pop();
        }
    }
    pub fn renumber(&mut self, old: Obj) -> Obj {
        self.clear_verb_cache();
        let Some(new) = self.objects[..old as usize].iter().position(Option::is_none) else {
            return old;
        };
        let new = new as Obj;
        self.objects.swap(old as usize, new as usize);
        let (parent, location) = (self.obj(new).parent, self.obj(new).location);
        let swap = |v: &mut Vec<Obj>| v.iter_mut().filter(|x| **x == old).for_each(|x| *x = new);
        if self.valid(parent) {
            swap(&mut self.obj_mut(parent).children);
        }
        if self.valid(location) {
            swap(&mut self.obj_mut(location).contents);
        }
        for c in self.obj(new).children.clone() {
            self.obj_mut(c).parent = new;
        }
        for c in self.obj(new).contents.clone() {
            self.obj_mut(c).location = new;
        }
        swap(&mut self.users);
        let fix = |o: &mut Obj| {
            if *o == new {
                *o = NOTHING;
            } else if *o == old {
                *o = new;
            }
        };
        for i in 0..self.objects.len() as Obj {
            if self.valid(i) {
                let o = self.obj_mut(i);
                fix(&mut o.owner);
                o.verbs.iter_mut().for_each(|v| fix(&mut v.owner));
                o.propvals.iter_mut().for_each(|p| fix(&mut p.owner));
            }
        }
        new
    }

    pub fn change_location(&mut self, o: Obj, to: Obj) {
        let from = self.obj(o).location;
        if self.valid(from) {
            self.obj_mut(from).contents.retain(|x| *x != o);
        }
        if self.valid(to) {
            self.obj_mut(to).contents.push(o);
        }
        self.obj_mut(o).location = to;
    }

    /// The object and its ancestors, nearest first.
    pub fn ancestry(&self, o: Obj) -> impl Iterator<Item = (Obj, &Object)> {
        let mut next = o;
        std::iter::from_fn(move || {
            let id = next;
            let x = self.get(id)?;
            next = x.parent;
            Some((id, x))
        })
    }

    /// Returns false if a property name would then be defined twice.
    pub fn change_parent(&mut self, o: Obj, parent: Obj) -> bool {
        let names: Vec<MStr> =
            self.ancestry(parent).flat_map(|(_, a)| a.propdefs.iter().cloned()).collect();
        if names.iter().any(|n| self.defined_at_or_below(n, o)) {
            return false;
        }
        self.clear_verb_cache();
        let old_parent = self.obj(o).parent;
        if self.valid(old_parent) {
            self.obj_mut(old_parent).children.retain(|x| *x != o);
        }
        if self.valid(parent) {
            self.obj_mut(parent).children.push(o);
        }
        self.obj_mut(o).parent = parent;

        // Keep the values that come from the nearest common ancestor.
        let olds: Vec<Obj> = self.ancestry(old_parent).map(|a| a.0).collect();
        let common = self.ancestry(parent).map(|a| a.0).find(|a| olds.contains(a));
        let ncommon = common.map_or(0, |c| self.count_props(c));
        let nold = self.count_props(old_parent) - ncommon;
        let nnew = self.count_props(parent) - ncommon;
        self.fix_props(o, 0, nold, nnew);
        true
    }
    fn fix_props(&mut self, o: Obj, parent_local: usize, old: usize, new: usize) {
        let parent = self.obj(o).parent;
        let mut add = vec![];
        if new > 0 {
            add = self.obj(parent).propvals[parent_local..parent_local + new].to_vec();
        }
        let me = self.obj_mut(o);
        let local = parent_local + me.propdefs.len();
        for p in &mut add {
            p.value = Var::Clear;
            if p.perms & PF_CHOWN != 0 {
                p.owner = me.owner;
            }
        }
        me.propvals.splice(local..local + old, add);
        for c in me.children.clone() {
            self.fix_props(c, local, old, new);
        }
    }

    pub fn object_bytes(&self, o: Obj) -> usize {
        let x = self.obj(o);
        let mut n = 88 + x.name.as_str().len() + 1;
        for v in &x.verbs {
            n += 40 + v.names.as_str().len() + 1 + v.program.as_ref().map_or(0, |p| p.bytes());
        }
        n += x.propdefs.iter().map(|p| 17 + p.as_str().len()).sum::<usize>();
        n + x.propvals.iter().map(|p| 8 + p.value.bytes()).sum::<usize>()
    }

    // ---- Properties ----

    pub fn count_props(&self, o: Obj) -> usize {
        self.ancestry(o).map(|(_, x)| x.propdefs.len()).sum()
    }
    fn defined_at_or_below(&self, name: &MStr, o: Obj) -> bool {
        let x = self.obj(o);
        let h = name.hash_ci();
        x.propdefs.iter().any(|p| p.hash_ci() == h && p.eq_ci(name))
            || x.children.iter().any(|c| self.defined_at_or_below(name, *c))
    }

    /// Find a property on a valid object.
    pub fn find_prop(&self, o: Obj, name: &MStr) -> Option<PropRef> {
        if let Some(b) = builtin_prop(name) {
            return Some(PropRef::Builtin(b));
        }
        let h = name.hash_ci();
        let mut slot = 0;
        for (definer, x) in self.ancestry(o) {
            for p in &x.propdefs {
                if p.hash_ci() == h && p.eq_ci(name) {
                    return Some(PropRef::Slot { definer, slot });
                }
                slot += 1;
            }
        }
        None
    }
    /// The value, after inheritance through clear properties.
    pub fn prop_value(&self, o: Obj, p: PropRef) -> Var {
        match p {
            PropRef::Builtin(b) => self.builtin_value(o, b),
            PropRef::Slot { mut slot, .. } => {
                let mut x = self.obj(o);
                while let Var::Clear = x.propvals[slot].value {
                    slot -= x.propdefs.len();
                    x = self.obj(x.parent);
                }
                x.propvals[slot].value.clone()
            }
        }
    }
    fn builtin_value(&self, o: Obj, b: BuiltinProp) -> Var {
        let x = self.obj(o);
        let flag = |f| Var::bool(x.flags & f != 0);
        match b {
            BuiltinProp::Name => Var::Str(x.name.clone()),
            BuiltinProp::Owner => Var::Obj(x.owner),
            BuiltinProp::Programmer => flag(FLAG_PROGRAMMER),
            BuiltinProp::Wizard => flag(FLAG_WIZARD),
            BuiltinProp::R => flag(FLAG_READ),
            BuiltinProp::W => flag(FLAG_WRITE),
            BuiltinProp::F => flag(FLAG_FERTILE),
            BuiltinProp::Location => Var::Obj(x.location),
            BuiltinProp::Contents => Var::list(x.contents.iter().map(|c| Var::Obj(*c)).collect()),
        }
    }
    /// Read a property without a permission check.
    pub fn read(&self, o: Obj, name: &str) -> Option<Var> {
        if !self.valid(o) {
            return None;
        }
        self.find_prop(o, &name.into()).map(|p| self.prop_value(o, p))
    }
    pub fn propval(&self, o: Obj, slot: usize) -> &PropVal {
        &self.obj(o).propvals[slot]
    }
    pub fn prop_allows(&self, o: Obj, slot: usize, who: Obj, f: u32) -> bool {
        let p = self.propval(o, slot);
        p.perms & f != 0 || who == p.owner || self.is_wizard(who)
    }

    /// Returns false if the name is in use above or below the object.
    pub fn add_prop(&mut self, o: Obj, name: MStr, value: Var, owner: Obj, perms: u32) -> bool {
        if self.find_prop(o, &name).is_some() || self.defined_at_or_below(&name, o) {
            return false;
        }
        let x = self.obj_mut(o);
        x.propdefs.push(name);
        let at = x.propdefs.len() - 1;
        self.insert_prop(o, at, PropVal { value, owner, perms });
        true
    }
    fn insert_prop(&mut self, o: Obj, at: usize, pv: PropVal) {
        let x = self.obj_mut(o);
        let mut mine = pv.clone();
        if mine.perms & PF_CHOWN != 0 {
            mine.owner = x.owner;
        }
        x.propvals.insert(at, mine);
        let below = PropVal { value: Var::Clear, ..pv };
        for c in x.children.clone() {
            let n = self.obj(c).propdefs.len();
            self.insert_prop(c, n + at, below.clone());
        }
    }
    pub fn delete_prop(&mut self, o: Obj, name: &MStr) -> bool {
        let Some(at) = self.obj(o).propdefs.iter().position(|p| p.eq_ci(name)) else {
            return false;
        };
        self.obj_mut(o).propdefs.remove(at);
        self.remove_prop(o, at);
        true
    }
    fn remove_prop(&mut self, o: Obj, at: usize) {
        let x = self.obj_mut(o);
        x.propvals.remove(at);
        for c in x.children.clone() {
            let n = self.obj(c).propdefs.len();
            self.remove_prop(c, n + at);
        }
    }
    pub fn rename_prop(&mut self, o: Obj, old: &MStr, new: &MStr) -> bool {
        let Some(at) = self.obj(o).propdefs.iter().position(|p| p.eq_ci(old)) else {
            return false;
        };
        if !old.eq_ci(new)
            && (self.find_prop(o, new).is_some() || self.defined_at_or_below(new, o))
        {
            return false;
        }
        self.obj_mut(o).propdefs[at] = new.clone();
        true
    }

    // ---- Verbs ----

    pub fn clear_verb_cache(&mut self) {
        self.verb_cache.clear();
        self.cache_stats[3] += 1;
    }
    pub fn verb(&self, r: VerbRef) -> &Verb {
        &self.obj(r.0).verbs[r.1]
    }
    pub fn verb_mut(&mut self, r: VerbRef) -> &mut Verb {
        self.clear_verb_cache();
        &mut self.obj_mut(r.0).verbs[r.1]
    }
    pub fn verb_allows(&self, r: VerbRef, who: Obj, f: u32) -> bool {
        let v = self.verb(r);
        v.flags() & f != 0 || who == v.owner || self.is_wizard(who)
    }

    /// Find an executable verb by name, for a call from a program.
    pub fn find_callable(&mut self, o: Obj, name: &MStr) -> Option<VerbRef> {
        let first = self.ancestry(o).find(|(_, x)| !x.verbs.is_empty())?.0;
        let key = (first, name.hash_ci());
        if let Some((n, r)) = self.verb_cache.get(&key) {
            if n.eq_ci(name) {
                self.cache_stats[if r.is_some() { 0 } else { 1 }] += 1;
                return *r;
            }
        }
        self.cache_stats[2] += 1;
        let r = self.ancestry(first).find_map(|(id, x)| {
            let i = x
                .verbs
                .iter()
                .position(|v| v.perms & VF_EXEC != 0 && verb_match(&v.names, name))?;
            Some((id, i))
        });
        if self.verb_cache.len() > 100_000 {
            self.verb_cache.clear();
        }
        self.verb_cache.insert(key, (name.clone(), r));
        r
    }
    /// Find a verb that matches a typed command.
    pub fn find_command(&self, o: Obj, name: &str, d: u32, prep: i64, i: u32) -> Option<VerbRef> {
        self.ancestry(o).find_map(|(id, x)| {
            let at = x.verbs.iter().position(|v| {
                (v.dobj() == ASPEC_ANY || v.dobj() == d)
                    && (v.prep == PREP_ANY || v.prep == prep)
                    && (v.iobj() == ASPEC_ANY || v.iobj() == i)
                    && verb_match(&v.names, name)
            })?;
            Some((id, at))
        })
    }
    /// Find a verb on this object only.
    pub fn find_defined(&self, o: Obj, name: &str, numbers: bool) -> Option<VerbRef> {
        let num = if numbers { name.parse::<usize>().ok() } else { None };
        let i = self
            .obj(o)
            .verbs
            .iter()
            .enumerate()
            .position(|(i, v)| Some(i) == num || verb_match(&v.names, name))?;
        Some((o, i))
    }
}

pub fn builtin_prop(name: &str) -> Option<BuiltinProp> {
    use BuiltinProp::*;
    const NAMES: [(&str, BuiltinProp); 9] = [
        ("name", Name), ("owner", Owner), ("programmer", Programmer), ("wizard", Wizard),
        ("r", R), ("w", W), ("f", F), ("location", Location), ("contents", Contents),
    ];
    NAMES
        .iter()
        .find(|(n, _)| n.len() == name.len() && n.eq_ignore_ascii_case(name))
        .map(|x| x.1)
}

/// Match a word with a verb's name list. In each name, `*` marks the point
/// after which the rest is optional.
pub fn verb_match(names: &str, word: &str) -> bool {
    #[derive(PartialEq)]
    enum Star {
        None,
        Inner,
        End,
    }
    let (v, w) = (names.as_bytes(), word.as_bytes());
    let mut i = 0;
    while i < v.len() {
        let mut j = 0;
        let mut star = Star::None;
        loop {
            while i < v.len() && v[i] == b'*' {
                i += 1;
                star = if i == v.len() || v[i] == b' ' { Star::End } else { Star::Inner };
            }
            if i == v.len()
                || v[i] == b' '
                || j == w.len()
                || !w[j].eq_ignore_ascii_case(&v[i])
            {
                break;
            }
            i += 1;
            j += 1;
        }
        let hit = if j == w.len() {
            star != Star::None || i == v.len() || v[i] == b' '
        } else {
            star == Star::End
        };
        if hit {
            return true;
        }
        while i < v.len() && v[i] != b' ' {
            i += 1;
        }
        while i < v.len() && v[i] == b' ' {
            i += 1;
        }
    }
    false
}

/// Find the first preposition in a list of words: (preposition, first, last).
pub fn find_prep(argv: &[String]) -> Option<(i64, usize, usize)> {
    (0..argv.len()).find_map(|i| prep_at(&argv[i..]).map(|(p, n)| (p, i, i + n - 1)))
}
fn prep_at(argv: &[String]) -> Option<(i64, usize)> {
    PREPS.iter().enumerate().find_map(|(p, names)| {
        names.split('/').find_map(|alias| {
            let n = alias.split(' ').count();
            let hit = n <= argv.len()
                && alias.split(' ').zip(argv).all(|(a, b)| a.eq_ignore_ascii_case(b));
            hit.then_some((p as i64, n))
        })
    })
}
/// Parse a preposition specifier: a phrase, a phrase list, or a number.
pub fn match_prep(s: &str) -> Option<i64> {
    let t = s.strip_prefix('#').unwrap_or(s);
    if !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit()) {
        return t.parse().ok().filter(|n| *n < PREPS.len() as i64);
    }
    let argv = words(t.split('/').next().unwrap());
    // The whole phrase must match.
    PREPS
        .iter()
        .position(|names| {
            names.split('/').any(|a| a.eq_ignore_ascii_case(&argv.join(" ")))
        })
        .map(|p| p as i64)
}
pub fn prep_name(p: i64) -> &'static str {
    match p {
        PREP_NONE => "none",
        PREP_ANY => "any",
        p => PREPS.get(p as usize).copied().unwrap_or("none"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verb_names() {
        for (names, word, yes) in [
            ("foo*bar", "foo", true), ("foo*bar", "fooba", true), ("foo*bar", "foobarx", false),
            ("foo*bar", "fo", false), ("foo*", "foozle", true), ("*", "x", true),
            ("get take", "take", true), ("get take", "tak", false), ("co*nnect @co*nnect", "@conn", true),
        ] {
            assert_eq!(verb_match(names, word), yes, "{names} {word}");
        }
    }
    #[test]
    fn prepositions() {
        assert_eq!(match_prep("on top of"), Some(4));
        assert_eq!(match_prep("in/inside/into"), Some(3));
        assert_eq!(match_prep("#1"), Some(1));
        assert_eq!(match_prep("15"), None);
        let w: Vec<String> = "ball in front of box".split(' ').map(Into::into).collect();
        assert_eq!(find_prep(&w), Some((2, 1, 3)));
    }
}
