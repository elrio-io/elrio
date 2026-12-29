//! The command template language (ARCHITECTURE.md §4.1).
//!
//! Placeholders are `{params.X}`, `{inputs.X}` and `{outputs.X}`; `{{` and
//! `}}` are literal braces. There is nothing else: template semantics are part
//! of task identity, so this language must never grow implicitly.

use std::collections::BTreeMap;

use crate::spec::{CommandTemplate, ParamValue};
use crate::{Name, RelPath};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Namespace {
    Params,
    Inputs,
    Outputs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Literal(String),
    Ref(Namespace, Name),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    #[error("unclosed `{{` in {0:?}")]
    Unclosed(String),
    #[error("unmatched `}}` in {0:?}; write `}}}}` for a literal brace")]
    UnmatchedClose(String),
    #[error(
        "`{{{0}}}` refers to resources, which are not part of task identity; \
         declare a param (e.g. `threads`) instead"
    )]
    Resources(String),
    #[error("bad placeholder `{{{0}}}`: expected params.<name>, inputs.<name> or outputs.<name>")]
    BadPlaceholder(String),
    #[error("`{{{0}}}` is not declared by this step")]
    Undeclared(String),
}

/// Parses one template string.
pub fn parse(s: &str) -> Result<Vec<Segment>, TemplateError> {
    let mut out = Vec::new();
    let mut lit = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                lit.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                lit.push('}');
            }
            '}' => return Err(TemplateError::UnmatchedClose(s.to_owned())),
            '{' => {
                let mut inner = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => inner.push(c),
                        None => return Err(TemplateError::Unclosed(s.to_owned())),
                    }
                }
                if !lit.is_empty() {
                    out.push(Segment::Literal(std::mem::take(&mut lit)));
                }
                out.push(parse_ref(&inner)?);
            }
            c => lit.push(c),
        }
    }
    if !lit.is_empty() {
        out.push(Segment::Literal(lit));
    }
    Ok(out)
}

fn parse_ref(inner: &str) -> Result<Segment, TemplateError> {
    let (ns, name) = inner
        .split_once('.')
        .ok_or_else(|| TemplateError::BadPlaceholder(inner.to_owned()))?;
    let ns = match ns {
        "params" => Namespace::Params,
        "inputs" => Namespace::Inputs,
        "outputs" => Namespace::Outputs,
        "resources" => return Err(TemplateError::Resources(inner.to_owned())),
        _ => return Err(TemplateError::BadPlaceholder(inner.to_owned())),
    };
    let name = name
        .parse()
        .map_err(|_| TemplateError::BadPlaceholder(inner.to_owned()))?;
    Ok(Segment::Ref(ns, name))
}

fn strings(cmd: &CommandTemplate) -> Vec<&str> {
    match cmd {
        CommandTemplate::Argv(v) => v.iter().map(String::as_str).collect(),
        CommandTemplate::Script(s) => vec![s.as_str()],
    }
}

/// Checks that every placeholder parses and is declared.
pub fn validate(
    cmd: &CommandTemplate,
    params: &BTreeMap<Name, ParamValue>,
    inputs: impl Fn(&Name) -> bool,
    outputs: impl Fn(&Name) -> bool,
) -> Result<(), TemplateError> {
    for s in strings(cmd) {
        for seg in parse(s)? {
            if let Segment::Ref(ns, name) = seg {
                let declared = match ns {
                    Namespace::Params => params.contains_key(&name),
                    Namespace::Inputs => inputs(&name),
                    Namespace::Outputs => outputs(&name),
                };
                if !declared {
                    let ns = match ns {
                        Namespace::Params => "params",
                        Namespace::Inputs => "inputs",
                        Namespace::Outputs => "outputs",
                    };
                    return Err(TemplateError::Undeclared(format!("{ns}.{name}")));
                }
            }
        }
    }
    Ok(())
}

/// Values substituted into a template. Paths are relative to the task's
/// working directory, so rendering never depends on the host. An input with
/// several staged paths renders as `in/a in/b …` (list inputs never contain
/// whitespace in their paths).
#[derive(Debug, Clone, Copy)]
pub struct RenderContext<'a> {
    pub params: &'a BTreeMap<Name, ParamValue>,
    pub inputs: &'a BTreeMap<Name, Vec<RelPath>>,
    pub outputs: &'a BTreeMap<Name, RelPath>,
}

/// A rendered command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rendered {
    Argv(Vec<String>),
    Script(String),
}

pub fn render(cmd: &CommandTemplate, ctx: RenderContext<'_>) -> Result<Rendered, TemplateError> {
    let one = |s: &str| -> Result<String, TemplateError> {
        let mut out = String::new();
        for seg in parse(s)? {
            match seg {
                Segment::Literal(l) => out.push_str(&l),
                Segment::Ref(Namespace::Params, n) => match ctx.params.get(&n) {
                    Some(v) => out.push_str(&v.render()),
                    None => return Err(TemplateError::Undeclared(format!("params.{n}"))),
                },
                Segment::Ref(Namespace::Inputs, n) => match ctx.inputs.get(&n) {
                    Some(paths) => {
                        let rendered: Vec<String> =
                            paths.iter().map(|p| format!("in/{p}")).collect();
                        out.push_str(&rendered.join(" "));
                    }
                    None => return Err(TemplateError::Undeclared(format!("inputs.{n}"))),
                },
                Segment::Ref(Namespace::Outputs, n) => match ctx.outputs.get(&n) {
                    Some(p) => out.push_str(&format!("out/{p}")),
                    None => return Err(TemplateError::Undeclared(format!("outputs.{n}"))),
                },
            }
        }
        Ok(out)
    };
    Ok(match cmd {
        CommandTemplate::Argv(v) => {
            Rendered::Argv(v.iter().map(|s| one(s)).collect::<Result<_, _>>()?)
        }
        CommandTemplate::Script(s) => Rendered::Script(one(s)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> Name {
        s.parse().unwrap()
    }

    #[test]
    fn parses_and_escapes() {
        let segs = parse("a{{b}}{params.x}c").unwrap();
        assert_eq!(
            segs,
            vec![
                Segment::Literal("a{b}".into()),
                Segment::Ref(Namespace::Params, n("x")),
                Segment::Literal("c".into())
            ]
        );
    }

    #[test]
    fn rejects_bad_templates() {
        assert!(matches!(
            parse("{params.x"),
            Err(TemplateError::Unclosed(_))
        ));
        assert!(matches!(parse("x}"), Err(TemplateError::UnmatchedClose(_))));
        assert!(matches!(
            parse("{resources.cpus}"),
            Err(TemplateError::Resources(_))
        ));
        assert!(matches!(
            parse("{env.HOME}"),
            Err(TemplateError::BadPlaceholder(_))
        ));
        assert!(matches!(
            parse("{params.a-b}"),
            Err(TemplateError::BadPlaceholder(_))
        ));
    }

    #[test]
    fn renders_relative_paths() {
        let params = [(n("k"), ParamValue::Int(3))].into();
        let inputs = [
            (n("src"), vec!["src.txt".parse().unwrap()]),
            (
                n("many"),
                vec!["m/a".parse().unwrap(), "m/b".parse().unwrap()],
            ),
        ]
        .into();
        let outputs = [(n("out"), "o/x.txt".parse().unwrap())].into();
        let cmd = CommandTemplate::Argv(vec![
            "t".into(),
            "-k{params.k}".into(),
            "{inputs.src}".into(),
            "{outputs.out}".into(),
            "{inputs.many}".into(),
        ]);
        let r = render(
            &cmd,
            RenderContext {
                params: &params,
                inputs: &inputs,
                outputs: &outputs,
            },
        )
        .unwrap();
        assert_eq!(
            r,
            Rendered::Argv(vec![
                "t".into(),
                "-k3".into(),
                "in/src.txt".into(),
                "out/o/x.txt".into(),
                "in/m/a in/m/b".into()
            ])
        );
    }

    #[test]
    fn validate_catches_undeclared() {
        let cmd = CommandTemplate::Script("cat {inputs.missing}".into());
        let err = validate(&cmd, &BTreeMap::new(), |_| false, |_| false).unwrap_err();
        assert_eq!(err, TemplateError::Undeclared("inputs.missing".into()));
    }
}
