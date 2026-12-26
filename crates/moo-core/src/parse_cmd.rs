//! Splits a typed line into a verb, a preposition and objects.

use crate::db::*;
use crate::value::*;

/// Split on spaces. Double quotes group words, and a backslash quotes a character.
pub fn words(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut it = s.trim_start_matches(' ').chars().peekable();
    while it.peek().is_some() {
        let mut w = String::new();
        let mut quoted = false;
        while let Some(&c) = it.peek() {
            if c == ' ' && !quoted {
                break;
            }
            it.next();
            match c {
                '"' => quoted = !quoted,
                '\\' => w.extend(it.next()),
                c => w.push(c),
            }
        }
        while it.peek() == Some(&' ') {
            it.next();
        }
        out.push(w);
    }
    out
}

pub fn word_list(s: &str) -> Var {
    Var::list(words(s).into_iter().map(Var::str).collect())
}

#[derive(Debug)]
pub struct Command {
    pub verb: MStr,
    pub argstr: MStr,
    pub args: Var,
    pub dobjstr: MStr,
    pub dobj: Obj,
    pub prepstr: MStr,
    pub prep: i64,
    pub iobjstr: MStr,
    pub iobj: Obj,
}

/// Returns `None` for a blank line.
pub fn parse_command(db: &Db, line: &str, user: Obj) -> Option<Command> {
    let line = line.trim_start_matches(' ');
    let special = match line.chars().next() {
        Some('"') => Some("say"),
        Some(':') => Some("emote"),
        Some(';') => Some("eval"),
        _ => None,
    };
    let (mut argv, argstr) = match special {
        Some(v) => (words(&format!("{v} {}", &line[1..])), &line[1..]),
        None => {
            // Skip the verb, which can contain quotes.
            let mut quoted = false;
            let mut it = line.char_indices();
            let mut end = line.len();
            while let Some((i, c)) = it.next() {
                match c {
                    ' ' if !quoted => {
                        end = i;
                        break;
                    }
                    '"' => quoted = !quoted,
                    '\\' => {
                        it.next();
                    }
                    _ => {}
                }
            }
            (words(line), line[end..].trim_start_matches(' '))
        }
    };
    if argv.is_empty() {
        return None;
    }
    let verb = argv.remove(0);
    let (prep, first, last) = find_prep(&argv).unwrap_or((PREP_NONE, argv.len(), argv.len()));
    let (prepstr, iobjstr) = if prep == PREP_NONE {
        (String::new(), String::new())
    } else {
        (argv[first..=last].join(" "), argv[last + 1..].join(" "))
    };
    let dobjstr = argv[..first].join(" ");
    Some(Command {
        verb: verb.into(),
        argstr: argstr.into(),
        dobj: match_object(db, user, &dobjstr),
        iobj: match_object(db, user, &iobjstr),
        args: Var::list(argv.into_iter().map(Var::str).collect()),
        dobjstr: dobjstr.into(),
        prepstr: prepstr.into(),
        prep,
        iobjstr: iobjstr.into(),
    })
}

pub fn match_object(db: &Db, player: Obj, name: &str) -> Obj {
    if name.is_empty() {
        return NOTHING;
    }
    if let Some(n) = name.strip_prefix('#') {
        let (o, used) = strtol(n);
        return if used == n.len() && db.valid(o) { o } else { FAILED_MATCH };
    }
    let Some(p) = db.get(player) else {
        return FAILED_MATCH;
    };
    if name.eq_ignore_ascii_case("me") {
        return player;
    }
    if name.eq_ignore_ascii_case("here") {
        return p.location;
    }
    let (mut exact, mut partial) = (NOTHING, FAILED_MATCH);
    for place in [player, p.location] {
        let Some(place) = db.get(place) else { continue };
        for &o in &place.contents {
            let x = db.obj(o);
            let aliases = db.read(o, "aliases");
            let list: &[Var] = match &aliases {
                Some(Var::List(l)) => l,
                _ => &[],
            };
            let names = std::iter::once(&x.name)
                .chain(list.iter().filter_map(|a| if let Var::Str(s) = a { Some(s) } else { None }));
            for n in names {
                let n = n.as_bytes();
                if n.len() < name.len() || !n[..name.len()].eq_ignore_ascii_case(name.as_bytes()) {
                    continue;
                }
                if n.len() == name.len() {
                    if exact != NOTHING && exact != o {
                        return AMBIGUOUS;
                    }
                    exact = o;
                } else if partial == FAILED_MATCH || partial == o {
                    partial = o;
                } else {
                    partial = AMBIGUOUS;
                }
            }
        }
    }
    if exact != NOTHING { exact } else { partial }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splits_words() {
        assert_eq!(words(r#"  a "b c"d \"e  f"#), ["a", "b cd", "\"e", "f"]);
        assert_eq!(words(r#"say """#), ["say", ""]);
    }
    #[test]
    fn splits_commands() {
        let c = parse_command(&Db::default(), "put  the ball in  the box", NOTHING).unwrap();
        assert_eq!(c.argstr.as_str(), "the ball in  the box");
        assert_eq!((c.dobjstr.as_str(), c.prepstr.as_str()), ("the ball", "in"));
        assert_eq!(c.iobjstr.as_str(), "the box");
        let c = parse_command(&Db::default(), "\"Hi there", NOTHING).unwrap();
        assert_eq!((c.verb.as_str(), c.argstr.as_str()), ("say", "Hi there"));
    }
}
