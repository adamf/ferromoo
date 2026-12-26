//! Filters the escape sequences in MOO output.
//!
//! Any player can put text on another player's screen, so the server lets
//! through only sequences that change how text looks or where it goes. It
//! removes sequences that write the clipboard, set the window title, or make
//! the terminal type an answer.

/// What a sequence does.
enum Seq {
    /// Color or style. The flag is false for a reset.
    Style(bool),
    Allowed,
    Unsafe,
}

/// Classify the sequence at the start of `s`, after the escape character.
/// Returns the length without the escape character.
fn sequence(s: &str) -> (Seq, usize) {
    let b = s.as_bytes();
    match b.first() {
        Some(b'[') => {
            let params = b[1..].iter().take_while(|c| (0x20..0x40).contains(*c)).count();
            let Some(end) = b.get(1 + params) else { return (Seq::Unsafe, b.len()) };
            if !(0x40..0x7f).contains(end) {
                return (Seq::Unsafe, 1 + params);
            }
            let p = &s[1..1 + params];
            let plain = p.bytes().all(|c| c.is_ascii_digit() || c == b';' || c == b':');
            let seq = match end {
                b'm' if plain => Seq::Style(!p.bytes().all(|c| c == b'0' || c == b';')),
                b'A'..=b'H' | b'J'..=b'M' | b'P' | b'S' | b'T' | b'X' | b'@' | b'd' | b'f' | b's'
                | b'u'
                    if plain =>
                {
                    Seq::Allowed
                }
                // Show or hide the cursor, and use the alternate screen.
                b'h' | b'l' if matches!(p, "?25" | "?1049") => Seq::Allowed,
                _ => Seq::Unsafe,
            };
            (seq, 2 + params)
        }
        Some(b']') => {
            // Ends with BEL or ESC \.
            let (body, len) = match (s.find('\x07'), s.find("\x1b\\")) {
                (Some(a), Some(b)) if b < a => (&s[1..b], b + 2),
                (Some(a), _) => (&s[1..a], a + 1),
                (None, Some(b)) => (&s[1..b], b + 2),
                (None, None) => return (Seq::Unsafe, s.len()),
            };
            // OSC 8 is a hyperlink.
            let ok = body.strip_prefix("8;").and_then(|r| r.split_once(';')).is_some_and(|(_, u)| {
                (u.is_empty() || u.starts_with("https://") || u.starts_with("http://"))
                    && !u.chars().any(char::is_control)
            });
            (if ok { Seq::Allowed } else { Seq::Unsafe }, len)
        }
        // Strings: DCS, SOS, PM and APC.
        Some(b'P' | b'X' | b'^' | b'_') => {
            (Seq::Unsafe, s.find("\x1b\\").map_or(s.len(), |i| i + 2))
        }
        Some(c) if c.is_ascii() => (Seq::Unsafe, 1),
        _ => (Seq::Unsafe, 0),
    }
}

/// The length of the escape sequence that `s` starts with.
pub fn length(s: &str) -> usize {
    1 + sequence(&s[1..]).1
}

fn filter(s: &str, keep: bool) -> String {
    if !s.contains(|c: char| c.is_control() && c != '\t') {
        return s.into();
    }
    let mut out = String::with_capacity(s.len() + 4);
    let mut styled = false;
    let mut rest = s;
    while let Some(i) = rest.find(|c: char| c.is_control() && c != '\t') {
        out.push_str(&rest[..i]);
        let c = rest[i..].chars().next().unwrap();
        rest = &rest[i + c.len_utf8()..];
        if c == '\x07' && keep {
            out.push(c);
        }
        if c != '\x1b' {
            continue;
        }
        let (seq, n) = sequence(rest);
        if keep && !matches!(seq, Seq::Unsafe) {
            if let Seq::Style(on) = seq {
                styled = on;
            }
            out.push('\x1b');
            out.push_str(&rest[..n]);
        }
        rest = &rest[n..];
    }
    out.push_str(rest);
    if styled {
        // One player's color must not leak into the next line.
        out.push_str("\x1b[0m");
    }
    out
}

/// Keep the safe sequences.
pub fn clean(s: &str) -> String {
    filter(s, true)
}
/// Remove all sequences.
pub fn strip(s: &str) -> String {
    filter(s, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_color_and_links() {
        assert_eq!(clean("a \x1b[1;31mred\x1b[0m b"), "a \x1b[1;31mred\x1b[0m b");
        assert_eq!(clean("\x1b[38;5;200mpink"), "\x1b[38;5;200mpink\x1b[0m");
        let l = "\x1b]8;;https://example.com\x1b\\x\x1b]8;;\x1b\\";
        assert_eq!(clean(l), l);
    }
    #[test]
    fn removes_unsafe_sequences() {
        assert_eq!(clean("a\x1b]52;c;aGk=\x07b"), "ab");
        assert_eq!(clean("a\x1b]0;title\x1b\\b"), "ab");
        assert_eq!(clean("a\x1b[6nb\x1b[cc\x1b[>cd"), "abcd");
        assert_eq!(clean("a\x1bP$q\"p\x1b\\b\x1bcc"), "abc");
        assert_eq!(clean("\x1b]8;;file:///etc/passwd\x07x"), "x");
        assert_eq!(clean("a\x1b[31"), "a");
        assert_eq!(clean("a\u{9b}31mb"), "a31mb");
        assert_eq!(strip("a\x1b[31mb\x1b[0m"), "ab");
    }
}
