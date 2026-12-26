"""Run random MOO programs on two servers and compare what they do.

usage: fuzz.py REFERENCE_PORT NEW_PORT [COUNT] [SEED]

Both servers must run LambdaCore with a wizard who has no password. Run the
new server with --int32 --classic-crypt.
"""
import random, sys
from moo import Moo, quote

VARS = ["a", "b", "c", "x", "y"]
ERRS = ["E_TYPE", "E_DIV", "E_RANGE", "E_ARGS", "E_INVARG", "E_VARNF", "E_PERM", "E_NONE"]
STRS = ["", "a", "foobar", "Foo Bar", "aXbXc", "%1", "[a-c]*", "hello world", "x\\\\y", "12", "3.5"]
PATS = ["o*", "%(o+%)b", "[a-z]+", "%w+", "%<b", "a%|b", "%(a%|b%)*c", ".", "^f", "r$", "[^a-m]+", "%(%w%)%1", "x?", "%bw", "[]a]", "*", "a**", "%(", "b%", "f.*b", "%W", "o%{", "l%(.*%)l"]

class Gen:
    def __init__(self, r): self.r = r; self.depth = 0; self.loops = 0
    def pick(self, *a): return self.r.choice(a)
    def int(self): return str(self.r.choice([0, 1, 2, 3, 5, -1, -2, 7, 100, 132, 133, -10, -11, 2147483647, -2147483648, self.r.randint(-1000, 1000)]))
    def float(self): return self.r.choice(["0.25", "1.0", "1.5", "3.14159", "1e10", "1.0e-7", "123456.789", "2.5e20", ".5", "4.", "1e300"])
    def atom(self):
        k = self.r.randrange(10)
        if k < 3: return self.int()
        if k == 3: return self.float()
        if k == 4: return quote(self.r.choice(STRS).replace("\\\\", "\\"))
        if k == 5: return self.r.choice(["#0", "#-1", "#2", "#1", "player", "$nothing"])
        if k == 6: return self.r.choice(ERRS)
        if k == 7: return "{}"
        return self.r.choice(VARS)
    def args(self, n=None):
        n = self.r.randrange(4) if n is None else n
        return ", ".join(("@" if self.r.random() < .15 else "") + self.expr() for _ in range(n))
    def scat(self):
        parts = []; rest = False
        for _ in range(self.r.randint(1, 4)):
            v = self.r.choice(VARS); k = self.r.random()
            if k < .5: parts.append(v)
            elif k < .85: parts.append("?" + v + (" = " + self.expr() if self.r.random() < .6 else ""))
            elif not rest: parts.append("@" + v); rest = True
        return "{" + ", ".join(parts or ["a"]) + "}"
    def expr(self):
        self.depth += 1
        try:
            if self.depth > 5: return self.atom()
            k = self.r.randrange(24)
            e = self.expr
            if k < 5: return self.atom()
            if k < 9: return "(%s %s %s)" % (e(), self.pick("+", "-", "*", "/", "%", "^", "==", "!=", "<", "<=", ">", ">=", "in", "&&", "||"), e())
            if k == 9: return "%s %s %s" % (self.atom(), self.pick("+", "-", "*", "==", "<", "&&", "||", "in", "^"), self.atom())
            if k == 10: return "(%s ? %s | %s)" % (e(), e(), e())
            if k == 11: return "{%s}" % self.args()
            if k == 12: return self.pick("!", "-") + "(" + e() + ")"
            if k == 13: return "%s[%s]" % (self.r.choice(VARS + ['"foobar"', "{1, 2, {3, 4}}"]), self.idx())
            if k == 14: return "%s[%s..%s]" % (self.r.choice(VARS + ['"foobar"', "{1, 2, {3, 4}}"]), self.idx(), self.idx())
            if k == 15: return "`%s ! %s%s'" % (e(), self.pick("ANY", "E_TYPE", "E_RANGE, E_DIV", "@{E_TYPE, E_VARNF}", "x"), self.pick("", " => " + e()))
            if k == 16: return "(%s = %s)" % (self.r.choice(VARS), e())
            if k == 17: return "(%s = %s)" % (self.scat(), self.pick("{%s}" % self.args(), e()))
            if k == 18: return "(%s[%s] = %s)" % (self.r.choice(VARS), self.idx(), e())
            if k == 19: return "(%s[%s..%s] = %s)" % (self.r.choice(VARS), self.idx(), self.idx(), e())
            if k == 20: return "%s.(%s)" % (self.atom(), self.pick('"name"', '"wizard"', '"nosuch"', '"location"', e()))
            if k == 21: return self.call()
            if k == 22: return "(%s[%s][%s] = %s)" % (self.r.choice(VARS), self.idx(), self.idx(), e())
            return "%s:%s(%s)" % (self.pick("$string_utils", "$list_utils", "#0", "player"), self.pick("nosuch", "explode", "reverse", "capitalize", "english_list", "left"), self.args())
        finally: self.depth -= 1
    def idx(self): return self.r.choice(["1", "2", "$", "$ - 1", "0", "3", "$ + 1", "x", self.expr() if self.depth < 4 else "1"])
    def call(self):
        f = self.r.choice(["tostr", "toliteral", "length", "typeof", "toint", "tofloat", "toobj", "abs", "min", "max", "equal", "is_member", "setadd", "setremove", "listappend", "listinsert", "listdelete", "listset", "index", "rindex", "strcmp", "strsub", "match", "rmatch", "substitute", "floatstr", "sqrt", "sin", "exp", "log", "ceil", "floor", "trunc", "value_bytes", "value_hash", "string_hash", "encode_binary", "decode_binary", "valid", "parent", "children", "raise", "crypt", "atan", "callers", "caller_perms", "call_function", "ctime", "verb_args", "verb_info", "property_info", "is_player", "typeof"])
        s = lambda: quote(self.r.choice(STRS).replace("\\\\", "\\"))
        if self.r.random() < .25: return "%s(%s)" % (f, self.args())
        if f in ("match", "rmatch"): return "%s(%s, %s%s)" % (f, s(), quote(self.r.choice(PATS)), self.pick("", ", 1"))
        if f == "substitute": return "substitute(%s, match(%s, %s))" % (quote(self.r.choice(["%0", "<%1>", "%%", "%2x", "%"])), s(), quote(self.r.choice(PATS)))
        if f in ("index", "rindex"): return "%s(%s, %s%s)" % (f, s(), s(), self.pick("", ", 1"))
        if f == "strsub": return "strsub(%s, %s, %s%s)" % (s(), s(), s(), self.pick("", ", 1"))
        if f == "crypt": return 'crypt(%s, "ab")' % s()
        if f == "ctime": return "ctime(%s)" % self.pick("0", "1000000000", "123456789")
        if f in ("sqrt", "sin", "exp", "log", "ceil", "floor", "trunc", "atan"): return "%s(%s)" % (f, self.pick("0.0", "0.5", "1.0", "2.75"))
        if f == "floatstr": return "floatstr(%s, %s%s)" % (self.float(), self.pick("0", "3", "25", "-1"), self.pick("", ", 1"))
        if f == "call_function": return 'call_function("%s"%s)' % (self.pick("tostr", "length", "nosuch"), self.pick("", ", " + self.expr()))
        if f in ("setadd", "setremove", "listappend", "listinsert"): return "%s({%s}, %s)" % (f, self.args(), self.expr())
        if f in ("listappend", "listinsert", "listset"): return "%s({%s}, %s, %s)" % (f, self.args(), self.expr(), self.int())
        if f in ("callers", "caller_perms"): return f + "()"
        if f == "raise": return "raise(%s%s)" % (self.expr(), self.pick("", ', "msg"', ', "msg", 5'))
        if f in ("equal", "is_member"): return "%s(%s, %s)" % (f, self.expr(), self.expr())
        return "%s(%s)" % (f, self.expr())
    def body(self, n=None):
        return " ".join(self.stmt() for _ in range(self.r.randint(0, 3) if n is None else n))
    def stmt(self):
        self.depth += 1
        try:
            k = self.r.randrange(16) if self.depth < 4 else self.r.randrange(7)
            if k < 5: return "%s = %s;" % (self.r.choice(VARS), self.expr())
            if k < 7: return self.expr() + ";"
            if k == 7: return "if (%s) %s%s%s endif" % (self.expr(), self.body(), self.pick("", " elseif (%s) %s" % (self.expr(), self.body())), self.pick("", " else " + self.body()))
            if k in (8, 9, 10):
                self.loops += 1
                try: b = self.body()
                finally: self.loops -= 1
                v = self.r.choice(["i", "j"])
                ex = self.pick("", "", " break;", " continue;", " if (%s) break %s; endif" % (self.expr(), v))
                if k == 8: return "for %s in (%s) %s%s endfor" % (v, self.pick("{1, 2, 3}", self.expr()), b, ex)
                if k == 9: return "for %s in [%s..%s] %s%s endfor" % (v, self.pick("1", "#1", "3"), self.pick("4", "#3", "2"), b, ex)
                return "n = 0; while %s ((n = n + 1) < 4) %s%s endwhile" % (v, b, ex)
            if k in (11, 12): return "try %s except %s (%s) %s%s endtry" % (self.body(), self.pick("", "e"), self.pick("E_TYPE", "E_RANGE, E_DIV", "@x"), self.body(), self.pick("", " except (ANY) " + self.body()))
            if k == 13: return "try %s finally %s endtry" % (self.body(), self.body())
            if k == 14: return "return %s;" % self.expr()
            return "log = {@log, %s};" % self.expr()
        finally: self.depth -= 1
    def program(self):
        init = "a = 5; b = \"hello\"; c = {1, \"two\", {3, 4.5}}; x = 2; log = {}; t = ticks_left(); "
        return init + self.body(self.r.randint(1, 5)) + " return {a, b, c, `x ! ANY', `y ! ANY', log, t - ticks_left()};"

def main():
    old, new = Moo(int(sys.argv[1])), Moo(int(sys.argv[2]))
    count = int(sys.argv[3]) if len(sys.argv) > 3 else 1000
    seed = int(sys.argv[4]) if len(sys.argv) > 4 else random.randrange(1 << 30)
    print("seed", seed)
    bad = errors = 0
    for m in (old, new):
        m.cmd(';add_verb(#2, {#2, "rxd", "fuzz"}, {"this", "none", "this"})')
    for i in range(count):
        src = Gen(random.Random(seed * 1000003 + i)).program()
        # First compile it as a verb and compare the unparsed code, then run it.
        # Without the `d' bit, errors are values and the program continues.
        perms = "rxd" if i % 4 == 0 else "rx"
        cmds = [';set_verb_info(#2, "fuzz", {#2, "%s", "fuzz"})' % perms, ';;set_verb_code(#2, "fuzz", {%s}); return verb_code(#2, "fuzz", %d);' % (quote(src), i % 2), ";#2:fuzz()"]
        a = [old.cmd(c) for c in cmds]
        b = [new.cmd(c) for c in cmds]
        errors += "=>" not in "".join(a[2])
        # When ticks run out in a nested indexed assignment, LambdaMOO reports
        # a line after the end of the verb. The new server gives the right one.
        late = "Task ran out of ticks"
        if a[:2] == b[:2] and a[2][1:] == b[2][1:] and late in a[2][0] and late in b[2][0]:
            continue
        if a != b:
            bad += 1
            print("==== program", i, "\n" + src)
            for x, y in zip(a, b):
                if x != y:
                    print("old:", "\n     ".join(x)[:1500]); print("new:", "\n     ".join(y)[:1500])
            if bad >= 8: break
    print("%d programs, %d differ, %d ended in a traceback" % (i + 1, bad, errors))
    sys.exit(bad > 0)
if __name__ == "__main__":
    main()
