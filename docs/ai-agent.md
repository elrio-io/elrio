# Work with an AI agent

An AI agent, such as Claude Code, can look up your runs, read logs and measurements, and
ask to start runs for you. This page shows how to connect one, and what it may do.

## Connect it

You need elrio on your computer. For Claude Code, run:

```sh
claude mcp add elrio -- elrio mcp
```

For Claude Desktop, add this to `claude_desktop_config.json`:

```json
{ "mcpServers": { "elrio": { "command": "elrio", "args": ["mcp"] } } }
```

Other agents can connect if they support MCP, a standard way to give an agent tools. The
command is `elrio mcp`.

To connect an agent to your team's server:

```sh
elrio login https://elrio.example.com --agent claude-code
claude mcp add elrio -- elrio mcp --api https://elrio.example.com --agent claude-code
```

It then acts for you: it sees what you see, and can't do more than you can.

## Ask it something

> Why did compare_groups fail in EXPRESSION-DRAFT-1? Show me the log, and check its memory
> before you suggest a change.

> Run RNA-seq on the files in s3://lab-data/batch-3.

> Run it again with min_length 30.

> Compare RNASEQ-14 with RNASEQ-16, and tell me why the counts differ.

It answers with links to the pages in elrio, so you can check what it says.

A coding agent can also write a pipeline. Ask it to read [Turn your scripts into a
pipeline](write-a-pipeline.md) and to check its work with `elrio plan`.

## What it may do

| An agent may | Rule |
|---|---|
| Look at runs, logs, files and pipelines | Always |
| Add a project or an analysis, or give a run a title | Always |
| Start a run, stop a run, clean one up, or reuse earlier results | Asks you |
| Move a run to another project | Asks you |
| Add a pipeline version for others to use | Asks you |
| Add or remove accounts, or sign off results | Never |

You can't [change these rules](https://github.com/elrio-io/elrio/issues/100) yet.

## How it asks you

The question appears in the agent's own app. It shows the pipeline, the samples, the
settings that aren't the defaults, and what would be reused. If the app can't show questions, the request waits for up to 7 days, and
you answer in a terminal:

```sh
elrio approve                 # lists what is waiting
elrio approve 01JB7Q…         # yes
elrio approve 01JB7Q… --no    # no
```

On a server, you answer on the **Requests** page.

## What the rules can't stop

They cover what an agent does through this connection. An agent that can type in your
terminal can also type `elrio run` or `elrio approve` itself. So leave on the setting that
makes your agent ask before it runs commands. Some apps can also be set to answer yes
without showing you the question, and elrio can't tell the difference.

A run's **History** tab says which agent started it and how the yes was given.
