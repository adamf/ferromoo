"""Play the same LambdaCore session on two servers and compare the text.

usage: session.py REFERENCE_PORT NEW_PORT
"""
import re, sys, time
from moo import Quiet, quote

W = """
look | @who | news | help | help @create | help notify() | @version | @memory | @examine me | inventory
@describe me as "A tall wizard." | look me | @gender female | look me | @gender plural
@create $thing called "Brass Lamp",lamp | @describe lamp as "It is shiny." | look lamp | drop lamp | get lamp | give lamp to me | put lamp in here | drop lamp
@dig "The Cellar" | @dig down|d,up|u to "The Attic" | down | look | up | @go here | @audit | @audit me
@create $container called box | open box | put lamp in box | close box | get lamp from box | open box | get lamp from box | look in box
@create $note called memo | write "Buy oil." on memo | write "Buy wicks." on memo | read memo | delete 1 from memo | read memo | erase memo | read memo
@property lamp.oil 10 | @show lamp.oil | @show lamp | @prop lamp.oil 5 | @display lamp. | @display lamp: | @rmproperty lamp.oil | @show lamp.oil
@verb lamp:rub this | @program lamp:rub | player:tell("You rub ", this.name, "."); | player.location:announce("Rub rub."); | syntax error here | .
@program lamp:rub | player:tell("You rub ", this.name, " ", 3 * 4, "."); | fork (0) | player:tell("A genie yawns."); | endfork | .
rub lamp | @list lamp:rub | @list lamp:rub with parens | @args lamp:rub any | rub lamp | @args lamp:rub | @chmod lamp:rub rx | @verb lamp:"glow gl*eam" this none none rd | @display lamp:glow | @rename lamp:glow to shine | @rmverb lamp:shine | @rmverb lamp:nosuch
;1 + 1 | ;player.name | ;1 / 0 | ;x = 3 | ;;for i in [1..3] player:tell(i); endfor | eval me.name | ;$string_utils:english_list({1, 2, 3}) | ;$list_utils:sort({3, 1, 2}) | ;$string_utils:pronoun_sub("%N hugs %t.") | ;$time_utils:english_time(86461) | ;$object_utils:ancestors(player) | ;$string_utils:columnize({"a", "b", "c", "d"}, 2) | ;$code_utils:parse_verbref("a:b") | ;$math_utils:factorial(10) | ;$set_utils:union({1, 2}, {2, 3}) | ;$math_utils:sqrt(2.0) | ;$string_utils:from_value({1, {2, "x"}}, 1, 3)
@parents lamp | @kids $thing | @classes | @locations me | @quota | @check-property lamp.name | @grep pronoun_sub in $string_utils | @contents here | @prettylist $string_utils:left
say Hello, world | "Quoted speech | :waves. | ::'s hat falls off. | emote grins. | page wizard hi | whisper "psst" to me | @addfeature | @features | nosuchcommand | look nosuch | get nosuch
@pagelen | @linelen 60 | @linelen | @mail-options | @edit-options | @ways | @check | @messages lamp | @take_succeeded lamp is "Got it." | get lamp | @messages lamp | drop lamp | @lock lamp with me | @unlock lamp | @recycle lamp | look lamp
@make-player Rita rita@example.com | @who Rita | @players with objects | @programmer Rita | @quota Rita | @chparent box to $thing | @chown box to Rita | @copy $thing:look_self to box | @move box to #-1 | @opasskey | @rn | @subscribe | @send me | subject Test | "A line of mail. | list | send | @mail | @read 1 | done | abort
"""
R = """
look | home | @describe me as "Rita, a guest." | look me | say Hello from Rita | :smiles. | page wizard Are you there? | @who | @create $thing named rock | @create $root_class named bad | get rock | drop rock | ;1+1 | @program rock:foo | @verb rock:foo this | @program rock:foo | return 1; | . | ;#0.maxint = 5 | ;#2.name = "x" | ;shutdown() | @shout hello | @toad wizard | ;#2.wizard = 0 | ;player.wizard = 1 | ;set_task_perms(#2) | @quota | @password a b | @quit
"""
def split(t):
    out = []
    for l in t.strip().split("\n"):
        # "|" also separates exits in @dig.
        out += [x.strip() for x in l.split(" | ")]
    return out

def norm(lines):
    s = "\n".join(lines)
    s = re.sub(r"\d\d:\d\d:\d\d", "TIME", s)
    s = re.sub(r"port \d+ from [\w.]+(, port \d+)?", "CONN", s)
    s = re.sub(r"from (localhost|127\.0\.0\.1)", "from HOST", s)
    s = re.sub(r"\d+ seconds?", "N seconds", s)
    s = re.sub(r"1\.8\.[\w.+-]+", "VERSION", s)
    return re.sub(r" +", " ", s)

def main():
    ports = [int(p) for p in sys.argv[1:3]]
    ms = [Quiet(p, "connect wizard") for p in ports]
    total = bad = 0
    def run(ms, cmds, who):
        nonlocal total, bad
        for c in cmds:
            r = [norm(m.cmd(c)) for m in ms]
            total += 1
            if r[0] != r[1]:
                bad += 1
                print("%s> %s\n--- old\n%s\n--- new\n%s\n" % (who, c, r[0][:900], r[1][:900]))
    # The seed of random() differs, so passwords must be set.
    run(ms, split(W), "wizard")
    for m in ms:
        m.cmd(';;p = $string_utils:match_player("Rita"); p.password = crypt("rita", "ab"); p.programmer = 1; p.ownership_quota = 5;')
    rs = [Quiet(p, "connect Rita rita") for p in ports]
    run(rs, split(R)[:-1], "rita")
    run(ms, ["@who", "look", ";$string_utils:match_player(\"rita\").name"], "wizard")
    print("%d commands, %d differ" % (total, bad))
    # Save both databases, to compare the files.
    for m in ms:
        m.send(";shutdown()")
    sys.exit(bad > 0)
main()
