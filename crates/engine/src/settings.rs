//! Settings that a person chooses when starting a run, and files that a run
//! may go without (ARCHITECTURE.md §4.6).
//!
//! [`apply`] turns a spec and what was chosen into the spec of exactly what
//! will run: each setting is filled in, and the steps that the choices leave
//! out are gone. Everything after it, such as resolving, planning from a
//! table made while running and the run's page, knows nothing of settings.

use std::collections::{BTreeMap, BTreeSet};

use core_types::event::{Event, SettingUsed};
use core_types::ids::RunId;
use core_types::spec::{
    CommandTemplate, Condition, InputRef, OutputDecl, ParamValue, SettingType, Spec, SpecSetting,
    SpecStep, StepInput, VariantCase, When,
};
use core_types::{Name, RelPath};

use crate::resolve::fill;

/// The values of a run's settings.
pub type Values = BTreeMap<Name, ParamValue>;

/// What a pipeline runs for the settings that were chosen.
#[derive(Debug, Clone)]
pub struct Applied {
    /// The pipeline without settings, optional inputs or steps left out.
    pub spec: Spec,
    /// Every setting, the defaults included.
    pub settings: Values,
    /// The defaults of those that have one.
    pub defaults: Values,
    /// The steps left out, each with why, such as "trim is no".
    pub left_out: BTreeMap<Name, String>,
}

/// Something wrong with what was chosen, or with the pipeline's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingProblem {
    /// The setting, if it is about one that the pipeline has.
    pub setting: Option<Name>,
    pub message: String,
}

/// The longest text that a setting takes.
const LONGEST: usize = 1000;

/// The marks that text may have. A value goes into a step's script as it is,
/// so a shell must not run anything because of them: with a `;`, whoever
/// starts a run could add a command of their own. `~` is here for formulas
/// such as `~group+batch`. A shell makes a path of a home folder from a word
/// that is `~`, which a person could as well type.
const MARKS: &str = "_-.,:/+=@%~^";

/// A value as people read and type it: `yes` for `true`.
pub fn words(v: &ParamValue) -> String {
    match v {
        ParamValue::Bool(true) => "yes".to_owned(),
        ParamValue::Bool(false) => "no".to_owned(),
        other => other.render(),
    }
}

/// The pipeline's settings, for a message, such as "peaks, trim".
pub(crate) fn names(spec: &Spec) -> String {
    match spec.settings.is_empty() {
        true => "none".to_owned(),
        false => {
            let names: Vec<&str> = spec.settings.keys().map(Name::as_str).collect();
            names.join(", ")
        }
    }
}

/// What a setting takes, in words, such as "narrow or broad".
pub fn takes(s: &SpecSetting) -> String {
    match s.kind {
        SettingType::YesNo => "yes or no".to_owned(),
        SettingType::Number => match (s.min, s.max) {
            (None, None) => "a whole number".to_owned(),
            (Some(a), None) => format!("a whole number, {a} or more"),
            (None, Some(b)) => format!("a whole number, {b} or less"),
            (Some(a), Some(b)) => format!("a whole number from {a} to {b}"),
        },
        SettingType::Text => "text".to_owned(),
        SettingType::Choice => match s.choices.as_slice() {
            [rest @ .., last] if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
            only => only.concat(),
        },
    }
}

/// Whether a word of a text would be an option of the program that gets it.
/// Some options name a command to run, such as `tar --checkpoint-action`, so
/// with one, whoever starts a run could add a command of their own. A
/// negative number and a dash on its own are none.
fn is_option(word: &str) -> bool {
    let after = word.strip_prefix('-').and_then(|w| w.chars().next());
    after.is_some_and(|c| !c.is_ascii_digit() && c != '.')
}

/// A piece of a command, with its settings filled in.
#[derive(Clone, Copy)]
enum Piece {
    /// What the pipeline says itself.
    Own(char),
    /// What a person chose for a text setting.
    Chosen(char),
    /// Here a text setting starts. It may be empty.
    Text,
}

/// `template` with its settings filled in, and the params that have them.
/// Anything else in braces is never empty, and stands as one letter.
fn pieces(
    template: &str,
    spec: &Spec,
    settings: &Values,
    params: &BTreeMap<Name, ParamValue>,
    out: &mut Vec<Piece>,
) {
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.extend(rest[..start].chars().map(Piece::Own));
        // A brace of the command's own.
        if let Some(after) = rest[start..].strip_prefix("{{") {
            out.push(Piece::Own('{'));
            rest = after;
            continue;
        }
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        let inner = &rest[start + 1..start + end];
        rest = &rest[start + end + 1..];
        let setting = inner.strip_prefix("settings.");
        let setting = setting.and_then(|n| settings.iter().find(|(s, _)| s.as_str() == n));
        let param = inner.strip_prefix("params.");
        let param = param.and_then(|n| params.iter().find(|(p, _)| p.as_str() == n));
        match (setting, param) {
            (Some((name, value)), _) => {
                let kind = spec.settings.get(name).map(|s| s.kind);
                let value = value.render();
                if kind == Some(SettingType::Text) {
                    out.push(Piece::Text);
                    out.extend(value.chars().map(Piece::Chosen));
                } else {
                    out.extend(value.chars().map(Piece::Own));
                }
            }
            // A param's own text names no other param.
            (None, Some((_, value))) => {
                pieces(&value.render(), spec, settings, &BTreeMap::new(), out);
            }
            (None, None) => out.push(Piece::Own('x')),
        }
    }
    out.extend(rest.chars().map(Piece::Own));
}

/// A word that is an option only because of the texts that were chosen.
/// [`read`] looks at each text alone, but `{settings.a}-{settings.b}` is one
/// too when `a` is empty or ends in a space. An option that the pipeline
/// writes itself, such as `--name={settings.a}`, is its own business.
fn made_option(pieces: &[Piece]) -> Option<String> {
    let quote = |p: &Piece| matches!(p, Piece::Own('"' | '\'') | Piece::Text);
    let ends = |p: &Piece| match p {
        Piece::Own(c) => c.is_whitespace() || ";|&()<>`".contains(*c),
        Piece::Chosen(c) => *c == ' ',
        Piece::Text => false,
    };
    // A shell drops a backslash, and a line break after one.
    let mut joined: Vec<Piece> = Vec::new();
    let mut escaped = false;
    for &piece in pieces {
        let dropped = escaped && matches!(piece, Piece::Own('\n'));
        escaped = !escaped && matches!(piece, Piece::Own('\\'));
        if !escaped && !dropped {
            joined.push(piece);
        }
    }
    // Whether a text is why a word starts here.
    let mut chosen = false;
    let mut rest = joined.as_slice();
    while !rest.is_empty() {
        let len = rest.iter().position(ends).unwrap_or(rest.len());
        let word = &rest[..len];
        let before = word.iter().take_while(|p| quote(p));
        chosen |= before.into_iter().any(|p| matches!(p, Piece::Text));
        let text = word.iter().filter(|p| !quote(p)).filter_map(|p| match p {
            Piece::Own(c) | Piece::Chosen(c) => Some(*c),
            Piece::Text => None,
        });
        let text: String = text.collect();
        if chosen && is_option(&text) {
            return Some(text);
        }
        chosen = matches!(rest.get(len), Some(Piece::Chosen(_)));
        rest = rest.get(len + 1..).unwrap_or_default();
    }
    None
}

/// Refuses a step in which the chosen texts would add an option to a program.
fn no_made_option(spec: &Spec, step: &SpecStep, settings: &Values) -> Result<(), String> {
    let none = VariantCase::default();
    let cases = step.variants.iter().flat_map(|v| v.cases.values());
    for case in std::iter::once(&none).chain(cases) {
        let mut params = step.params.clone();
        params.extend(case.params.clone());
        let mut all: Vec<(&str, &str)> = match case.command.as_ref().or(step.command.as_ref()) {
            Some(CommandTemplate::Script(s)) => vec![("", s)],
            Some(CommandTemplate::Argv(words)) => words.iter().map(|w| ("", w.as_str())).collect(),
            None => Vec::new(),
        };
        // A command gets these as `out/…` and `in/…`, so they can't start
        // with a dash, but a space in them starts a word.
        let outputs = step.outputs.values().chain(case.outputs.values());
        all.extend(outputs.map(|o| ("out/", o.path.as_str())));
        let inputs = step.inputs.values().chain(case.inputs.values());
        all.extend(inputs.filter_map(|i| Some(("in/", i.stage_as.as_deref()?))));
        for (folder, template) in all {
            let mut out: Vec<Piece> = folder.chars().map(Piece::Own).collect();
            pieces(template, spec, settings, &params, &mut out);
            if let Some(word) = made_option(&out) {
                return Err(format!(
                    "the texts that were chosen make {word:?}, which a program could take as an option"
                ));
            }
        }
    }
    Ok(())
}

/// The value that `given` is for a setting, or why it is none. Text may
/// stand for a number or for yes and no, as it does on a command line. The
/// message goes after the setting's name.
pub fn read(s: &SpecSetting, given: &ParamValue) -> Result<ParamValue, String> {
    let text = given.render();
    let wrong = || {
        let shown = match given {
            ParamValue::Str(t) => format!("{t:?}"),
            other => words(other),
        };
        Err(format!("must be {}, not {shown}", takes(s)))
    };
    match s.kind {
        SettingType::YesNo => match text.as_str() {
            "true" | "yes" => Ok(ParamValue::Bool(true)),
            "false" | "no" => Ok(ParamValue::Bool(false)),
            _ => wrong(),
        },
        SettingType::Number => match text.parse::<i64>() {
            Ok(n) if s.min.is_none_or(|m| n >= m) && s.max.is_none_or(|m| n <= m) => {
                Ok(ParamValue::Int(n))
            }
            _ => wrong(),
        },
        SettingType::Choice if s.choices.contains(&text) => Ok(ParamValue::Str(text)),
        SettingType::Choice => wrong(),
        SettingType::Text => {
            let fine = |c: char| c.is_alphanumeric() || c == ' ' || MARKS.contains(c);
            if !text.chars().all(fine) {
                let marks: Vec<String> = MARKS.chars().map(String::from).collect();
                return Err(format!(
                    "can have only letters, digits, spaces and {}",
                    marks.join(" ")
                ));
            }
            if let Some(word) = text.split(' ').find(|w| is_option(w)) {
                return Err(format!(
                    "can't have {word:?}, because a program could take a word that starts with - as an option"
                ));
            }
            if text.chars().count() > LONGEST {
                return Err(format!("can have at most {LONGEST} characters"));
            }
            Ok(ParamValue::Str(text))
        }
    }
}

/// Every setting's value: the one given, or else its default.
fn choose(spec: &Spec, given: &Values) -> Result<Values, Vec<SettingProblem>> {
    let mut problems = Vec::new();
    for name in given.keys().filter(|n| !spec.settings.contains_key(*n)) {
        problems.push(SettingProblem {
            setting: None,
            message: format!("there is no setting {name}"),
        });
    }
    let mut out = Values::new();
    for (name, s) in &spec.settings {
        // An empty field is no answer to a question that needs one.
        let given = given.get(name);
        let given = given.filter(|v| s.default.is_some() || !v.render().is_empty());
        let value = match (given, &s.default) {
            (Some(v), _) | (None, Some(v)) => read(s, v),
            (None, None) => Err("must be chosen".to_owned()),
        };
        match value {
            Ok(v) => {
                out.insert(name.clone(), v);
            }
            Err(why) => problems.push(SettingProblem {
                setting: Some(name.clone()),
                message: format!("{name} {why}"),
            }),
        }
    }
    match problems.is_empty() {
        true => Ok(out),
        false => Err(problems),
    }
}

/// The spec of what runs when `given` was chosen, and `has` says which
/// optional inputs were given. Where only some variants of a step have their
/// files, `used` gets the step and the others, and says which of those a
/// sample uses, if one does: the step is then left out.
pub fn apply(
    spec: &Spec,
    given: &Values,
    has: impl Fn(&Name) -> bool,
    used: impl Fn(&Name, &BTreeSet<&str>) -> Option<String>,
) -> Result<Applied, Vec<SettingProblem>> {
    let problem = |message: String| {
        vec![SettingProblem {
            setting: None,
            message,
        }]
    };
    if let Some(wrong) = wrong_settings(spec) {
        return Err(problem(wrong));
    }
    let settings = choose(spec, given)?;
    let mut out = spec.clone();
    out.settings = BTreeMap::new();
    // Inputs that nobody gave are gone, and the others are like any input.
    out.inputs.retain(|name, i| !i.optional || has(name));
    for input in out.inputs.values_mut() {
        input.optional = false;
    }
    let mut gone = Gone {
        inputs: spec.inputs.keys().cloned().collect(),
        steps: BTreeMap::new(),
    };
    gone.inputs.retain(|n| !out.inputs.contains_key(n));

    for (name, step) in &mut out.steps {
        let conditions = step.when.iter().flat_map(When::all);
        let unmet = conditions
            .filter_map(|c| Some((c, c.setting.as_ref()?)))
            .find(|(c, s)| settings.get(*s) != Some(&c.equals));
        if let Some((_, setting)) = unmet {
            let value = settings.get(setting).map(words).unwrap_or_default();
            gone.steps
                .insert(name.clone(), format!("{setting} is {value}"));
        }
        let decision = step.when.iter().flat_map(When::all);
        step.when = decision
            .filter(|c| c.decision.is_some())
            .map(|c| When::One(c.clone()))
            .next();
        fill_step(spec, step, &settings).map_err(|m| problem(format!("step {name}: {m}")))?;
    }
    // Leaving a step out can leave out those that need it, and so on.
    loop {
        let more: Vec<(Name, String)> = out
            .steps
            .iter()
            .filter(|(name, _)| !gone.steps.contains_key(*name))
            .filter_map(|(name, step)| Some((name.clone(), gone.why_not(name, step, &used)?)))
            .collect();
        if more.is_empty() {
            break;
        }
        gone.steps.extend(more);
    }
    out.steps.retain(|name, _| !gone.steps.contains_key(name));
    if out.steps.is_empty() && !spec.steps.is_empty() {
        let why = gone.steps.iter().map(|(n, why)| format!("{n}: {why}"));
        let why: Vec<String> = why.collect();
        return Err(problem(format!(
            "these choices leave no step to run ({})",
            why.join("; ")
        )));
    }
    for step in out.steps.values_mut() {
        gone.leave(step);
    }
    let defaults = spec.settings.iter();
    Ok(Applied {
        spec: out,
        defaults: defaults
            .filter_map(|(n, s)| Some((n.clone(), s.default.clone()?)))
            .collect(),
        settings,
        left_out: gone.steps,
    })
}

/// The spec of what an earlier run ran, from what its history says of its
/// settings and of the steps that were left out. Its inputs are `sources`.
pub(crate) fn as_run(
    spec: &Spec,
    settings: &BTreeMap<Name, SettingUsed>,
    left_out: &BTreeMap<Name, String>,
    sources: &BTreeSet<&str>,
) -> Option<Spec> {
    let given = settings.iter();
    let given = given.map(|(n, s)| (n.clone(), s.value.clone())).collect();
    let has = |input: &Name| sources.contains(input.as_str());
    let applied = apply(spec, &given, has, |step, lacking| {
        let gone = left_out.contains_key(step);
        let first = lacking.first().filter(|_| gone);
        first.map(|case| (*case).to_owned())
    });
    applied.ok().map(|a| a.spec)
}

/// How the settings of two runs differ, such as "peaks is narrow, and was
/// broad". Only those that both have.
pub fn differences(before: &BTreeMap<Name, SettingUsed>, now: &Values) -> Vec<String> {
    let now = now.iter();
    now.filter_map(|(name, value)| {
        let old = &before.get(name)?.value;
        (old != value).then(|| format!("{name} is {}, and was {}", words(value), words(old)))
    })
    .collect()
}

impl crate::run::Engine {
    /// The settings that `run` started with.
    pub async fn settings_of(&self, run: RunId) -> crate::run::Result<BTreeMap<Name, SettingUsed>> {
        let history = self.log().run_events(run).await?;
        let mut started = history.into_iter().filter_map(|e| match e.event {
            Event::RunStarted { settings, .. } => Some(settings),
            _ => None,
        });
        Ok(started.next().unwrap_or_default())
    }
}

/// What a run goes without.
struct Gone {
    /// Optional inputs that nobody gave.
    inputs: BTreeSet<Name>,
    /// Steps left out, each with why.
    steps: BTreeMap<Name, String>,
}

impl Gone {
    /// Why what `from` names is not there, if it isn't.
    fn without(&self, from: &InputRef) -> Option<String> {
        match from {
            InputRef::Source(n) if self.inputs.contains(n) => {
                Some(format!("it needs {n}, which was not given"))
            }
            InputRef::StepOutput { step, .. } if self.steps.contains_key(step) => {
                Some(format!("it needs {step}'s files"))
            }
            _ => None,
        }
    }

    /// Why an input has nothing to take, if that is so.
    fn nothing_for(&self, input: &StepInput) -> Option<String> {
        let why = self.without(&input.from)?;
        match &input.otherwise {
            Some(other) => self.without(other),
            None => Some(why),
        }
    }

    /// Why a step can't run with `inputs`, if it can't.
    fn lacks<'a>(&self, inputs: impl IntoIterator<Item = &'a StepInput>) -> Option<String> {
        let mut needed = inputs.into_iter().filter(|i| !i.optional);
        needed.find_map(|i| self.nothing_for(i))
    }

    /// The variants of a step that can't run, each with why. What a variant
    /// takes replaces the step's own input of that name.
    fn lacking<'a>(&self, step: &'a SpecStep) -> BTreeMap<&'a str, String> {
        let cases = step.variants.iter().flat_map(|v| &v.cases);
        let lacks = |case: &VariantCase| {
            let own = step.inputs.iter();
            let own = own.filter(|(n, _)| !case.inputs.contains_key(*n));
            self.lacks(own.map(|(_, i)| i).chain(case.inputs.values()))
        };
        cases
            .filter_map(|(name, case)| Some((name.as_str(), lacks(case)?)))
            .collect()
    }

    /// Why a step can't run, if it can't.
    fn why_not(
        &self,
        name: &Name,
        step: &SpecStep,
        used: impl Fn(&Name, &BTreeSet<&str>) -> Option<String>,
    ) -> Option<String> {
        let gone = |name: &&Name| self.steps.contains_key(*name);
        let decides = step.when.iter().flat_map(When::all);
        if let Some(d) = decides.filter_map(|c| c.decision.as_ref()).find(gone) {
            return Some(format!("it waits for {d}'s decision"));
        }
        let made = step.for_each.iter().flat_map(|f| f.made());
        if let Some((s, _)) = made.into_iter().find(|(s, _)| gone(&s)) {
            return Some(format!("it runs over {s}'s table"));
        }
        let Some(variants) = step.variants.as_ref().filter(|v| !v.cases.is_empty()) else {
            return self.lacks(step.inputs.values());
        };
        let lacking = self.lacking(step);
        if lacking.len() == variants.cases.len() {
            return lacking.into_values().next();
        }
        if lacking.is_empty() {
            return None;
        }
        // The samples of the others could run, but a step that goes only for
        // some samples would leave gaps in what later steps collect.
        let case = used(name, &lacking.keys().copied().collect())?;
        let by = variants.by.strip_prefix("row.").unwrap_or(&variants.by);
        let why = lacking.get(case.as_str())?;
        Some(format!("{why} where {by} is {case}"))
    }

    /// Settles what each input of a step that runs takes, and drops the
    /// optional ones that have nothing.
    fn leave(&self, step: &mut SpecStep) {
        // A variant that no sample uses may still name files that are gone.
        let unused = self.lacking(step).into_keys().map(str::to_owned);
        let unused: BTreeSet<String> = unused.collect();
        if let Some(variants) = &mut step.variants {
            variants.cases.retain(|name, _| !unused.contains(name));
        }
        let cases = step.variants.iter().flat_map(|v| v.cases.values());
        let mut inputs = step
            .inputs
            .values()
            .chain(cases.flat_map(|c| c.inputs.values()));
        let drops = inputs.any(|i| self.nothing_for(i).is_some());
        if !drops {
            self.settle(&mut step.inputs);
            for case in step.variants.iter_mut().flat_map(|v| v.cases.values_mut()) {
                self.settle(&mut case.inputs);
            }
            return;
        }
        let Some(variants) = &mut step.variants else {
            let dropped = self.settle(&mut step.inputs);
            blank(&mut step.command, &dropped);
            return;
        };
        // An input that is dropped from a case must not come back from the
        // step's own, so each case gets all that it takes.
        for case in variants.cases.values_mut() {
            let mut all = step.inputs.clone();
            all.append(&mut case.inputs);
            let dropped = self.settle(&mut all);
            case.inputs = all;
            if case.command.is_none() {
                case.command = step.command.clone();
            }
            blank(&mut case.command, &dropped);
        }
        step.inputs = BTreeMap::new();
    }

    /// Points each input at what is there, and returns the names of those
    /// with nothing, which it removes.
    fn settle(&self, inputs: &mut BTreeMap<Name, StepInput>) -> BTreeSet<Name> {
        let nothing = inputs.iter().filter(|(_, i)| self.nothing_for(i).is_some());
        let nothing: BTreeSet<Name> = nothing.map(|(n, _)| n.clone()).collect();
        inputs.retain(|name, _| !nothing.contains(name));
        for input in inputs.values_mut() {
            let other = input.otherwise.take();
            if self.without(&input.from).is_none() {
                continue;
            }
            if let Some(other) = other {
                // They choose among a step's tasks, and mean nothing else.
                if !matches!(other, InputRef::StepOutput { .. }) {
                    input.matching = Vec::new();
                    input.only = BTreeMap::new();
                }
                input.from = other;
            }
        }
        nothing
    }
}

/// Removes the inputs that are not there from a command: a word that is
/// nothing else goes, and elsewhere the name becomes empty.
fn blank(command: &mut Option<CommandTemplate>, dropped: &BTreeSet<Name>) {
    let is_gone = |inner: &str| {
        let name = inner.strip_prefix("inputs.");
        name.is_some_and(|n| dropped.iter().any(|d| d.as_str() == n))
    };
    let without = |s: &str| {
        let empty = |inner: &str| Ok(is_gone(inner).then(String::new));
        fill(s, true, empty).unwrap_or_else(|_| s.to_owned())
    };
    match command {
        Some(CommandTemplate::Script(s)) => *s = without(s),
        Some(CommandTemplate::Argv(words)) => {
            words.retain(|w| !whole(w).is_some_and(is_gone));
            for w in words {
                *w = without(w);
            }
        }
        None => {}
    }
}

/// The name in `s`, if it is one placeholder and nothing else.
fn whole(s: &str) -> Option<&str> {
    let inner = s.strip_prefix('{')?.strip_suffix('}')?;
    (!inner.contains(['{', '}'])).then_some(inner)
}

/// Fills in `{settings.<name>}`, and keeps the variant that a setting
/// chooses.
fn fill_step(spec: &Spec, step: &mut SpecStep, settings: &Values) -> Result<(), String> {
    let by = step.variants.as_ref().and_then(|v| {
        let name = v.by.strip_prefix("settings.")?;
        settings.iter().find(|(n, _)| n.as_str() == name)
    });
    if let Some((name, value)) = by {
        let value = value.render();
        let variants = step.variants.take().map(|v| v.cases).unwrap_or_default();
        let case = variants.into_iter().find(|(c, _)| *c == value);
        let case = case.ok_or_else(|| format!("no variant for {name} = {value:?}"))?;
        let VariantCase {
            command,
            inputs,
            outputs,
            params,
        } = case.1;
        if command.is_some() {
            step.command = command;
        }
        step.inputs.extend(inputs);
        step.outputs.extend(outputs);
        step.params.extend(params);
    }
    if settings.is_empty() {
        return Ok(());
    }
    no_made_option(spec, step, settings)?;
    fill_in(
        &mut step.command,
        &mut step.params,
        &mut step.inputs,
        &mut step.outputs,
        settings,
    )?;
    for case in step.variants.iter_mut().flat_map(|v| v.cases.values_mut()) {
        fill_in(
            &mut case.command,
            &mut case.params,
            &mut case.inputs,
            &mut case.outputs,
            settings,
        )?;
    }
    Ok(())
}

fn fill_in(
    command: &mut Option<CommandTemplate>,
    params: &mut BTreeMap<Name, ParamValue>,
    inputs: &mut BTreeMap<Name, StepInput>,
    outputs: &mut BTreeMap<Name, OutputDecl>,
    settings: &Values,
) -> Result<(), String> {
    let value = |inner: &str| {
        let name = inner.strip_prefix("settings.")?;
        settings.iter().find(|(n, _)| n.as_str() == name)
    };
    let filled = |s: &str, command: bool| {
        fill(
            s,
            command,
            |inner| Ok(value(inner).map(|(_, v)| v.render())),
        )
    };
    match command {
        Some(CommandTemplate::Script(s)) => *s = filled(s, true)?,
        Some(CommandTemplate::Argv(words)) => {
            for w in words {
                *w = filled(w, true)?;
            }
        }
        None => {}
    }
    for p in params.values_mut() {
        if let ParamValue::Str(s) = p {
            *p = match whole(s).and_then(value) {
                // The value itself, so that a number stays one.
                Some((_, v)) => v.clone(),
                None => ParamValue::Str(filled(s, false)?),
            };
        }
    }
    for o in outputs.values_mut() {
        let path = filled(o.path.as_str(), false)?;
        let path: RelPath = path
            .parse()
            .map_err(|e| format!("output path {path:?}: {e}"))?;
        o.path = path;
    }
    for i in inputs.values_mut() {
        if let Some(s) = &mut i.stage_as {
            *s = filled(s, false)?;
        }
    }
    Ok(())
}

/// What is wrong with a pipeline's settings and optional files, whatever is
/// chosen. Checked when a version is added to the catalogue, and before a
/// run, because a mistake in a step that is left out shows only once someone
/// chooses it.
pub fn wrong_settings(spec: &Spec) -> Option<String> {
    for (name, s) in &spec.settings {
        if let Some(m) = wrong_setting(s) {
            return Some(format!("setting {name}: {m}"));
        }
    }
    for (name, i) in &spec.inputs {
        if i.optional && i.path.is_some() {
            return Some(format!(
                "input {name}: it has a path, so it is always there, and optional does nothing"
            ));
        }
    }
    let steps = spec.steps.iter();
    steps
        .filter_map(|(name, step)| Some(format!("step {name}: {}", wrong_step(spec, name, step)?)))
        .next()
}

fn wrong_setting(s: &SpecSetting) -> Option<String> {
    let choice = s.kind == SettingType::Choice;
    if choice && s.choices.is_empty() {
        return Some("a choice needs choices".to_owned());
    }
    if !choice && !s.choices.is_empty() {
        return Some("only a choice has choices".to_owned());
    }
    if s.kind != SettingType::Number && (s.min.is_some() || s.max.is_some()) {
        return Some("only a number has min and max".to_owned());
    }
    if matches!((s.min, s.max), (Some(a), Some(b)) if a > b) {
        return Some("min is more than max".to_owned());
    }
    let mut seen = BTreeSet::new();
    for c in &s.choices {
        if c.is_empty() || c.contains(['{', '}']) {
            return Some(format!("a choice can't be empty or have braces: {c:?}"));
        }
        if !seen.insert(c) {
            return Some(format!("{c} is there twice"));
        }
    }
    let default = s.default.as_ref()?;
    match read(s, default) {
        Ok(v) if v == *default => None,
        // `"20"` or `"yes"`, which would be another value in the plan.
        Ok(v) => Some(format!(
            "write its default as {}",
            serde_json::to_string(&v).unwrap_or_default()
        )),
        Err(why) => Some(format!("its default {why}")),
    }
}

fn wrong_step(spec: &Spec, name: &Name, step: &SpecStep) -> Option<String> {
    let unknown = |s: &str| format!("there is no setting {s}");
    let conditions: Vec<&Condition> = step.when.iter().flat_map(When::all).collect();
    for c in &conditions {
        let wrong = match (&c.setting, &c.decision) {
            (Some(s), None) => match spec.settings.get(s).map(|def| read(def, &c.equals)) {
                None => Some(unknown(s.as_str())),
                Some(Err(why)) => Some(format!("{s} {why}")),
                Some(Ok(v)) if v != c.equals => Some(format!(
                    "write {} for {s}",
                    serde_json::to_string(&v).unwrap_or_default()
                )),
                Some(Ok(_)) => None,
            },
            (None, Some(_)) if !matches!(c.equals, ParamValue::Str(_)) => {
                Some("a decision's value is text, so put it in quotes".to_owned())
            }
            (None, Some(_)) => None,
            _ => Some("name a setting or a decision, and not both".to_owned()),
        };
        if let Some(m) = wrong {
            return Some(format!("when: {m}"));
        }
    }
    if conditions.iter().filter(|c| c.decision.is_some()).count() > 1 {
        return Some("when: a step can wait for only one decision".to_owned());
    }
    if let Some(v) = &step.variants
        && let Some(s) = v.by.strip_prefix("settings.")
    {
        let def = spec.settings.iter().find(|(n, _)| n.as_str() == s);
        let Some((_, def)) = def else {
            return Some(format!("variants: {}", unknown(s)));
        };
        let all = match def.kind {
            SettingType::Choice => def.choices.clone(),
            SettingType::YesNo => vec!["true".to_owned(), "false".to_owned()],
            SettingType::Number | SettingType::Text => {
                return Some(format!(
                    "variants: {s} can have any value, so it can't choose one; use a choice"
                ));
            }
        };
        if let Some(c) = all.iter().find(|c| !v.cases.contains_key(*c)) {
            return Some(format!("variants: there is no case for {c}"));
        }
        if let Some(c) = v.cases.keys().find(|c| !all.contains(c)) {
            return Some(format!("variants: {s} is never {c}"));
        }
    }
    if let Some(s) = placeholders(step, !spec.settings.is_empty())
        .into_iter()
        .find(|p| !spec.settings.keys().any(|n| n.as_str() == p))
    {
        return Some(unknown(&s));
    }
    // Older pipelines are checked when their steps are planned.
    let new = !spec.settings.is_empty() || spec.inputs.values().any(|i| i.optional);
    let cases = step.variants.iter().flat_map(|v| v.cases.values());
    let inputs = step.inputs.iter().chain(cases.flat_map(|c| &c.inputs));
    for (input, i) in inputs {
        for from in i.otherwise.iter().chain(new.then_some(&i.from)) {
            if !exists(spec, name, from) {
                return Some(format!("input {input} refers to unknown {from}"));
            }
        }
        if i.otherwise.is_none() {
            continue;
        }
        match &i.from {
            InputRef::StepOutput { .. } => {}
            InputRef::Source(s) if spec.inputs.get(s).is_some_and(|s| s.optional) => {}
            InputRef::Source(s) => {
                return Some(format!(
                    "input {input}: inputs.{s} is always there, so otherwise does nothing"
                ));
            }
            InputRef::Row(_) | InputRef::Table(_) => {
                return Some(format!(
                    "input {input}: otherwise works only for an input or another step's file"
                ));
            }
        }
    }
    None
}

/// Whether the pipeline has what `from` names, as far as that is known
/// without a samplesheet.
fn exists(spec: &Spec, step: &Name, from: &InputRef) -> bool {
    match from {
        InputRef::Source(n) => spec.inputs.contains_key(n),
        InputRef::Table(n) => spec.tables.contains_key(n),
        InputRef::Row(_) => spec.steps.get(step).is_some_and(|s| s.for_each.is_some()),
        InputRef::StepOutput {
            step: from, output, ..
        } => spec.steps.get(from).is_some_and(|s| {
            let cases = s.variants.iter().flat_map(|v| v.cases.values());
            let outputs = std::iter::once(&s.outputs).chain(cases.map(|c| &c.outputs));
            from != step && outputs.into_iter().any(|o| o.contains_key(output))
        }),
    }
}

/// The settings that a step names in its command and, with `all`, in its
/// params and paths, where other text in braces was always left as it is.
fn placeholders(step: &SpecStep, all: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut look = |s: &str, command: bool| {
        // It only reads, and never fails.
        let _ = fill(s, command, |inner| {
            out.extend(inner.strip_prefix("settings.").map(str::to_owned));
            Ok(None)
        });
    };
    let own = (&step.command, &step.params, &step.inputs, &step.outputs);
    let cases = step.variants.iter().flat_map(|v| v.cases.values());
    let cases = cases.map(|c| (&c.command, &c.params, &c.inputs, &c.outputs));
    for (command, params, inputs, outputs) in std::iter::once(own).chain(cases) {
        match command {
            Some(CommandTemplate::Script(s)) => look(s, true),
            Some(CommandTemplate::Argv(words)) => words.iter().for_each(|w| look(w, true)),
            None => {}
        }
        if !all {
            continue;
        }
        for p in params.values() {
            if let ParamValue::Str(s) = p {
                look(s, false);
            }
        }
        for o in outputs.values() {
            look(o.path.as_str(), false);
        }
        for i in inputs.values() {
            i.stage_as.iter().for_each(|s| look(s, false));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which steps stay depends on the samples, which a run's page doesn't
    /// read again.
    #[test]
    fn an_earlier_runs_steps_are_the_ones_that_its_history_did_not_leave_out() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "scheme": 1,
            "tables": { "s": { "path": "s.csv", "key": "k", "files": ["f"] } },
            "settings": { "trim": { "type": "yes_no", "default": true } },
            "steps": {
                "trim": {
                    "for_each": "s", "env": { "process": {} }, "command": { "script": "x" },
                    "when": { "setting": "trim", "equals": true },
                    "outputs": { "o": { "path": "o" } }
                },
                "use": {
                    "for_each": "s", "env": { "process": {} }, "command": { "script": "x" },
                    "variants": { "by": "row.k", "cases": {
                        "a": { "inputs": { "r": { "from": "steps.trim.outputs.o" } } },
                        "b": { "inputs": { "r": { "from": "row.f" } } }
                    } },
                    "outputs": { "o": { "path": "o" } }
                },
                "other": {
                    "env": { "process": {} }, "command": { "script": "x" },
                    "outputs": { "o": { "path": "o" } }
                }
            }
        }))
        .unwrap();
        let name = |s: &str| s.parse::<Name>().unwrap();
        let no = SettingUsed {
            value: ParamValue::Bool(false),
            default: Some(ParamValue::Bool(true)),
        };
        let steps = |left_out: &[&str]| {
            let left = left_out.iter().map(|n| (name(n), String::new())).collect();
            let chosen = [(name("trim"), no.clone())].into();
            let ran = as_run(&spec, &chosen, &left, &BTreeSet::new()).unwrap();
            ran.steps.into_keys().collect::<Vec<_>>()
        };
        assert_eq!(steps(&["trim"]), [name("other"), name("use")]);
        assert_eq!(steps(&["trim", "use"]), [name("other")]);
        // The variant that no sample used names a step that is gone.
        let chosen = [(name("trim"), no.clone())].into();
        let left = [(name("trim"), String::new())].into();
        let ran = as_run(&spec, &chosen, &left, &BTreeSet::new()).unwrap();
        let cases = ran.steps[&name("use")].variants.as_ref().unwrap();
        assert_eq!(cases.cases.keys().collect::<Vec<_>>(), ["b"]);
    }
}
