//! Where a value stands in a script, and how the shell gets it there
//! (ARCHITECTURE.md §4.1).
//!
//! A value is never part of a script. The script names a shell variable that
//! holds it, in quotes, so the value is one argument whatever it contains.
//! How to name it depends on what stands around it, so [`parts`] reads a
//! script as far as quotes, `$(...)`, `[[ ... ]]`, `$((...))` and `<<` go. In
//! a script that it may read otherwise than the shell does, only plain values
//! are written. Should it read one wrongly all the same, a value may be split
//! into words or its variable's name may stand for it, but the shell still
//! doesn't run what is in it.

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
    /// `[[ … ]]`, and whether it is between double quotes there. Bash reads
    /// the sides of `-gt` and the like as code.
    Test(bool),
    /// `((…))`, `${…}`, or the lines after `<<'END'`, where a value can only
    /// be written out.
    Fixed,
    /// A script that the shell may read otherwise than the scan does, and
    /// why. A value can only be written out.
    Unread(&'static str),
}

impl Place {
    /// What to say about text in this place, if it can't be there.
    pub fn refuses(self) -> Option<String> {
        Some(match self {
            Self::Word | Self::Quoted | Self::Lines => return None,
            Self::Single => {
                "can't be in single quotes, where a program such as awk would read it as code"
                    .into()
            }
            Self::Test(_) => {
                "can't be in [[ … ]], where bash can read it as code; use [ … ]".into()
            }
            Self::Fixed => {
                "can't be in ((…)) or ${…}, after <<'…', or after a $(…) in the lines after <<"
                    .into()
            }
            Self::Unread(why) => format!("can't be in this script, because {why}"),
        })
    }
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
    /// Before a line after `<<` that has a value: what ends these lines, and
    /// whether tabs before it count as well. It is not in the script.
    Line(String, bool),
}

/// What the scan is inside of. A shell nests them.
enum In {
    /// Commands: of the script itself, or of `(…)`, `$(…)` or backticks.
    Commands(End),
    Double,
    Single,
    /// `$'…'`, where a backslash escapes.
    Dollar,
    /// `((…))` or `$((…))`, with the brackets that are open.
    Sum(usize),
    /// `$[…]`, an old way to write `$((…))`, likewise.
    Square(usize),
    /// `${…}`.
    Brace,
    /// `[[ … ]]`.
    Test,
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
    /// How much was open there.
    depth: usize,
}

enum Item {
    Char(char),
    Value(Namespace, Name),
}

struct Scan {
    items: VecDeque<Item>,
    out: Vec<Part>,
    /// Why the shell may read the script otherwise.
    unread: Option<&'static str>,
}

const BACKTICKS: &str = "elrio can't be sure where its `…` ends; write $(…) instead";
const HEREDOC: &str = "elrio can't be sure where the lines after << end";
const CASE: &str = "elrio can't be sure where a $(…) or (…) with a `case` in it ends; \
                    put the `case` outside of it";
const QUOTE: &str =
    "it has a ' in a ${…} between double quotes, which shells read in different ways";
const OPEN: &str = "it has a quote or bracket that nothing closes, as far as elrio can read it";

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
    fn lines(&mut self, depth: usize) -> Result<Option<Lines>, TemplateError> {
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
        Ok((!end.is_empty()).then_some(Lines {
            end,
            tabs,
            place,
            depth,
        }))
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

    /// Whether a `$` that was just read starts something that the shell works
    /// out, other than `${name}`.
    fn is_code(&self) -> bool {
        let mut at = 1;
        while self
            .peek(at)
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            at += 1;
        }
        match self.peek(0) {
            Some('{') => self.peek(at) != Some('}'),
            c => matches!(c, Some('(' | '[')),
        }
    }

    /// The lines after a `<<END`, its last one included.
    fn body(&mut self, lines: &Lines) -> Result<(), TemplateError> {
        // After a `$(…)`, whose quotes and words the scan doesn't read here.
        let mut code = false;
        while !self.items.is_empty() {
            let start = self.out.len();
            let mut line = Some(String::new());
            let mut dollar = false;
            let mut escaped = false;
            while let Some(item) = self.items.pop_front() {
                match item {
                    Item::Char(c) => {
                        self.out.push(Part::Gap(c));
                        if c == '\n' {
                            // The shell joins the two lines first.
                            if escaped && lines.place == Place::Lines {
                                self.unread = Some(HEREDOC);
                            }
                            break;
                        }
                        // `$$` is the number of the shell's process.
                        dollar = c == '$' && !escaped && !dollar;
                        code |= (dollar && self.is_code()) || (c == '`' && !escaped);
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
                        let place = if code { Place::Fixed } else { lines.place };
                        self.out.push(Part::Value(ns, name, place));
                        (dollar, escaped, line) = (false, false, None);
                    }
                }
            }
            match line {
                None => {
                    let line = Part::Line(lines.end.clone(), lines.tabs);
                    self.out.insert(start, line);
                }
                Some(l) if ends(&l, &lines.end, lines.tabs) => return Ok(()),
                Some(_) => {}
            }
        }
        self.unread = Some(HEREDOC);
        Ok(())
    }
}

/// Whether a line is the one that ends the lines after `<<`.
fn ends(line: &str, end: &str, tabs: bool) -> bool {
    let line = match tabs {
        true => line.trim_start_matches('\t'),
        false => line,
    };
    line == end
}

/// Where a value stands that is directly in the last of `inside`.
fn place(inside: &[In]) -> Option<Place> {
    let mut out = inside.iter().rev();
    let fixed = |i: Option<&In>| matches!(i, Some(In::Sum(_) | In::Square(_) | In::Brace));
    Some(match out.next() {
        None | Some(In::Commands(_)) => Place::Word,
        Some(In::Test) => Place::Test(false),
        Some(In::Sum(_) | In::Square(_) | In::Brace) => Place::Fixed,
        Some(In::Dollar) => return None,
        Some(quotes @ (In::Single | In::Double)) => match (out.next(), quotes) {
            (i, _) if fixed(i) => Place::Fixed,
            (_, In::Single) => Place::Single,
            (Some(In::Test), _) => Place::Test(true),
            _ => Place::Quoted,
        },
    })
}

/// Whether a character stands between words.
fn is_gap(c: char) -> bool {
    " \t\n".contains(c) || ";|&()<>".contains(c)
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
        unread: None,
    };
    let mut inside = vec![In::Commands(End::Never)];
    let mut coming: Vec<Lines> = Vec::new();
    // Whether the character before was a `$` that isn't escaped.
    let mut dollar = false;
    while let Some(item) = s.items.front() {
        let now = inside.last().unwrap_or(&In::Commands(End::Never));
        let c = match item {
            Item::Value(ns, name) => {
                if dollar {
                    return Err(after_dollar(*ns, name));
                }
                let Some(place) = place(&inside) else {
                    return Err(misplaced(*ns, name, "can't be in $'…'"));
                };
                let value = Part::Value(*ns, name.clone(), place);
                s.items.pop_front();
                s.out.push(value);
                continue;
            }
            Item::Char(c) => *c,
        };
        let after_dollar = std::mem::replace(&mut dollar, false);
        let backtick = |i: &In| matches!(i, In::Commands(End::Backtick));
        let backtick = inside.iter().rposition(backtick);
        let starts_word = matches!(s.out.last(), None | Some(Part::Gap(_)));
        // These end a `…` or change what is in it, whatever is around them.
        if backtick.is_some()
            && (c == '`' && matches!(now, In::Single | In::Dollar)
                || c == '\\' && matches!(s.peek(1), Some('$' | '`' | '\\' | '"')))
        {
            s.unread = Some(BACKTICKS);
        }
        let commands = matches!(now, In::Commands(_));
        if c == '\n' && coming.iter().any(|l| !commands || l.depth != inside.len()) {
            s.unread = Some(HEREDOC);
        }
        // What opens in commands, between double quotes and in a sum alike.
        if !matches!(now, In::Single | In::Dollar) {
            match c {
                '\\' => {
                    s.escape()?;
                    continue;
                }
                // The number of the shell's process.
                '$' if s.starts("$$") => {
                    s.take(2, Part::Char);
                    continue;
                }
                '$' if s.starts("$((") => {
                    s.take(3, Part::Char);
                    inside.push(In::Sum(0));
                    continue;
                }
                '$' if s.starts("$[") => {
                    s.take(2, Part::Char);
                    inside.push(In::Square(0));
                    continue;
                }
                '$' if s.starts("${") => {
                    s.take(2, Part::Char);
                    inside.push(In::Brace);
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
                    match backtick {
                        Some(at) => {
                            if at + 1 != inside.len() {
                                s.unread = Some(BACKTICKS);
                            }
                            inside.truncate(at);
                        }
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
            In::Dollar if c == '\\' => {
                if s.peek(1) == Some('\'') {
                    s.unread = Some("only some shells know a \\' in $'…'");
                }
                s.take(2, Part::Char);
            }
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
                    ')' if *open == 0 => {
                        s.unread = Some(OPEN);
                        0
                    }
                    ')' => open - 1,
                    _ => *open,
                };
                s.take(1, Part::Char);
                inside.pop();
                inside.push(In::Sum(open));
            }
            In::Square(open) => {
                let open = match c {
                    '[' => Some(open + 1),
                    ']' => open.checked_sub(1),
                    _ => Some(*open),
                };
                s.take(1, Part::Char);
                inside.pop();
                inside.extend(open.map(In::Square));
            }
            In::Brace if c == '}' => {
                s.take(1, Part::Char);
                inside.pop();
            }
            In::Test if starts_word && s.starts("]]") && s.peek(2).is_none_or(is_gap) => {
                s.take(2, Part::Char);
                inside.pop();
            }
            In::Brace | In::Test if matches!(c, '\'' | '"') => {
                let quoted = matches!(inside.iter().nth_back(1), Some(In::Double));
                if c == '\'' && quoted {
                    s.unread = Some(QUOTE);
                }
                s.take(1, Part::Mark);
                inside.push(match c {
                    '"' => In::Double,
                    _ if after_dollar => In::Dollar,
                    _ => In::Single,
                });
            }
            In::Brace => s.take(1, Part::Char),
            In::Test if is_gap(c) => s.take(1, Part::Gap),
            In::Test => s.take(1, Part::Char),
            In::Commands(end) => match c {
                '\'' => {
                    s.take(1, Part::Mark);
                    inside.push(if after_dollar { In::Dollar } else { In::Single });
                }
                '"' => {
                    s.take(1, Part::Mark);
                    inside.push(In::Double);
                }
                '(' if s.starts("((") => {
                    s.take(2, Part::Gap);
                    inside.push(In::Sum(0));
                }
                '[' if starts_word && s.starts("[[") && s.peek(2).is_none_or(is_gap) => {
                    s.take(2, Part::Char);
                    inside.push(In::Test);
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
                '<' if s.starts("<<") => coming.extend(s.lines(inside.len())?),
                '\n' => {
                    s.take(1, Part::Gap);
                    for lines in std::mem::take(&mut coming) {
                        s.body(&lines)?;
                    }
                }
                // A comment, to the end of the line.
                '#' if starts_word => {
                    if backtick.is_some() {
                        s.unread = Some(BACKTICKS);
                    }
                    s.comment();
                }
                c if is_gap(c) => s.take(1, Part::Gap),
                _ => {
                    let case = starts_word && s.starts("case") && s.peek(4).is_none_or(is_gap);
                    if case && *end != End::Never {
                        s.unread = Some(CASE);
                    }
                    s.take(1, Part::Char);
                }
            },
        }
    }
    if s.unread.is_none() && !coming.is_empty() {
        s.unread = Some(HEREDOC);
    }
    if s.unread.is_none() && inside.len() > 1 {
        s.unread = Some(OPEN);
    }
    if let Some(why) = s.unread {
        for part in &mut s.out {
            if let Part::Value(_, _, place) = part {
                *place = Place::Unread(why);
            }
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
    // Where a line after `<<` starts, and what would end them.
    let mut line: Option<(usize, String, bool)> = None;
    for part in parts(script)?.into_iter().chain([Part::Gap('\n')]) {
        let (ns, name, place) = match part {
            Part::Char(c) | Part::Mark(c) | Part::Gap(c) => {
                if c == '\n'
                    && let Some((start, end, tabs)) = line.take()
                    && ends(&out[start..], &end, tabs)
                {
                    return Err(TemplateError::Ends(end));
                }
                out.push(c);
                continue;
            }
            Part::Line(end, tabs) => {
                line = Some((out.len(), end, tabs));
                continue;
            }
            Part::Value(ns, name, place) => (ns, name, place),
        };
        let words = words(ns, &name)?;
        let mut stand = Vec::new();
        for (i, word) in words.iter().enumerate() {
            // In the lines after `<<END`, a value can be END.
            if is_plain(word) && place != Place::Lines {
                stand.push(word.clone());
                continue;
            }
            if matches!(place, Place::Fixed | Place::Unread(_)) {
                let why = place.refuses().unwrap_or_default();
                return Err(misplaced(ns, &name, &format!("is {word:?}, which {why}")));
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
            Place::Word | Place::Test(false) => out.push_str(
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
    // The end of the last line, which was added above.
    out.pop();
    let held = held.iter().map(|(v, word)| format!("{v}='{word}'; "));
    Ok((held.collect(), out))
}
