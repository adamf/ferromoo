"""Compare the permission rules of two servers.

usage: perms.py REFERENCE_PORT NEW_PORT [protect]

For a wizard, two programmers and a player who is not a programmer, try each
operation on objects, properties and verbs that have different owners and
permission bits.
"""
import sys
from moo import Moo, quote

SETUP = r"""
who = {};
for n in ({"Alice", "Bob", "Carol"})
  p = create($player); set_player_flag(p, 1); p.name = n; p.programmer = n != "Carol"; p.owner = p;
  p.ownership_quota = 5;
  who = {@who, p};
endfor
{a, b, c} = who;
add_property(#2, "t", {}, {#2, "rc"});
#2.t = {{#2, @who}, {}};
return #2.t;
"""

# New objects for each player, because some operations recycle them.
OBJECTS = r"""
a = #2.t[1][2]; objs = {}; a.ownership_quota = 100;
for bits in ({"", "r", "w", "f", "rwf"})
  o = create($thing, a); o.name = "o" + bits; o.r = o.w = o.f = 0;
  for i in [1..length(bits)] o.(bits[i]) = 1; endfor
  for f in ({"", "r", "w", "rw", "rc", "rwc"})
    add_property(o, "p" + f, 1, {a, f});
  endfor
  for f in ({"", "rd", "wd", "xd", "rwxd"})
    add_verb(o, {a, f, "v" + f}, {"this", "none", "this"});
    set_verb_code(o, "v" + f, {"return {this, caller, caller_perms(), player};"});
  endfor
  objs = {@objs, o};
endfor
#2.t[2] = objs;
return #2.t;
"""

OPS = """
o.name | o.owner | o.programmer | o.wizard | o.r | o.location | o.contents | o.nosuch
o.name = "x" | o.owner = q | o.owner = o.owner | o.programmer = 1 | o.wizard = 0 | o.r = o.r | o.w = o.w | o.f = o.f | o.location = #-1 | o.contents = {}
o.p | o.pr | o.pw | o.prw | o.p = 2 | o.pr = 2 | o.pw = 2 | o.prw = 2 | o.prc = 2
o.name = 5 | o.owner = 5
q.name = "Alice" | q.name = "Zed" | q.password | q.ownership_quota = 5
properties(o) | verbs(o) | property_info(o, "p") | property_info(o, "pr") | property_info(o, "name")
set_property_info(o, "p", {o.owner, ""}) | set_property_info(o, "pw", {o.owner, "w"}) | set_property_info(o, "pw", {q, "w"}) | set_property_info(o, "prw", {q, "rw"})
is_clear_property(o, "p") | is_clear_property(o, "pr") | clear_property(o, "p") | clear_property(o, "description")
add_property(o, "z", 1, {q, "r"}) | add_property(o, "z", 1, {#2, "r"}) | delete_property(o, "z") | delete_property(o, "z") | add_property(o, "name", 1, {q, "r"})
verb_info(o, "v") | verb_info(o, "vrd") | verb_info(o, 1) | verb_info(o, 99) | verb_info(o, "0") | verb_args(o, "v") | verb_code(o, "v") | verb_code(o, "vrd")
set_verb_info(o, "v", {o.owner, "", "v"}) | set_verb_info(o, "vwd", {o.owner, "wd", "vwd"}) | set_verb_info(o, "vwd", {q, "wd", "vwd"}) | set_verb_info(o, "vrwxd", {o.owner, "rwxd", "vrwxd"})
set_verb_args(o, "v", {"this", "none", "this"}) | set_verb_args(o, "vwd", {"this", "none", "this"}) | set_verb_args(o, "vwd", {"this", "bad", "this"})
set_verb_code(o, "v", {}) | set_verb_code(o, "vwd", {"return 1;"}) | set_verb_code(o, "vrwxd", {"return {this, caller, caller_perms(), player};"}) | set_verb_code(o, "vwd", {"syntax error"})
add_verb(o, {q, "rxd", "zz"}, {"this", "none", "this"}) | add_verb(o, {#2, "rxd", "zz"}, {"this", "none", "this"}) | delete_verb(o, "zz") | delete_verb(o, "zz") | disassemble(o, "v") == 0
o:v() | o:vxd() | o:vrwxd() | o:nosuch()
children(o) == {} | valid(k = create(o)) | recycle(k) | chparent(o, $thing) | chparent(o, o) | chparent(o, #-1) | chparent(o, $thing) | valid(k = create($thing, #2))
move(o, #-1) | move(o, q) | move(q, o) | move(o, o) | move(q, #-1) | recycle(o) == 5 && 0
object_bytes(o) > 0 | set_player_flag(o, 0) | is_player(o) | renumber(#99999) | reset_max_object()
set_task_perms(#2) | set_task_perms(o.owner) | set_task_perms(q)
notify(q, "hi") | notify(#2, "hi") | notify(o, "hi") | boot_player(#99) | (q == #2 || boot_player(q)) | idle_seconds(q) | connected_seconds(q) | connection_name(#2) == 0
(q == #2 || force_input(q, "x")) | force_input(#99, "x") | flush_input(#99) | (q == #2 || flush_input(q)) | output_delimiters(#2) | output_delimiters(q) | set_connection_option(q, "binary", 0) | connection_options(q) | connection_option(#2, "binary")
kill_task(1) | resume(1) | task_stack(1) | queue_info(#99) | server_log("test") | listen(#0, "x") | unlisten(5) | open_network_connection("x", 1) | load_server_options() | (w == #2 || read(q)) | (w == #2 || read(#2))
eval("return 1;") | eval("syntax error") | call_function("eval", "return player;") | verb_cache_stats() == 0 | players() == 0
dump_database() == 1 && 0
"""

def main():
    old, new = Moo(int(sys.argv[1])), Moo(int(sys.argv[2]))
    # First the server's own rules, then with the core's protection verbs.
    off = ";;for p in (properties($server_options)) if (index(p, \"protect_\") == 1) $server_options.(p) = %s; endif endfor $server_options.permit_writable_verbs = 1; load_server_options();"
    protect = "1" if len(sys.argv) > 3 else "0"
    s = [";;" + " ".join(SETUP.split("\n"))]
    for m in (old, new):
        m.cmd(off % "0")
    a, b = old.cmd(s[0]), new.cmd(s[0])
    assert a == b and a[-1].startswith("=> "), (a, b)
    total = bad = 0
    seen = {}
    ops = [x.strip() for l in OPS.strip().split("\n") for x in l.split(" | ")]
    for who in range(1, 5):
        for m in (old, new):
            m.cmd(off % "0")
        make = ";;" + " ".join(OBJECTS.split("\n"))
        a, b = old.cmd(make), new.cmd(make)
        assert a == b and a[-1].startswith("=> "), (a, b)
        for m in (old, new):
            m.cmd(off % protect)
        for obj in range(1, 6):
            for op in ops:
                # The verb runs with the player's permissions, as a program
                # that the player owns does.
                code = (";;w = #2.t[1][%d]; o = #2.t[2][%d]; q = w; k = #-1; set_task_perms(w); "
                        "return `%s ! ANY';") % (who, obj, op)
                a, b = old.cmd(code), new.cmd(code)
                total += 1
                r = a[-1].split()[1] if a else ''
                seen[r[:9]] = seen.get(r[:9], 0) + 1
                if a != b:
                    bad += 1
                    print("who=%d obj=%d  %s\n  old %s\n  new %s" % (who, obj, op, a[:3], b[:3]))
    print("results:", sorted(seen.items(), key=lambda x: -x[1])[:12])
    print("%d checks, %d differ" % (total, bad))
    sys.exit(bad > 0)
main()
