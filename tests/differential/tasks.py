"""Suspend tasks on each server, then finish them on the other one.

usage: tasks.py ORACLE_DIR CORE_DB

The saved form of a suspended task has byte offsets into the compiled code.
This works only if both servers compile each program to the same layout.
"""
import os, shutil, subprocess, sys, time
from moo import Moo, quote

HERE = os.path.dirname(os.path.abspath(__file__))
NEW = os.path.join(HERE, "../../target/release/ferromoo")
DIR = "/tmp/tasks"
MANY = " ".join("v%d = %d;" % (i, i) for i in range(60))
LITS = " ".join('s = "literal %d";' % i for i in range(300))

VERBS = {
    "plain": 'suspend(@args); return "done";',
    "loops": 'r = {}; for x in ({"a", "b", "c"}) for i in [1..3] if (i == 2 && x == "b") suspend(@args); continue x; elseif (x == "c") break x; endif r = {@r, {x, i}}; endfor endfor n = 0; while w (n < 5) n = n + 1; if (n == 3) suspend(0); endif endwhile return {r, n, w};',
    "catch": 'x = `suspend(@args) || raise(E_DIV) ! E_DIV => "caught"\'; try suspend(0); y = 1 / 0; except e (E_TYPE) y = 1; except e (E_DIV, E_PERM) suspend(0); y = e[1..3]; endtry return {x, y};',
    "fin": 'r = {}; for i in [1..3] try suspend(@args); if (i == 2) break; endif finally suspend(0); r = {@r, i}; endtry endfor try try return {r, "inner"}; finally suspend(0); r = {@r, "f"}; endtry finally #2.log = {@#2.log, r}; endtry',
    "nested": 'return {verb, #2:loops(@args), #2:catch(0), callers()};',
    "scatter": '{a, ?b = suspend(@args), @c} = {1}; {d, ?e = d + 1, ?f = e + 1} = {5}; return {a, b, c, d, e, f};',
    "index": 'l = {1, {2, 3}, "abc"}; l[2][$] = (suspend(@args) || {9, 9}); l[$][2..$] = (suspend(0) || "ZZ"); return {l, l[$ - 1][$][$], (suspend(0) || 5) in {4, 5}};',
    "eval": 'return eval("suspend(" + tostr(@args) + "); x = 3; suspend(0); return {x, this, verb};");',
    "callfn": 'return call_function("eval", "suspend(" + tostr(@args) + "); return 7;");',
    "wide": MANY + ' suspend(@args); return {v0, v31, v45, v59};',
    "literals": LITS + ' if (suspend(@args)) return 1; else suspend(0); return s; endif',
    "pass": 'return `pass(@args) ! ANY\';',
    "forked": 'fork f (args[1]) try #2.log = {@#2.log, {verb, args, f == task_id()}}; suspend(0); for k in [1..2] suspend(0); #2.log = {@#2.log, {"fork", k}}; endfor finally suspend(0); #2.log = {@#2.log, "end"}; endtry endfork return "forked";',
    "mover": 'o = create($thing); o:set_name("m"); return {move(o, #2.box), o.location == #2.box, recycle(o), valid(o)};',
}
ORDER = [v for v in VERBS]

def setup(m, delay):
    out = m.cmd(';;add_property(#2, "log", {}, {#2, "r"}); add_property(#2, "box", create($container), {#2, "r"}); add_property(#2, "res", {}, {#2, "r"}); return max_object();')
    assert out[-1].startswith("=> "), out
    for n, code in VERBS.items():
        assert m.cmd(';add_verb(#2, {#2, "rxd", "%s"}, {"this", "none", "this"})' % n) == ["=> 0"]
        r = m.cmd(';set_verb_code(#2, "%s", {%s})' % (n, quote(code)))
        assert r == ["=> {}"], r
    # These verbs suspend inside move() and recycle().
    for n in ("accept", "enterfunc", "exitfunc"):
        assert m.cmd(';add_verb(#2.box, {#2, "rxd", "%s"}, {"this", "none", "this"})' % n) == ["=> 0"]
        assert m.cmd(';set_verb_code(#2.box, "%s", {"suspend(%d); return 1;"})' % (n, delay if n == "accept" else 0)) == ["=> {}"]
    for n in ORDER:
        m.cmd(';;fork (0) r = `#2:%s(%d) ! ANY\'; #2.res = {@#2.res, {"%s", r}}; endfork' % (n, delay, n))
    time.sleep(1.5)

def results(m):
    m.cmd(';;#2.res = $list_utils:sort_alist(#2.res);')
    return ["\n".join(m.cmd(';;r = {}; for x in (#2.res) if (x[1] == "%s") r = {@r, x}; endif endfor return r;' % n)) for n in ORDER] + m.cmd(";#2.log")

def start(kind, oracle, db, port):
    if kind == "old":
        args = [oracle + "/moo", "-l", db + ".log", db, db + ".out", str(port)]
    else:
        args = [NEW, "serve", "--db", db, "--int32", "--classic-crypt", "--ssh", "off", "--web", "off", "--telnet", "127.0.0.1:%d" % port]
    p = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=open(db + ".err", "w"))
    time.sleep(1.5)
    return p, Moo(port)

def main():
    oracle, core = sys.argv[1:3]
    shutil.rmtree(DIR, ignore_errors=True); os.mkdir(DIR)
    # No restart: the reference result.
    shutil.copy(core, DIR + "/ref.db")
    p, m = start("old", oracle, DIR + "/ref.db", 7801)
    setup(m, 2); time.sleep(14); want = results(m); p.kill()
    if "-v" in sys.argv: print("\n".join(want))
    failed = 0
    for a, b, port in (("old", "new", 7802), ("new", "old", 7804), ("new", "new", 7806)):
        db = "%s/%s-%s.db" % (DIR, a, b)
        shutil.copy(core, db)
        p, m = start(a, oracle, db, port)
        setup(m, 6)
        m.send(";shutdown()"); p.wait(20)
        saved = db + ".out" if a == "old" else db
        p, m = start(b, oracle, saved, port + 1)
        time.sleep(24); got = results(m); p.kill()
        n = 0
        for v, x, y in zip(ORDER + ["log"], want, got):
            # The delay is an argument, so it is in the log.
            if x.replace("{2}", "{6}") != y:
                n += 1; print("%s -> %s  %s\n  want %s\n  got  %s" % (a, b, v, x[:400], y[:400]))
        print("%s -> %s: %d of %d programs finished the same way" % (a, b, len(want) - n, len(want)))
        failed += n
    sys.exit(failed > 0)
main()
