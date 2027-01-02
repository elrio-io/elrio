//! How values get into a step's command (ARCHITECTURE.md §4.1).
//!
//! What a command names as `{settings.x}`, `{row.x}` and `{key}` becomes a
//! param of the step, so that every value reaches the command in one way,
//! which [`core_types::script`] has: as an argument, and never as part of a
//! script.

use std::collections::{BTreeMap, BTreeSet};

use core_types::script::{Part, Place, is_plain, parts};
use core_types::spec::{
    CommandTemplate, Derived, OutputDecl, ParamValue, SettingType, Spec, SpecStep, StepInput,
    TableRef, VariantCase,
};
use core_types::template::{self, Namespace, Segment, TemplateError, parse};
use core_types::{Key, Name};

use crate::resolve::replace;

/// Whether a program would take a word as an option. Some options name a
/// command to run, such as `tar --checkpoint-action`, so with one, whoever
/// starts a run could add a command of their own. A negative number and a
/// dash on its own are none.
pub(crate) fn is_option(word: &str) -> bool {
    let after = word.strip_prefix('-').and_then(|w| w.chars().next());
    after.is_some_and(|c| !c.is_ascii_digit() && c != '.')
}

pub(crate) fn option_message(word: &str) -> String {
    format!("{word:?} starts with a dash, so a program could take it as an option")
}

/// The words of a text with options, such as `--gzip --name 'a b'`. Quotes
/// keep words together, and nothing else has a meaning.
pub(crate) fn split(text: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == ' ' => out.extend(word.take()),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None => word.get_or_insert_default().push(c),
        }
    }
    if let Some(q) = quote {
        return Err(format!("has a {q} that nothing closes"));
    }
    out.extend(word);
    Ok(out)
}

/// Refuses text from outside the pipeline that a script can't be given
/// ([`core_types::template::no_code`]).
pub(crate) fn no_code(script: bool, text: &str) -> Result<(), String> {
    match script {
        true => template::no_code(text).map_err(|e| e.to_string()),
        false => Ok(()),
    }
}

/// The texts of a command.
fn texts(command: &mut CommandTemplate) -> Vec<&mut String> {
    match command {
        CommandTemplate::Script(s) => vec![s],
        CommandTemplate::Argv(words) => words.iter_mut().collect(),
    }
}

/// Names a param for each placeholder in `command` that `value` has a value
/// for, such as `row_label` for `{row.label}`. Returns the new params with
/// what the command said. None has a name in `taken`.
pub(crate) fn lift<V>(
    command: &mut CommandTemplate,
    taken: &BTreeSet<Name>,
    mut value: impl FnMut(&str) -> Result<Option<V>, String>,
) -> Result<BTreeMap<Name, (String, V)>, String> {
    let mut out: BTreeMap<Name, (String, V)> = BTreeMap::new();
    for text in texts(command) {
        *text = replace(text, true, |inner| {
            if let Some((name, _)) = out.iter().find(|(_, (from, _))| from == inner) {
                return Ok(Some(format!("{{params.{name}}}")));
            }
            let Some(v) = value(inner)? else {
                return Ok(None);
            };
            let mut name = inner.replace('.', "_");
            while taken.iter().any(|t| t.as_str() == name) {
                name.push('_');
            }
            let stand = format!("{{params.{name}}}");
            let name: Name = name.parse().map_err(|_| format!("bad name {inner:?}"))?;
            out.insert(name, (inner.to_owned(), v));
            Ok(Some(stand))
        })?;
    }
    Ok(out)
}

/// The placeholder that a text starts with, if it does.
fn first(text: &str) -> Option<&str> {
    text.strip_prefix('{')?.split_once('}').map(|(p, _)| p)
}

/// Whether a param's text starts with a value from a samplesheet or a
/// setting.
pub(crate) fn starts_with_value(text: &str) -> bool {
    first(text)
        .is_some_and(|p| p == "key" || ["row.", "settings."].iter().any(|from| p.starts_with(from)))
}

/// Refuses a command in which a value would be an option of a program.
/// `chosen` has the params that start with a value from outside the
/// pipeline. An option that the pipeline writes itself, such as `-{row.x}`,
/// is its own business, but `{row.a}-{row.b}` is one only when `a` is empty.
pub(crate) fn no_option(
    command: &CommandTemplate,
    params: &BTreeMap<Name, ParamValue>,
    chosen: &BTreeSet<Name>,
) -> Result<(), String> {
    let is_script = matches!(command, CommandTemplate::Script(_));
    let scripts: Vec<Vec<Part>> = match command {
        CommandTemplate::Script(s) => vec![parts(s).map_err(|e| e.to_string())?],
        CommandTemplate::Argv(words) => {
            let read = |w: &String| {
                let segments = parse(w)?;
                let part = segments.into_iter().flat_map(|s| match s {
                    Segment::Literal(l) => l.chars().map(Part::Char).collect(),
                    Segment::Ref(ns, n) => {
                        vec![Part::Value(ns, n, Place::Quoted)]
                    }
                });
                Ok(part.collect())
            };
            let all: Result<_, TemplateError> = words.iter().map(read).collect();
            all.map_err(|e| e.to_string())?
        }
    };
    for script in scripts {
        let mut word = String::new();
        // Whether a value has started in this word, and whether one is why
        // it starts as it does.
        let (mut value, mut outside) = (false, false);
        // Values with nothing in between, which can be code only together.
        let mut joined = String::new();
        for part in script.iter().chain(&[Part::Gap(' ')]) {
            if !matches!(part, Part::Value(..) | Part::Mark(_)) {
                joined.clear();
            }
            let text = match part {
                Part::Mark(_) | Part::Line(..) => continue,
                Part::Gap(_) | Part::Value(_, _, Place::Lines) => {
                    if outside && is_option(&word) {
                        return Err(option_message(&word));
                    }
                    (value, outside) = (false, false);
                    word.clear();
                    continue;
                }
                Part::Char(c) => {
                    outside |= word.is_empty() && value;
                    c.to_string()
                }
                Part::Value(ns, name, _) => {
                    value |= *ns != Namespace::Inputs;
                    let words = match (ns, params.get(name)) {
                        (Namespace::Params, Some(v)) => v.words(),
                        // An optional one that isn't there is nothing.
                        (Namespace::Inputs, _) => vec![String::new()],
                        _ => vec!["x".to_owned()],
                    };
                    if *ns == Namespace::Params {
                        let first = joined.is_empty();
                        joined.push_str(&words.join(" "));
                        // Each on its own was checked before.
                        no_code(is_script && !first, &joined)?;
                    }
                    let last = words.len().saturating_sub(1);
                    let mut text = String::new();
                    for (i, w) in words.into_iter().enumerate() {
                        // A value that is a dash, and what comes after it.
                        // Each item of a list is its own word, which the
                        // pipeline or a setting of options says.
                        let list = matches!(params.get(name), Some(ParamValue::List(_)));
                        let from = (chosen.contains(name) && !list) || !is_option(&w);
                        outside |= word.is_empty() && !w.is_empty() && from;
                        if i < last {
                            word.push_str(&w);
                            if outside && is_option(&word) {
                                return Err(option_message(&word));
                            }
                            word.clear();
                            outside = false;
                        } else {
                            text = w;
                        }
                    }
                    text
                }
            };
            word.push_str(&text);
        }
    }
    Ok(())
}

/// What a value can hold, as far as the pipeline says.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Holds {
    /// What the pipeline says, or a number.
    Known,
    /// What the pipeline lists, and some of it is not plain, such as the
    /// choice `very broad`.
    Listed,
    /// Any text.
    Any,
    /// Options for a program.
    Options,
}

/// A command, and what goes with it: of a step, or of one of its variants.
type Texts<'a> = (
    Option<&'a CommandTemplate>,
    BTreeMap<&'a Name, &'a ParamValue>,
    BTreeMap<&'a Name, &'a StepInput>,
    BTreeMap<&'a Name, &'a OutputDecl>,
);

/// What is wrong with where a step has its values, whatever they are. Text
/// can't be in single quotes, for example: it is mostly part of a program
/// there, such as awk's, which would read it as code.
pub(crate) fn wrong_place(spec: &Spec, step: &SpecStep) -> Option<String> {
    let listed = |all: Vec<&String>| match all.into_iter().all(|v| is_plain(v)) {
        true => Holds::Known,
        false => Holds::Listed,
    };
    let holds = |inner: &str| -> Option<Holds> {
        if inner == "key" {
            return Some(Holds::Known);
        }
        if let Some(name) = inner.strip_prefix("settings.") {
            let setting = spec.settings.iter().find(|(n, _)| n.as_str() == name)?;
            return Some(match setting.1.kind {
                SettingType::Text => Holds::Any,
                SettingType::Options => Holds::Options,
                SettingType::Choice => listed(setting.1.choices.iter().collect()),
                SettingType::Number | SettingType::YesNo => Holds::Known,
            });
        }
        let column = inner.strip_prefix("row.")?;
        let levels = step.for_each.iter().flat_map(|f| f.levels());
        let known = levels.into_iter().find_map(|l| {
            let TableRef::Sheet(t) = l.table else {
                return None;
            };
            let t = spec.tables.get(&t)?;
            let accepts = t.accepts.iter().find(|(c, _)| c.as_str() == column);
            let made = t.columns.iter().find(|(c, _)| c.as_str() == column);
            match (accepts, made) {
                (Some((_, all)), _) => Some(listed(all.iter().collect())),
                (_, Some((_, d))) => Some(match d {
                    Derived::IfPresent {
                        then, otherwise, ..
                    } => listed(vec![then, otherwise]),
                    Derived::Lookup { map, .. } => listed(map.values().collect()),
                    Derived::Count { .. } => Holds::Known,
                }),
                _ => (t.key.as_str() == column).then_some(Holds::Known),
            }
        });
        Some(known.unwrap_or(Holds::Any))
    };
    let none = VariantCase::default();
    let cases = step.variants.iter().flat_map(|v| v.cases.values());
    for case in std::iter::once(&none).chain(cases) {
        let texts = (
            case.command.as_ref().or(step.command.as_ref()),
            step.params.iter().chain(&case.params).collect(),
            step.inputs.iter().chain(&case.inputs).collect(),
            step.outputs.iter().chain(&case.outputs).collect(),
        );
        if let Err(why) = check(texts, &holds) {
            return Some(why);
        }
    }
    None
}

fn check(
    (command, params, inputs, outputs): Texts<'_>,
    holds: &impl Fn(&str) -> Option<Holds>,
) -> Result<(), String> {
    // What the text of a param or a path can hold.
    let within = |text: &str| -> Result<Holds, String> {
        let mut found = Holds::Known;
        let mut options = None;
        let _ = replace(text, false, |inner| {
            match holds(inner) {
                Some(Holds::Options) => options = Some(inner.to_owned()),
                Some(other) => found = found.max(other),
                None => {}
            }
            Ok(None)
        });
        match options {
            Some(o) if text == format!("{{{o}}}") => Ok(Holds::Options),
            Some(o) => Err(format!(
                "{{{o}}} holds options, so it has to be a whole param or stand in the command"
            )),
            None => Ok(found),
        }
    };
    let path = |text: &str| match within(text)? {
        Holds::Options => Err(format!("{text} holds options, and can't be a path")),
        other => Ok(other),
    };
    let mut known: BTreeMap<(Namespace, Name), Holds> = BTreeMap::new();
    for (name, p) in &params {
        let of = match p {
            ParamValue::Str(s) => within(s)?,
            ParamValue::List(items) => {
                let items = items
                    .iter()
                    .map(|i| path(i))
                    .collect::<Result<Vec<_>, _>>()?;
                items.into_iter().max().unwrap_or(Holds::Known)
            }
            _ => Holds::Known,
        };
        known.insert((Namespace::Params, (*name).clone()), of);
    }
    for (name, i) in &inputs {
        let of = i.stage_as.as_deref().map_or(Ok(Holds::Known), path)?;
        known.insert((Namespace::Inputs, (*name).clone()), of);
    }
    for (name, o) in &outputs {
        known.insert(
            (Namespace::Outputs, (*name).clone()),
            path(o.path.as_str())?,
        );
    }
    let Some(command) = command else {
        return Ok(());
    };
    let mut command = command.clone();
    let taken = params.keys().map(|n| (*n).clone()).collect();
    let lifted = lift(&mut command, &taken, |inner| Ok(holds(inner)))?;
    let said = |ns: Namespace, name: &Name| match lifted.get(name) {
        Some((inner, _)) if ns == Namespace::Params => inner.clone(),
        _ => format!("{ns}.{name}"),
    };
    let CommandTemplate::Script(script) = &command else {
        return Ok(());
    };
    let parts = parts(script).map_err(|e| match &e {
        TemplateError::Misplaced(name, why) => {
            let lifted = name.strip_prefix("params.").and_then(|n| {
                let mut all = lifted.iter();
                all.find(|(l, _)| l.as_str() == n)
                    .map(|(_, (from, _))| from)
            });
            format!("{{{}}} {why}", lifted.unwrap_or(name))
        }
        _ => e.to_string(),
    })?;
    for part in parts {
        let Part::Value(ns, name, place) = part else {
            continue;
        };
        let of = match lifted.get(&name).filter(|_| ns == Namespace::Params) {
            Some((_, of)) => *of,
            None => match known.get(&(ns, name.clone())) {
                Some(of) => *of,
                None => continue,
            },
        };
        if of == Holds::Known {
            let own = params.get(&name).filter(|_| ns == Namespace::Params);
            if let Some(ParamValue::Str(text)) = own
                && matches!(place, Place::Fixed | Place::Unread(_))
                && !text.contains('{')
                && !is_plain(text)
            {
                let why = place.refuses().unwrap_or_default();
                return Err(format!("{{params.{name}}} is {text:?}, so it {why}"));
            }
            continue;
        }
        if of == Holds::Listed && !matches!(place, Place::Fixed | Place::Unread(_)) {
            continue;
        }
        let what = match of {
            Holds::Options => "options",
            Holds::Listed => "a value with more than letters and digits",
            _ => "any text",
        };
        let name = said(ns, &name);
        if let Some(why) = place.refuses() {
            let hint = match place {
                Place::Single => {
                    format!(
                        ". awk can read it from a variable: `X={{{name}}} awk '… ENVIRON[\"X\"] …'`"
                    )
                }
                _ => String::new(),
            };
            return Err(format!("{{{name}}} can hold {what}, so it {why}{hint}"));
        }
    }
    Ok(())
}

/// What a step reads as `{key}` and `{row.<column>}`.
pub(crate) fn in_row(
    inner: &str,
    key: Option<&Key>,
    row: impl Fn(&str) -> Result<String, String>,
) -> Result<Option<String>, String> {
    let value = if inner == "key" {
        key.ok_or("uses {key} but has no for_each")?.to_string()
    } else if let Some(column) = inner.strip_prefix("row.") {
        row(column)?
    } else {
        return Ok(None);
    };
    match value.contains('\0') {
        true => Err(format!(
            "{{{inner}}} has a character that no command can take"
        )),
        false => Ok(Some(value)),
    }
}
