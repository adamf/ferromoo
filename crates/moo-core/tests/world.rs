//! Tests on a small world. The expected values come from LambdaMOO 1.8.1.

use std::sync::{Arc, Mutex};

use moo_core::creds::Creds;
use moo_core::dbio;
use moo_core::value::Obj;
use moo_core::vm::Outcome;
use moo_core::world::{Collector, NoHooks, Options, World};

/// The System Object, the root class, a room, a wizard and a programmer.
const DB: &str = include_str!("small.db");
const WIZ: Obj = 3;
const PROG: Obj = 4;

fn world_from(data: &[u8]) -> World {
    let (snap, warnings) = dbio::read(data).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let creds = Arc::new(Mutex::new(Creds::default()));
    let mut w = World::new(snap, Options::default(), creds, Box::new(NoHooks { verbose: false }));
    w.stray = Some(vec![]);
    w
}
fn world() -> World {
    world_from(DB.as_bytes())
}
fn eval(w: &mut World, who: Obj, code: &str) -> String {
    match w.eval_as(who, code) {
        Ok((Outcome::Done, v, _)) => v.literal(),
        Ok((o, ..)) => format!("{o:?}: {}", std::mem::take(w.stray.as_mut().unwrap()).join(" | ")),
        Err(e) => e.join("; "),
    }
}
fn saved(w: &World) -> Vec<u8> {
    let mut out = vec![];
    w.snapshot().write(&mut out).unwrap();
    out
}

#[test]
fn language() {
    let mut w = world();
    for (code, want) in [
        ("return {1 + 2 * 3, 2 ^ 3 ^ 2, -7 / 2, -7 % 3, 7.0 / 2.0};", "{7, 512, -3, -1, 3.5}"),
        ("x = {1, {2, 3}, \"abc\"}; x[2][$] = 9; x[3][1..2] = \"Z\"; return x;", "{1, {2, 9}, \"Zc\"}"),
        ("{a, ?b = a + 1, @c} = {5}; {?d = 1, e} = {7}; return {a, b, c, d, e};", "{5, 6, {}, 1, 7}"),
        ("return `1 / 0 ! E_DIV => \"div\"';", "\"div\""),
        ("return `{}[1] ! ANY';", "E_RANGE"),
        ("try return 1; finally x = 2; endtry", "1"),
        ("r = {}; for i in [1..5] if (i == 2) continue; elseif (i == 4) break; endif r = {@r, i}; endfor return r;", "{1, 3}"),
        ("n = 0; while outer (1) while (1) n = n + 1; if (n > 3) break outer; endif endwhile endwhile return n;", "4"),
        ("try raise(E_PERM, \"no\", 5); except e (E_TYPE, E_PERM) return e[1..3]; endtry", "{E_PERM, \"no\", 5}"),
        ("return \"foo\" == \"FOO\" && !equal(\"foo\", \"FOO\") && \"b\" in {\"a\", \"B\"};", "2"),
        ("return eval(\"return 1 ? 2 | 3 ? 4 | 5;\");", "{0, {\"Line 1:  syntax error\"}}"),
        ("return length(\"na\u{ef}ve\") + index(\"\u{e9}x\", \"x\");", "7"),
        ("return 9223372036854775807 + 1;", "-9223372036854775808"),
        ("return x;", "Aborted: #3 <- #-1:Input to EVAL, line 1:  Variable not found | #3 <- (End of traceback)"),
    ] {
        assert_eq!(eval(&mut w, WIZ, code), want, "{code}");
    }
}

#[test]
fn builtins() {
    let mut w = world();
    for (code, want) in [
        ("match(\"foobar\", \"o*%(b%)\")[1..3]", "{2, 4, {{4, 4}, {0, -1}, {0, -1}, {0, -1}, {0, -1}, {0, -1}, {0, -1}, {0, -1}, {0, -1}}}"),
        ("rmatch(\"foobar\", \"o*\")[1..2]", "{7, 6}"),
        ("substitute(\"<%1>\", match(\"hello world\", \"%(w[a-z]+%)\"))", "\"<world>\""),
        ("match(\"x\", \"%(\")", "E_INVARG"),
        ("tostr(1.0, #2, E_PERM, {1}, \"x\")", "\"1.0#2Permission denied{list}x\""),
        ("crypt(\"foobar\", \"J3\")", "\"J3fSFQfgkp26w\""),
        ("crypt(\"pw\", crypt(\"pw\")) == crypt(\"no\", crypt(\"pw\"))", "0"),
        ("(h = crypt(\"pw\")) && equal(h, crypt(\"pw\", h))", "1"),
        ("{toint(\"1e3\"), toint(\"12x\"), toobj(\"#7\"), tofloat(\"2\")}", "{1000, 0, #7, 2.0}"),
        ("encode_binary(1, \"a~\", {10})", "\"~01a~7E~0A\""),
        ("decode_binary(\"a~0Ab\")", "{\"a\", 10, \"b\"}"),
        ("floatstr(1.0 / 3.0, 4, 1)", "\"3.3333e-01\""),
        ("string_hash(\"x\")", "\"9DD4E461268C8034F5C8564E155C67A6\""),
        ("chr(10)", "E_INVARG"),
        ("function_info(\"notify\")", "{\"notify\", 2, 3, {1, 2, -1}}"),
    ] {
        assert_eq!(eval(&mut w, WIZ, &format!("return `{code} ! ANY';")), want, "{code}");
    }
}

#[test]
fn permissions() {
    let mut w = world();
    let setup = "o = create(#1); o.name = \"box\"; o.r = 0; add_property(o, \"open\", 1, {#3, \"r\"}); \
                 add_property(o, \"secret\", 2, {#3, \"\"}); add_property(o, \"wiki\", 3, {#3, \"rw\"}); \
                 add_verb(o, {#3, \"xd\", \"hidden\"}, {\"this\", \"none\", \"this\"}); \
                 set_verb_code(o, \"hidden\", {\"return caller_perms();\"}); return o;";
    assert_eq!(eval(&mut w, WIZ, setup), "#5");
    for (code, want) in [
        ("#5.open", "1"),
        ("#5.secret", "E_PERM"),
        ("#5.open = 5", "E_PERM"),
        ("#5.wiki = 5", "5"),
        ("#5.name = \"x\"", "E_PERM"),
        ("#5.owner = #4", "E_PERM"),
        ("#4.wizard = 1", "E_PERM"),
        ("properties(#5)", "E_PERM"),
        ("verb_code(#5, \"hidden\")", "E_PERM"),
        ("#5:hidden()", "#4"),
        ("set_verb_code(#5, \"hidden\", {})", "E_PERM"),
        ("add_verb(#4, {#3, \"x\", \"v\"}, {\"this\", \"none\", \"this\"})", "E_PERM"),
        ("set_task_perms(#3)", "E_PERM"),
        ("recycle(#5)", "E_PERM"),
        ("create(#5)", "E_PERM"),
        ("create(#1, #3)", "E_PERM"),
        ("shutdown()", "E_PERM"),
        ("notify(#3, \"x\")", "E_PERM"),
        ("create_token(#3)", "E_PERM"),
        ("credentials(#3)", "E_PERM"),
        ("add_ssh_key(#3, \"x\")", "E_PERM"),
        ("length(create_token(#4))", "47"),
        ("open_network_connection(\"x\", 1)", "E_PERM"),
    ] {
        assert_eq!(eval(&mut w, PROG, &format!("return `{code} ! ANY';")), want, "{code}");
    }
}

#[test]
fn inheritance_of_properties() {
    let mut w = world();
    let code = "a = create(#1); b = create(a); c = create(#1); add_property(a, \"p\", 1, {#3, \"rc\"}); \
                add_property(c, \"q\", 2, {#3, \"r\"}); r = {b.p, is_clear_property(b, \"p\")}; b.p = 5; a.p = 7; \
                r = {@r, b.p}; clear_property(b, \"p\"); r = {@r, b.p}; chparent(b, c); \
                return {@r, b.q, `b.p ! ANY', `add_property(#1, \"q\", 0, {#3, \"\"}) ! ANY'};";
    assert_eq!(eval(&mut w, WIZ, code), "{1, 1, 5, 7, 2, E_PROPNF, E_INVARG}");
}

#[test]
fn limits() {
    let mut w = world();
    assert!(eval(&mut w, WIZ, "while (1) endwhile").contains("Task ran out of ticks"));
    assert_eq!(eval(&mut w, WIZ, "s = \"xxxxxxxx\"; while (1) s = `s + s ! ANY'; if (typeof(s) == ERR) return s; endif endwhile"), "E_QUOTA");
    assert_eq!(eval(&mut w, WIZ, "l = {1, 2}; for i in [1..100] l = {l, l}; endfor return `toliteral(l) ! ANY';"), "E_QUOTA");
    // A long value nests deeply. Printing and freeing it must not overflow the stack.
    let deep = "l = {}; for i in [1..5000] l = {l}; endfor return length(toliteral(l));";
    let h = std::thread::Builder::new().stack_size(64 << 20);
    h.spawn(move || assert_eq!(eval(&mut world(), WIZ, deep), "10002")).unwrap().join().unwrap();
}

#[test]
fn the_database_survives_a_round_trip() {
    let mut w = world();
    eval(&mut w, WIZ, "o = create(#1); add_property(o, \"p\", {1, 2.5, \"\u{e9}\", E_PERM, #-1}, {#3, \"rw\"}); fork (100) x = 1; endfork");
    // The first load drops the variables that a forked task does not use, as
    // LambdaMOO does. After that, nothing changes.
    let text = |w: &World| String::from_utf8(saved(w)).unwrap();
    let a = text(&world_from(&saved(&w)));
    assert!(a.contains("1 queued tasks") && a.contains('\u{e9}'));
    assert_eq!(a, text(&world_from(a.as_bytes())));
}

#[test]
fn a_suspended_task_survives_a_restart() {
    let mut w = world();
    let code = "add_property(#0, \"log\", {}, {#3, \"r\"}); for i in [1..3] try suspend(0); if (i == 2) break; endif \
                finally suspend(0); #0.log = {@#0.log, i}; endtry endfor #0.log = {@#0.log, `suspend(0) || 1 / 0 ! E_DIV'};";
    assert!(eval(&mut w, WIZ, code).starts_with("Blocked"));
    // Save and load the world between all of its steps.
    for _ in 0..20 {
        w = world_from(&saved(&w));
        w.run_ready_task();
    }
    assert_eq!(eval(&mut w, WIZ, "return {#0.log, queued_tasks()};"), "{{1, 2, E_DIV}, {}}");
}

#[test]
fn commands_and_logins() {
    let mut w = world();
    let out = Arc::new(Collector::default());
    let id = w.open(out.clone(), "test".into(), 0, true, false);
    let said = |out: &Collector| std::mem::take(&mut *out.0.lock().unwrap());
    // A failed password, then a good one.
    w.receive(id, "connect prog wrong".into(), None);
    while w.run_ready_task() {}
    assert_eq!(said(&out), ["No."]);
    w.receive(id, "connect prog secret".into(), None);
    while w.run_ready_task() {}
    assert_eq!(said(&out), ["*** Connected ***"]);
    w.receive(id, "put lamp in here".into(), None);
    while w.run_ready_task() {}
    assert_eq!(said(&out), ["put: lamp | in | here #2"]);
    assert!(w.check_password("test", "prog", "secret").is_ok());
    assert_eq!(w.check_password("test", "prog", "bad"), Err(vec!["No.".to_string()]));
    // The core can refuse a key or a token.
    let hook = "add_verb(#0, {#3, \"xd\", \"do_credential_login\"}, {\"this\", \"none\", \"this\"}); \
                return set_verb_code(#0, \"do_credential_login\", {\"return args[1] == #3 ? #3 | 0;\"});";
    assert_eq!(eval(&mut w, WIZ, hook), "{}");
    let a = w.open(Arc::new(Collector::default()), "a".into(), 0, true, false);
    assert!(!w.login(a, PROG, false));
    let b = w.open(Arc::new(Collector::default()), "b".into(), 0, true, false);
    assert!(w.login(b, WIZ, false));
    assert_eq!(w.player_of(b), Some(WIZ));
}
