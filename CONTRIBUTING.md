# Contributing

elrio is young and changes every day. The most useful thing you can do now is
try it and say what went wrong.

## Something is wrong, or missing

Open an [issue](https://github.com/elrio-io/elrio/issues). For a fault, say what
you ran, what you expected and what happened instead, with your version from
`elrio --version`. Leave out anything private, such as sample names or
patients' data: anyone can read issues.

If it is a security problem, [report it privately](SECURITY.md) instead.

## Changing the code

**We can't accept code from outside the project yet,** because how
contributors agree to its licence isn't settled. Until then, please open an issue and describe the change
you'd like. You are free to change your own copy, under the
[Apache-2.0 licence](LICENSE).

The tests don't start by themselves on a pull request from outside. A
maintainer reads the change first and then lets them run.

To build elrio, see [Try it](README.md#try-it). [CLAUDE.md](CLAUDE.md) has the
commands for the tests and the rules every change follows, and
[ARCHITECTURE.md](ARCHITECTURE.md) says how elrio works inside.
