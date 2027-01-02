//! The command template language (ARCHITECTURE.md §4.1).
//!
//! Placeholders are `{params.X}`, `{inputs.X}` and `{outputs.X}`; `{{` and
//! `}}` are literal braces. There is nothing else: template semantics are part
//! of task identity, so this language must never grow implicitly.
//! [`crate::script`] has how a script gets its values.

use std::collections::BTreeMap;

use crate::spec::{CommandTemplate, ParamValue};
use crate::{Name, RelPath};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Namespace {
    Params,
    Inputs,
    Outputs,
}

impl std::fmt::Display for Namespace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Params => "params",
            Self::Inputs => "inputs",
            Self::Outputs => "outputs",
        })
    }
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
    #[error("`{{{0}}}` {1}")]
    Misplaced(String, String),
    #[error(
        "a value makes the line {0:?}, which ends the lines after <<; choose another word there"
    )]
    Ends(String),
    #[error("{0:?} has $(, ${{ or a backtick, which bash can run where a script counts with it")]
    Runs(String),
}

/// Refuses `$(`, `${` and backticks in a value. Bash reads a variable as code
/// where a script counts with it, as in `(( n > 5 ))`, and which scripts do so
/// can't be found by reading them.
pub fn no_code(value: &str) -> Result<(), TemplateError> {
    match ["$(", "${", "`"].iter().any(|m| value.contains(m)) {
        true => Err(TemplateError::Runs(value.to_owned())),
        false => Ok(()),
    }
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
                    return Err(TemplateError::Undeclared(format!("{ns}.{name}")));
                }
            }
        }
    }
    Ok(())
}

/// Values substituted into a template. Paths are relative to the task's
/// working directory, so rendering never depends on the host. An input with
/// several staged paths is several arguments, and so is a param that is a
/// list. Any other value is one.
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
    Script {
        /// Assigns the shell variables that hold the values, and may be empty.
        values: String,
        script: String,
    },
}

impl From<&str> for Rendered {
    /// A script without values.
    fn from(script: &str) -> Self {
        Self::Script {
            values: String::new(),
            script: script.to_owned(),
        }
    }
}

pub fn render(cmd: &CommandTemplate, ctx: RenderContext<'_>) -> Result<Rendered, TemplateError> {
    let words = |ns: Namespace, n: &Name| -> Result<Vec<String>, TemplateError> {
        let found = match ns {
            Namespace::Params => ctx.params.get(n).map(ParamValue::words),
            Namespace::Inputs => {
                let paths = ctx.inputs.get(n);
                paths.map(|p| p.iter().map(|p| format!("in/{p}")).collect())
            }
            Namespace::Outputs => ctx.outputs.get(n).map(|p| vec![format!("out/{p}")]),
        };
        found.ok_or_else(|| TemplateError::Undeclared(format!("{ns}.{n}")))
    };
    let argv = match cmd {
        CommandTemplate::Argv(argv) => argv,
        CommandTemplate::Script(s) => {
            // File names can come from whoever starts a run. Params are
            // checked before, because the pipeline's own text may have these.
            let words = |ns: Namespace, n: &Name| {
                let words = words(ns, n)?;
                if ns != Namespace::Params {
                    words.iter().try_for_each(|w| no_code(w))?;
                }
                Ok(words)
            };
            let (values, script) = crate::script::fill(s, words)?;
            return Ok(Rendered::Script { values, script });
        }
    };
    let mut out = Vec::new();
    for arg in argv {
        let segments = parse(arg)?;
        if let [Segment::Ref(ns, n)] = segments.as_slice() {
            out.extend(words(*ns, n)?);
            continue;
        }
        let mut one = String::new();
        for segment in segments {
            match segment {
                Segment::Literal(l) => one.push_str(&l),
                Segment::Ref(ns, n) => one.push_str(&words(ns, &n)?.join(" ")),
            }
        }
        out.push(one);
    }
    Ok(Rendered::Argv(out))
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
                "in/m/a".into(),
                "in/m/b".into()
            ])
        );
    }

    #[test]
    fn validate_catches_undeclared() {
        let cmd = CommandTemplate::Script("cat {inputs.missing}".into());
        let err = validate(&cmd, &BTreeMap::new(), |_| false, |_| false).unwrap_err();
        assert_eq!(err, TemplateError::Undeclared("inputs.missing".into()));
    }

    /// What `printf '<%s>'` prints for each argument of `script`'s command.
    fn run(script: &str, value: ParamValue) -> String {
        let params = [(n("x"), value)].into();
        let ctx = RenderContext {
            params: &params,
            inputs: &[(n("f"), vec!["a b".parse().unwrap(), "c".parse().unwrap()])].into(),
            outputs: &BTreeMap::new(),
        };
        let cmd = CommandTemplate::Script(script.into());
        let Rendered::Script { values, script } = render(&cmd, ctx).unwrap() else {
            unreachable!()
        };
        let out = std::process::Command::new("/bin/sh")
            .args(["-eu", "-c", &format!("{values}{script}")])
            .output()
            .unwrap();
        assert!(out.status.success(), "{values}{script}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn a_value_is_one_argument_whatever_it_contains() {
        for v in [
            "control",
            "day 3",
            "#3",
            "c.76A>T",
            "HLA-A*02:01",
            "5'UTR",
            "say \"hi\"",
            "a\\b",
            "$(echo no)",
            "`echo no`",
            "$HOME",
            "; echo no",
            "a | b & c",
            "{x}",
            "",
            " ",
            "a\nb",
            "~",
            "-5",
            "é",
        ] {
            let v = ParamValue::Str(v.into());
            let s = v.render();
            assert_eq!(
                run("printf '<%s>' --l={params.x}", v.clone()),
                format!("<--l={s}>")
            );
            assert_eq!(
                run("printf '<%s>' {params.x} z", v.clone()),
                format!("<{s}><z>")
            );
            assert_eq!(
                run("printf '<%s>' \"a {params.x}\"", v.clone()),
                format!("<a {s}>")
            );
            assert_eq!(
                run("printf '<%s>' 'a {params.x}'", v.clone()),
                format!("<a {s}>")
            );
            assert_eq!(
                run("printf '<%s>' \"$(printf '%s' {params.x}).\"", v.clone()),
                format!("<{s}.>")
            );
            assert_eq!(run("echo a # {params.x} b\necho c", v.clone()), "a\nc\n");
            assert_eq!(
                run("cat <<END\nit's {params.x}\nEND", v),
                format!("it's {s}\n")
            );
        }
    }

    #[test]
    fn a_list_is_one_argument_for_each_item() {
        let list = |l: &[&str]| ParamValue::List(l.iter().map(|s| (*s).to_owned()).collect());
        let got = run(
            "printf '<%s>' {params.x} {inputs.f}",
            list(&["--a", "b $c"]),
        );
        assert_eq!(got, "<--a><b $c><in/a b><in/c>");
        assert_eq!(run("printf '<%s>' a {params.x}", list(&[])), "<a>");
        let params = [(n("x"), list(&["--a", "b c"]))].into();
        let ctx = RenderContext {
            params: &params,
            inputs: &BTreeMap::new(),
            outputs: &BTreeMap::new(),
        };
        let cmd = CommandTemplate::Argv(vec!["t".into(), "{params.x}".into()]);
        let want = ["t", "--a", "b c"].map(str::to_owned).to_vec();
        assert_eq!(render(&cmd, ctx).unwrap(), Rendered::Argv(want));
    }

    #[test]
    fn a_number_works_in_a_sum_and_in_code_for_another_program() {
        let three = ParamValue::Int(3);
        assert_eq!(
            run("echo $(( ({params.x} + 1) / 2 ))", three.clone()),
            "2\n"
        );
        let lines = "cat <<'END' | cat\n$a {params.x}\nEND\necho {params.x}";
        assert_eq!(run(lines, three.clone()), "$a 3\n3\n");
        assert_eq!(run("echo 'x > {params.x}'", three), "x > 3\n");
    }

    #[test]
    fn a_value_is_refused_where_it_cannot_be_one_argument() {
        for (script, why) in [
            ("echo ${params.x}", "without the $"),
            ("echo \\{params.x}", "backslash"),
            ("echo $'{params.x}'", "$'"),
            ("cat <<{params.x}", "<<"),
            ("echo $(( {params.x} ))", "can't be in ((…))"),
            ("cat <<\\END\n{params.x}\nEND", "after <<"),
        ] {
            let params = [(n("x"), ParamValue::Str("a b".into()))].into();
            let ctx = RenderContext {
                params: &params,
                inputs: &BTreeMap::new(),
                outputs: &BTreeMap::new(),
            };
            let err = render(&CommandTemplate::Script(script.into()), ctx).unwrap_err();
            assert!(err.to_string().contains(why), "{script}: {err}");
        }
    }

    /// Whatever a script looks like, a value is either refused or one argument.
    #[test]
    fn a_value_changes_nothing_else_in_any_script() {
        use crate::script::{Part, parts};
        use proptest::test_runner::{Config, TestRunner};
        let pieces = [
            "{params.x}",
            "{params.x}",
            "{params.x}",
            "'",
            "\"",
            "\\",
            "$(",
            ")",
            "(",
            "`",
            "$((",
            "))",
            " ",
            "\n",
            "#",
            "<<E\n",
            "<<'E'\n",
            "\nE\n",
            "echo ",
            "a",
            ";",
            "|",
            "&&",
            "$",
            "${{v:-",
            "}}",
            "case a in a) ",
            ";; esac",
            "if true; then ",
            "; fi",
            "{{ ",
            "; }}",
            "[[ ",
            " ]]",
            " -gt 5",
            "((",
            "$[",
            "]",
            "$(case a in a) ",
            "cat ",
            "cat <<E\n",
            "\nE\n",
            "printf '<%s>' ",
            "printf '<%s>' ",
        ];
        let values = [
            "$(: > ran)",
            "`: > ran`",
            "';: > ran;'",
            "\";: > ran;\"",
            "\n: > ran\n",
            "PATH[$(: > ran)]",
            "a  *  b",
            "E",
            "#3",
        ];
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), "").unwrap();
        let cases = std::env::var("ELRIO_TEST_SCRIPTS").map_or(300, |n| n.parse().unwrap());
        let shell = std::env::var("ELRIO_TEST_SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut runner = TestRunner::new(Config {
            failure_persistence: None,
            ..Config::with_cases(cases)
        });
        let script = proptest::collection::vec(proptest::sample::select(pieces.to_vec()), 1..12);
        let value = proptest::sample::select(values.to_vec());
        let tried = runner.run(&(script, value), |(script, value)| {
            let script = script.concat();
            // Refused, which is as good.
            let refused = |p: &Part| matches!(p, Part::Value(_, _, p) if p.refuses().is_some());
            if parts(&script).is_ok_and(|all| all.iter().any(refused)) {
                return Ok(());
            }
            let run = |value: &str| {
                let params = [(n("x"), ParamValue::Str(value.into()))].into();
                let ctx = RenderContext {
                    params: &params,
                    inputs: &BTreeMap::new(),
                    outputs: &BTreeMap::new(),
                };
                let cmd = CommandTemplate::Script(script.clone());
                let Ok(Rendered::Script { values, script }) = render(&cmd, ctx) else {
                    return None;
                };
                let out = std::process::Command::new(&shell)
                    .args(["-c", &format!("{values}{script}")])
                    .current_dir(dir.path())
                    .env("PATH", "/usr/bin:/bin")
                    .stdin(std::process::Stdio::null())
                    .output()
                    .unwrap();
                Some(String::from_utf8_lossy(&out.stdout).into_owned())
            };
            let got = run(value);
            let ran = std::fs::remove_file(dir.path().join("ran")).is_ok();
            proptest::prop_assert!(!ran, "{}", script);
            // Apart from the value, the script does what it does with any other.
            // `$$` is another number each time.
            if let (Some(got), Some(other)) = (got, run("zq"))
                && !script.contains("$$")
                && !value.contains(['>', '\n'])
            {
                proptest::prop_assert_eq!(got, other.replace("zq", value), "{}", script);
            }
            Ok(())
        });
        tried.unwrap();
    }
}
