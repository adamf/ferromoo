//! A line editor that runs on the server.
//!
//! SSH and the browser send single keys. The editor shows the line that the
//! player types, and draws it again below any output that arrives meanwhile.

use unicode_width::UnicodeWidthChar;

use crate::ansi;

#[derive(Debug, PartialEq)]
pub enum Event {
    Line(String),
    /// Control-D on an empty line.
    Eof,
}

const MAX_LINE: usize = 32_768;
const MAX_HISTORY: usize = 500;

#[derive(PartialEq)]
enum State {
    Text,
    Esc,
    /// Inside `ESC [` or `ESC O`, with the parameters so far.
    Csi(String),
}

pub struct Term {
    /// Without a terminal, lines go through unchanged.
    tty: bool,
    cols: usize,
    buf: Vec<char>,
    cur: usize,
    prompt: String,
    echo: bool,
    history: Vec<String>,
    /// Position in the history while the player looks through it.
    browse: Option<usize>,
    draft: Vec<char>,
    killed: Vec<char>,
    /// Row of the cursor below the first row of the input.
    row: usize,
    state: State,
    utf8: Vec<u8>,
    last_cr: bool,
}

fn width(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// Break a line at spaces so that words stay whole. A word that is longer
/// than a row stays in one piece, because it can be a link.
fn wrap(line: &str, cols: usize, out: &mut String) {
    let mut col = 0;
    // The last space: its place in `out`, and the column after it.
    let mut space: Option<(usize, usize)> = None;
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if c == '\x1b' {
            let n = ansi::length(rest);
            out.push_str(&rest[..n]);
            rest = &rest[n..];
            continue;
        }
        rest = &rest[c.len_utf8()..];
        col += width(c);
        if col > cols {
            if c == ' ' {
                // Drop the space that would start the next row.
                out.push_str("\r\n");
                (col, space) = (0, None);
                continue;
            }
            if let Some((at, after)) = space.take() {
                out.replace_range(at..at + 1, "\r\n");
                col -= after;
            }
        }
        if c == ' ' {
            space = Some((out.len(), col));
        }
        out.push(c);
    }
}

impl Term {
    pub fn new(tty: bool, cols: usize) -> Term {
        Term {
            tty,
            cols: cols.max(1),
            buf: vec![],
            cur: 0,
            prompt: String::new(),
            echo: true,
            history: vec![],
            browse: None,
            draft: vec![],
            killed: vec![],
            row: 0,
            state: State::Text,
            utf8: vec![],
            last_cr: false,
        }
    }

    // ---- Drawing ----

    fn erase(&mut self, out: &mut String) {
        if !self.tty {
            return;
        }
        if self.row > 0 {
            out.push_str(&format!("\x1b[{}A", self.row));
        }
        out.push_str("\r\x1b[J");
        self.row = 0;
    }
    /// Row and column after some text, from the start of the input area.
    fn advance(&self, (mut r, mut c): (usize, usize), text: impl Iterator<Item = char>) -> (usize, usize) {
        for ch in text {
            let w = width(ch);
            if c + w > self.cols {
                r += 1;
                c = 0;
            }
            c += w;
        }
        (r, c)
    }
    fn draw(&mut self, out: &mut String) {
        if !self.tty {
            return;
        }
        out.push_str(&self.prompt);
        let start = self.advance((0, 0), ansi::strip(&self.prompt).chars());
        if !self.echo {
            self.row = start.0;
            return;
        }
        out.extend(&self.buf);
        let wrap = |(r, c)| if c >= self.cols { (r + 1, 0) } else { (r, c) };
        let raw_end = self.advance(start, self.buf.iter().copied());
        let end = wrap(raw_end);
        let at = wrap(self.advance(start, self.buf[..self.cur].iter().copied()));
        if end != raw_end {
            // The terminal waits at the right edge. Go to the next row.
            out.push_str("\r\n");
        }
        if end != at {
            if end.0 > at.0 {
                out.push_str(&format!("\x1b[{}A", end.0 - at.0));
            }
            out.push('\r');
            if at.1 > 0 {
                out.push_str(&format!("\x1b[{}C", at.1));
            }
        }
        self.row = at.0;
    }
    fn redraw(&mut self, out: &mut String) {
        self.erase(out);
        self.draw(out);
    }

    fn put_line(&self, line: &str, out: &mut String) {
        let line = ansi::clean(line);
        if self.tty {
            wrap(&line, self.cols, out);
            out.push_str("\r\n");
        } else {
            out.push_str(&line);
            out.push('\n');
        }
    }
    /// Show a line of output above the input.
    pub fn print(&mut self, line: &str, out: &mut String) {
        self.erase(out);
        self.prompt.clear();
        self.put_line(line, out);
        self.draw(out);
    }
    /// Show output that can end without a line break, such as "Password: ".
    pub fn print_raw(&mut self, b: &[u8], out: &mut String) {
        let text = format!("{}{}", self.prompt, String::from_utf8_lossy(b).replace('\r', ""));
        let (lines, tail) = text.rsplit_once('\n').map_or(("", &text[..]), |(a, b)| (a, b));
        let (lines, tail) = (lines.to_string(), ansi::clean(tail));
        let had = text.contains('\n');
        self.erase(out);
        self.prompt.clear();
        if had {
            for l in lines.split('\n') {
                self.put_line(l, out);
            }
        }
        self.prompt = tail;
        if !self.tty {
            out.push_str(&std::mem::take(&mut self.prompt));
        }
        self.draw(out);
    }
    pub fn set_echo(&mut self, on: bool, out: &mut String) {
        if self.echo != on {
            self.erase(out);
            self.echo = on;
            self.draw(out);
        }
    }
    pub fn resize(&mut self, cols: usize, out: &mut String) {
        // The terminal has already moved the text, so this can leave part of
        // the old input on the screen. It does not damage the new input.
        self.cols = cols.max(1);
        self.redraw(out);
    }

    // ---- Keys ----

    pub fn input(&mut self, bytes: &[u8], out: &mut String) -> Vec<Event> {
        let mut ev = vec![];
        let mut dirty = false;
        for &b in bytes {
            let c = if b < 0x80 {
                self.utf8.clear();
                b as char
            } else {
                self.utf8.push(b);
                match std::str::from_utf8(&self.utf8) {
                    Ok(s) => {
                        let c = s.chars().next().unwrap();
                        self.utf8.clear();
                        c
                    }
                    Err(e) if e.error_len().is_some() || self.utf8.len() > 4 => {
                        self.utf8.clear();
                        continue;
                    }
                    Err(_) => continue,
                }
            };
            let was_cr = std::mem::replace(&mut self.last_cr, c == '\r');
            if c == '\n' && was_cr {
                continue;
            }
            match std::mem::replace(&mut self.state, State::Text) {
                State::Text => {
                    if c == '\r' || c == '\n' {
                        if dirty {
                            self.redraw(out);
                            dirty = false;
                        }
                        ev.push(Event::Line(self.submit(out)));
                    } else if c == '\x04' && self.buf.is_empty() {
                        ev.push(Event::Eof);
                    } else {
                        dirty |= self.key(c, out);
                    }
                }
                State::Esc => match c {
                    '[' | 'O' => self.state = State::Csi(String::new()),
                    'b' => dirty |= self.word_left(),
                    'f' => dirty |= self.word_right(),
                    '\x7f' | '\x08' => {
                        let end = self.cur;
                        self.word_left();
                        self.kill(self.cur, end);
                        dirty = true;
                    }
                    _ => {}
                },
                State::Csi(mut p) => {
                    if (' '..='?').contains(&c) && p.len() < 32 {
                        p.push(c);
                        self.state = State::Csi(p);
                    } else {
                        dirty |= self.special(&p, c);
                    }
                }
            }
        }
        if dirty {
            self.redraw(out);
        }
        ev
    }

    fn submit(&mut self, out: &mut String) -> String {
        let line: String = self.buf.iter().collect();
        if self.tty {
            self.cur = self.buf.len();
            if self.echo {
                self.redraw(out);
            }
            out.push_str("\r\n");
        }
        // Do not keep lines that can have a password in them.
        let private = ["co", "cr", "@password", "@newpassword"]
            .iter()
            .any(|p| line.len() > p.len() && line.is_char_boundary(p.len()) && line[..p.len()].eq_ignore_ascii_case(p));
        if self.echo && !private && !line.trim().is_empty() && self.history.last() != Some(&line) {
            self.history.push(line.clone());
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
        }
        self.buf.clear();
        self.cur = 0;
        self.row = 0;
        self.browse = None;
        self.prompt.clear();
        line
    }

    /// Returns true if the input area changed.
    fn key(&mut self, c: char, out: &mut String) -> bool {
        match c {
            '\x1b' => self.state = State::Esc,
            '\x7f' | '\x08' => {
                if self.cur == 0 {
                    return false;
                }
                self.cur -= 1;
                self.buf.remove(self.cur);
                return true;
            }
            '\x01' => self.cur = 0,
            '\x05' => self.cur = self.buf.len(),
            '\x02' => self.cur = self.cur.saturating_sub(1),
            '\x06' => self.cur = (self.cur + 1).min(self.buf.len()),
            '\x04' => {
                if self.cur < self.buf.len() {
                    self.buf.remove(self.cur);
                }
            }
            '\x03' => {
                self.buf.clear();
                self.cur = 0;
            }
            '\x0b' => self.kill(self.cur, self.buf.len()),
            '\x15' => self.kill(0, self.cur),
            '\x17' => {
                let end = self.cur;
                while self.cur > 0 && self.buf[self.cur - 1] == ' ' {
                    self.cur -= 1;
                }
                while self.cur > 0 && self.buf[self.cur - 1] != ' ' {
                    self.cur -= 1;
                }
                self.kill(self.cur, end);
            }
            '\x19' => {
                for c in self.killed.clone() {
                    self.insert(c);
                }
            }
            '\x0c' => {
                if self.tty {
                    out.push_str("\x1b[2J\x1b[H");
                    self.row = 0;
                }
            }
            '\x10' => return self.browse_history(true),
            '\x0e' => return self.browse_history(false),
            '\t' if !self.tty => self.insert(c),
            c if c.is_control() => return false,
            c => self.insert(c),
        }
        true
    }
    fn insert(&mut self, c: char) {
        if self.buf.len() < MAX_LINE {
            self.buf.insert(self.cur, c);
            self.cur += 1;
        }
    }
    fn kill(&mut self, a: usize, b: usize) {
        self.killed = self.buf.drain(a..b).collect();
        self.cur = a;
    }
    fn word_left(&mut self) -> bool {
        while self.cur > 0 && !self.buf[self.cur - 1].is_alphanumeric() {
            self.cur -= 1;
        }
        while self.cur > 0 && self.buf[self.cur - 1].is_alphanumeric() {
            self.cur -= 1;
        }
        true
    }
    fn word_right(&mut self) -> bool {
        let n = self.buf.len();
        while self.cur < n && !self.buf[self.cur].is_alphanumeric() {
            self.cur += 1;
        }
        while self.cur < n && self.buf[self.cur].is_alphanumeric() {
            self.cur += 1;
        }
        true
    }
    fn special(&mut self, p: &str, c: char) -> bool {
        // A second parameter is a modifier key, such as Control.
        let modified = p.contains(';');
        match (c, p) {
            ('A', _) => return self.browse_history(true),
            ('B', _) => return self.browse_history(false),
            ('C', _) if modified => return self.word_right(),
            ('D', _) if modified => return self.word_left(),
            ('C', _) => self.cur = (self.cur + 1).min(self.buf.len()),
            ('D', _) => self.cur = self.cur.saturating_sub(1),
            ('H', _) | ('~', "1" | "7") => self.cur = 0,
            ('F', _) | ('~', "4" | "8") => self.cur = self.buf.len(),
            ('~', "3") if self.cur < self.buf.len() => {
                self.buf.remove(self.cur);
            }
            _ => return false,
        }
        true
    }
    fn browse_history(&mut self, up: bool) -> bool {
        let n = self.history.len();
        let at = match (self.browse, up) {
            (None, true) if n > 0 => {
                self.draft = std::mem::take(&mut self.buf);
                Some(n - 1)
            }
            (Some(i), true) if i > 0 => Some(i - 1),
            (Some(i), false) if i + 1 < n => Some(i + 1),
            (Some(_), false) => None,
            _ => return false,
        };
        self.buf = match at {
            Some(i) => self.history[i].chars().collect(),
            None => std::mem::take(&mut self.draft),
        };
        self.browse = at;
        self.cur = self.buf.len();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small terminal that understands what the editor writes.
    struct Screen {
        rows: Vec<Vec<char>>,
        r: usize,
        c: usize,
        cols: usize,
    }
    impl Screen {
        fn new(cols: usize) -> Screen {
            Screen { rows: vec![vec![]], r: 0, c: 0, cols }
        }
        fn feed(&mut self, s: &str) {
            let mut it = s.chars();
            while let Some(ch) = it.next() {
                match ch {
                    '\r' => self.c = 0,
                    '\n' => {
                        self.r += 1;
                        while self.rows.len() <= self.r {
                            self.rows.push(vec![]);
                        }
                    }
                    '\x1b' => {
                        assert_eq!(it.next(), Some('['));
                        let mut n = String::new();
                        let end = loop {
                            let c = it.next().unwrap();
                            if c.is_ascii_alphabetic() {
                                break c;
                            }
                            n.push(c);
                        };
                        let k = n.parse().unwrap_or(1);
                        match end {
                            'A' => self.r -= k,
                            'C' => self.c += k,
                            'J' => {
                                self.rows.truncate(self.r + 1);
                                self.rows[self.r].truncate(self.c);
                            }
                            _ => {}
                        }
                    }
                    ch => {
                        if self.c == self.cols {
                            self.c = 0;
                            self.feed("\n");
                        }
                        let row = &mut self.rows[self.r];
                        while row.len() <= self.c {
                            row.push(' ');
                        }
                        row[self.c] = ch;
                        self.c += 1;
                    }
                }
            }
        }
        fn text(&self) -> Vec<String> {
            self.rows.iter().map(|r| r.iter().collect::<String>().trim_end().into()).collect()
        }
    }
    fn run(t: &mut Term, s: &mut Screen, keys: &str) -> Vec<Event> {
        let mut o = String::new();
        let e = t.input(keys.as_bytes(), &mut o);
        s.feed(&o);
        e
    }

    #[test]
    fn output_moves_above_a_wrapped_input() {
        let (mut t, mut s) = (Term::new(true, 10), Screen::new(10));
        run(&mut t, &mut s, "hello there friend");
        assert_eq!(s.text(), ["hello ther", "e friend"]);
        let mut o = String::new();
        t.print("Bob waves.", &mut o);
        s.feed(&o);
        assert_eq!(s.text(), ["Bob waves.", "hello ther", "e friend"]);
        // Move into the first row, and insert there.
        run(&mut t, &mut s, "\x01X");
        assert_eq!(s.text(), ["Bob waves.", "Xhello the", "re friend"]);
        assert_eq!((s.r, s.c), (1, 1));
        let e = run(&mut t, &mut s, "\r");
        assert_eq!(e, [Event::Line("Xhello there friend".into())]);
        assert_eq!((s.r, s.c), (3, 0));
    }
    #[test]
    fn input_that_fills_the_row_exactly() {
        let (mut t, mut s) = (Term::new(true, 5), Screen::new(5));
        run(&mut t, &mut s, "abcde");
        assert_eq!((s.r, s.c), (1, 0));
        run(&mut t, &mut s, "\x7f");
        assert_eq!(s.text(), ["abcd"]);
    }
    #[test]
    fn editing_and_history() {
        let (mut t, mut s) = (Term::new(true, 80), Screen::new(80));
        assert_eq!(run(&mut t, &mut s, "look\r\n"), [Event::Line("look".into())]);
        run(&mut t, &mut s, "connect wizard secret\r");
        let e = run(&mut t, &mut s, "sa\x1b[A\x1b[B\x1b[D\x1b[Cy \u{e9}\x1b[Dx\r");
        assert_eq!(e, [Event::Line("say x\u{e9}".into())]);
        assert_eq!(run(&mut t, &mut s, "\x10\x10\r"), [Event::Line("look".into())]);
        assert_eq!(run(&mut t, &mut s, "\x04"), [Event::Eof]);
    }
    #[test]
    fn long_lines_break_at_spaces() {
        let w = |s, n| {
            let mut o = String::new();
            wrap(s, n, &mut o);
            o
        };
        assert_eq!(w("one two three", 7), "one two\r\nthree");
        assert_eq!(w("one two three", 8), "one two\r\nthree");
        assert_eq!(w("aaa bbb ccc ddd", 7), "aaa bbb\r\nccc ddd");
        assert_eq!(w("a \x1b[31mbb\x1b[0m cc", 4), "a \x1b[31mbb\x1b[0m\r\ncc");
        assert_eq!(w("go http://example.com/x now", 8), "go\r\nhttp://example.com/x\r\nnow");
    }
    #[test]
    fn passwords_are_not_shown() {
        let (mut t, mut s) = (Term::new(true, 80), Screen::new(80));
        let mut o = String::new();
        t.print_raw(b"Password: ", &mut o);
        t.set_echo(false, &mut o);
        s.feed(&o);
        let e = run(&mut t, &mut s, "hunter2\r");
        assert_eq!(e, [Event::Line("hunter2".into())]);
        assert_eq!(s.text(), ["Password:", ""]);
    }
}
