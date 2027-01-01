//! Where a value stands in a script, and how the shell gets it there
//! (ARCHITECTURE.md §4.1).
//!
//! A value is never part of a script. The script names a shell variable that
//! holds it, in quotes, so the value is one argument whatever it contains.
//! How to name it depends on what stands around it, so [`parts`] reads a
//! script as far as quotes, `$(...)`, `$((...))` and `<<` go. Should it read
//! one wrongly, a value may be split into words or its variable's name may
//! stand for it, but the shell still doesn't run what is in it.

use std::collections::VecDeque;

use crate::Name;
use crate::template::{Namespace, Segment, TemplateError, parse};

/// What stands around a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Nothing that quotes it.
    Word,
    /// `"…"`.
    Quoted,
    /// `'…'`, which is mostly code for another program, such as awk.
    Single,
    /// The lines after `<<END`, or a comment.
    Lines,
    /// `$((…))`, or the lines after `<<'END'`, where a value can only be
    /// written out.
    Fixed,
}

/// A part of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// A character of the word that it stands in.
    Char(char),
    /// A quote, or a backslash before another character: it is in the
    /// script, but not in the word.
    Mark(char),
    /// Between words, and in comments and the lines after `<<`.
    Gap(char),
    Value(Namespace, Name, Place),
}

/// What the scan is inside of. A shell nests them.
enum In {
    /// Commands: of the script itself, or of `(…)`, `$(…)` or backticks.
    Commands(End),
    Double,
    Single,
    /// `$'…'`, where a backslash escapes.
    Dollar,
    /// `$((…))`, with the brackets that are open.
    Sum(usize),
}

#[derive(PartialEq)]
enum End {
    Never,
    Bracket,
    Backtick,
}

/// A `<<END` whose lines are still to come.
struct Lines {
    end: String,
    /// `<<-`, which drops the tabs that lines start with.
    tabs: bool,
    place: Place,
}

enum Item {
    Char(char),
    Value(Namespace, Name),
}

struct Scan {
    items: VecDeque<Item>,
    out: Vec<Part>,
}

impl Scan {
    fn peek(&self, at: usize) -> Option<char> {
        match self.items.get(at) {
            Some(Item::Char(c)) => Some(*c),
            _ => None,
        }
    }

    fn starts(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(i, c)| self.peek(i) == Some(c))
    }

    /// Moves `n` characters to the output.
    fn take(&mut self, n: usize, part: fn(char) -> Part) {
        for _ in 0..n {
            if let Some(Item::Char(c)) = self.items.pop_front() {
                self.out.push(part(c));
            }
        }
    }

    /// A backslash and what it escapes.
    fn escape(&mut self) -> Result<(), TemplateError> {
        if let Some(Item::Value(ns, name)) = self.items.get(1) {
            return Err(misplaced(*ns, name, "can't follow a backslash"));
        }
        match self.peek(1) {
            // The shell drops both.
            Some('\n') => self.take(2, Part::Mark),
            _ => {
                self.take(1, Part::Mark);
                self.take(1, Part::Char);
            }
        }
        Ok(())
    }

    /// Reads `<<END` and returns what its lines end with.
    fn lines(&mut self) -> Result<Option<Lines>, TemplateError> {
        self.take(2, Part::Gap);
        let tabs = self.peek(0) == Some('-');
        if tabs {
            self.take(1, Part::Gap);
        }
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.take(1, Part::Gap);
        }
        let mut end = String::new();
        let mut place = Place::Lines;
        let mut quote = None;
        loop {
            match self.items.front() {
                Some(Item::Value(ns, name)) => {
                    return Err(misplaced(
                        *ns,
                        name,
                        "can't be what ends the lines after <<",
                    ));
                }
                Some(Item::Char(c)) => {
                    let c = *c;
                    match quote {
                        Some(q) if c == q => quote = None,
                        Some(_) => end.push(c),
                        None if matches!(c, '\'' | '"') => {
                            quote = Some(c);
                            place = Place::Fixed;
                        }
                        None if c == '\\' => place = Place::Fixed,
                        None if is_gap(c) => break,
                        None => end.push(c),
                    }
                    self.take(1, Part::Gap);
                }
                None => break,
            }
        }
        Ok((!end.is_empty()).then_some(Lines { end, tabs, place }))
    }

    /// The rest of the line.
    fn comment(&mut self) {
        while let Some(item) = self.items.front() {
            match item {
                Item::Char('\n') => break,
                Item::Char(_) => self.take(1, Part::Gap),
                Item::Value(ns, name) => {
                    let value = Part::Value(*ns, name.clone(), Place::Lines);
                    self.items.pop_front();
                    self.out.push(value);
                }
            }
        }
    }

    /// The lines after a `<<END`, its last one included.
    fn body(&mut self, lines: &Lines) -> Result<(), TemplateError> {
        while !self.items.is_empty() {
            let mut line = Some(String::new());
            let mut dollar = false;
            let mut escaped = false;
            while let Some(item) = self.items.pop_front() {
                match item {
                    Item::Char(c) => {
                        self.out.push(Part::Gap(c));
                        if c == '\n' {
                            break;
                        }
                        dollar = c == '$' && !escaped;
                        escaped = c == '\\' && !escaped;
                        if let Some(line) = &mut line {
                            line.push(c);
                        }
                    }
                    Item::Value(ns, name) => {
                        if lines.place == Place::Lines && dollar {
                            return Err(after_dollar(ns, &name));
                        }
                        if lines.place == Place::Lines && escaped {
                            return Err(misplaced(ns, &name, "can't follow a backslash"));
                        }
                        self.out.push(Part::Value(ns, name, lines.place));
                        (dollar, escaped, line) = (false, false, None);
                    }
                }
            }
            let ends = line.is_some_and(|l| {
                let l = if lines.tabs {
                    l.trim_start_matches('\t')
                } else {
                    &l
                };
                l == lines.end
            });
            if ends {
                break;
            }
        }
        Ok(())
    }
}

/// Whether a character stands between words.
fn is_gap(c: char) -> bool {
    c.is_ascii_whitespace() || ";|&()<>".contains(c)
}

fn misplaced(ns: Namespace, name: &Name, why: &str) -> TemplateError {
    TemplateError::Misplaced(format!("{ns}.{name}"), why.to_owned())
}

fn after_dollar(ns: Namespace, name: &Name) -> TemplateError {
    misplaced(ns, name, "can't follow a $; write it without the $")
}

/// Reads a script.
pub fn parts(script: &str) -> Result<Vec<Part>, TemplateError> {
    let mut items = VecDeque::new();
    for segment in parse(script)? {
        match segment {
            Segment::Literal(l) => items.extend(l.chars().map(Item::Char)),
            Segment::Ref(ns, name) => items.push_back(Item::Value(ns, name)),
        }
    }
    let mut s = Scan {
        items,
        out: Vec::new(),
    };
    let mut inside = vec![In::Commands(End::Never)];
    let mut coming: Vec<Lines> = Vec::new();
    // Whether the character before was a `$` that isn't escaped.
    let mut dollar = false;
    while let Some(item) = s.items.front() {
        let now = inside.last().unwrap_or(&In::Commands(End::Never));
        let c = match item {
            Item::Value(ns, name) => {
                let place = match now {
                    _ if dollar => return Err(after_dollar(*ns, name)),
                    In::Commands(_) => Place::Word,
                    In::Double => Place::Quoted,
                    In::Single => Place::Single,
                    In::Sum(_) => Place::Fixed,
                    In::Dollar => return Err(misplaced(*ns, name, "can't be in $'…'")),
                };
                let value = Part::Value(*ns, name.clone(), place);
                s.items.pop_front();
                s.out.push(value);
                continue;
            }
            Item::Char(c) => *c,
        };
        let after_dollar = std::mem::replace(&mut dollar, false);
        // What opens in commands, between double quotes and in a sum alike.
        if !matches!(now, In::Single | In::Dollar) {
            match c {
                '\\' => {
                    s.escape()?;
                    continue;
                }
                '$' if s.starts("$((") => {
                    s.take(3, Part::Char);
                    inside.push(In::Sum(0));
                    continue;
                }
                '$' if s.starts("$(") => {
                    s.take(2, Part::Gap);
                    inside.push(In::Commands(End::Bracket));
                    continue;
                }
                '$' => {
                    dollar = true;
                    s.take(1, Part::Char);
                    continue;
                }
                '`' => {
                    s.take(1, Part::Gap);
                    let open = |i: &In| matches!(i, In::Commands(End::Backtick));
                    match inside.iter().rposition(open) {
                        Some(at) => inside.truncate(at),
                        None => inside.push(In::Commands(End::Backtick)),
                    }
                    continue;
                }
                _ => {}
            }
        }
        match now {
            In::Single if c == '\'' => {
                s.take(1, Part::Mark);
                inside.pop();
            }
            In::Dollar if c == '\\' => s.take(2, Part::Char),
            In::Dollar if c == '\'' => {
                s.take(1, Part::Mark);
                inside.pop();
            }
            In::Double if c == '"' => {
                s.take(1, Part::Mark);
                inside.pop();
            }
            In::Single | In::Dollar | In::Double => s.take(1, Part::Char),
            In::Sum(0) if s.starts("))") => {
                s.take(2, Part::Char);
                inside.pop();
            }
            In::Sum(open) => {
                let open = match c {
                    '(' => open + 1,
                    ')' => open.saturating_sub(1),
                    _ => *open,
                };
                s.take(1, Part::Char);
                inside.pop();
                inside.push(In::Sum(open));
            }
            In::Commands(end) => match c {
                '\'' => {
                    s.take(1, Part::Mark);
                    inside.push(if after_dollar { In::Dollar } else { In::Single });
                }
                '"' => {
                    s.take(1, Part::Mark);
                    inside.push(In::Double);
                }
                '(' => {
                    s.take(1, Part::Gap);
                    inside.push(In::Commands(End::Bracket));
                }
                ')' => {
                    let ends = *end == End::Bracket;
                    s.take(1, Part::Gap);
                    if ends {
                        inside.pop();
                    }
                }
                '<' if s.starts("<<<") => s.take(3, Part::Gap),
                '<' if s.starts("<<") => coming.extend(s.lines()?),
                '\n' => {
                    s.take(1, Part::Gap);
                    for lines in std::mem::take(&mut coming) {
                        s.body(&lines)?;
                    }
                }
                // A comment, to the end of the line.
                '#' if matches!(s.out.last(), None | Some(Part::Gap(_))) => {
                    s.comment();
                }
                c if is_gap(c) => s.take(1, Part::Gap),
                _ => s.take(1, Part::Char),
            },
        }
    }
    Ok(s.out)
}

/// Whether a value reads the same everywhere in a script, with or without
/// quotes, so that it can be written out.
pub fn is_plain(value: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./,:+@%".contains(c);
    !value.is_empty() && value.chars().all(plain)
}

/// `script` with what stands for each value, after an assignment of the
/// variables that hold them. `words` gives a value's words: one, or those of
/// a list. A plain value is written out, which means the same and keeps a
/// long list of files short.
pub(crate) fn fill(
    script: &str,
    words: impl Fn(Namespace, &Name) -> Result<Vec<String>, TemplateError>,
) -> Result<(String, String), TemplateError> {
    let mut out = String::new();
    let mut held: Vec<(String, String)> = Vec::new();
    for part in parts(script)? {
        let (ns, name, place) = match part {
            Part::Char(c) | Part::Mark(c) | Part::Gap(c) => {
                out.push(c);
                continue;
            }
            Part::Value(ns, name, place) => (ns, name, place),
        };
        let words = words(ns, &name)?;
        let mut stand = Vec::new();
        for (i, word) in words.iter().enumerate() {
            if is_plain(word) {
                stand.push(word.clone());
                continue;
            }
            if place == Place::Fixed {
                return Err(misplaced(
                    ns,
                    &name,
                    &format!("is {word:?}, which can't be used in $((…)) or after <<'…'"),
                ));
            }
            let variable = match words.len() {
                1 => format!("elrio_{ns}_{name}"),
                _ => format!("elrio_{i}_{ns}_{name}"),
            };
            stand.push(format!("${{{variable}}}"));
            if !held.iter().any(|(v, _)| *v == variable) {
                held.push((variable, word.replace('\'', r"'\''")));
            }
        }
        match place {
            Place::Word => out.push_str(
                &stand
                    .iter()
                    .map(|w| format!("\"{w}\""))
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            Place::Single if stand.iter().any(|w| w.starts_with('$')) => {
                out.push_str(&format!("'\"{}\"'", stand.join(" ")));
            }
            _ => out.push_str(&stand.join(" ")),
        }
    }
    let held = held.iter().map(|(v, word)| format!("{v}='{word}'; "));
    Ok((held.collect(), out))
}
