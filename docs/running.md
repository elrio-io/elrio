# Run and follow pipelines

You can start and follow runs from a terminal, from a browser, or by asking an AI
agent. All three show the same runs, because they read the same history.

This page starts with one person on a laptop and ends with a team sharing a server.
To put elrio on AWS, see [elrio on AWS](../deploy/aws/README.md).

## From a terminal

`elrio pipelines` lists what you can run, and `elrio run <name> --help` says which
files a pipeline needs. The files can be on your computer or in S3:

```sh
elrio run rnaseq --samplesheet s3://lab-data/batch-3/samples.csv \
  --genome s3://refs/GRCh38/genome.fa --gtf s3://refs/GRCh38/genes.gtf
```

Use `elrio plan` with the same options to check everything first. Both look for
missing files, empty files, a sample without its second read file, and a file listed
twice. They report every problem at once, so you don't fix one, wait, and find the
next.

While it runs:

- `elrio watch` shows each step with its memory, CPU and disk, and updates every
  second.
- `elrio logs <step> --follow` prints a step's output as it is written.
- `elrio status` prints the state once, with the reason if a step failed.

These use your latest run. To choose another, write `elrio watch RNASEQ-14`, or add
`--run RNASEQ-14` to `logs` and `status`.
Press Ctrl-C in the terminal that is running the pipeline to stop it.

If a run fails, `elrio run rnaseq … --resume RNASEQ-14` starts a new run that keeps
the steps that finished. `--reuse-from` does the same with a run that succeeded. Add
`--rerun <step>` to run a step again anyway, or `--reuse-only <step>` to keep that
step's results and nothing else. [How it works](how-it-works.md#every-run-runs-every-step)
explains why this isn't automatic.

## In a browser

```sh
elrio serve --allow-launch
```

Open http://127.0.0.1:8080. If another program uses that port, choose one with
`--listen 127.0.0.1:8090`, or set `ELRIO_PORT=8090` where your agent's app starts elrio.
You can see every run, open any step, and read its log. A run's page says at the top what
the run is, how it went and who signed it off. Below that it has five tabs: Overview lists
all of its steps from the start, with how many tasks each has, so you can see how much is
left. Steps draws them as a graph, colored by how each went, with the tasks of the one you
choose. Results, Inputs and History have the rest. Pages update by themselves, within
about two seconds.

The list of runs shows the newest 50, and Next below them leads to the older ones. Search
it by name or title, or narrow it by status, pipeline and version, project, sign-off, who
started the run, and date. A filter can take several choices, such as Failed and Lost, and
says beside each how many runs it would give. Filters look through every run, and several
work together: last month's failed runs of one pipeline take three of them. Press a column's
heading to order the list by it. The page's address holds the filters, the order and the
page, so you can bookmark a list or send it to a colleague.

Columns, above the table, chooses what it shows, and your browser remembers the choice.
Tick two runs to compare them, or any number to move them to a project. A run that is in an
analysis stays where it is, because all of an analysis's runs are in its project: move the
analysis. Changing a filter takes the ticks off, and so does a run's leaving the list, so
that you never move a run the list doesn't have. The runs of a project, of a pipeline and of an analysis are in the same table.

The page of a run that succeeded starts with its results: the files that no later step
read, such as a table of genes or a plot. Its Results tab adds the
files in between, such as trimmed reads, and searches them by name or step. The Inputs tab
has what went into the run: its samplesheet and inputs, each step's settings and software,
and where the pipeline came from.

A step's page has its log. You can search it, go to the first line that reports an
error, wrap long lines, and copy or download the whole of it. Below are charts of the
memory and CPU the step used; point at one to read off a value.

A file opens on a page of its own. Pictures, tables and HTML reports are shown there,
and the page says which step, settings, software and inputs made the file, and whether
that run was rejected. Of a long table you see the first 1,000 rows, and a
file that doesn't fit into columns exactly is shown as text. PDFs and other
kinds have to be downloaded.

A report such as MultiQC's contains code, and whoever wrote the code could use it to act
in your name. elrio therefore shows a report sealed off: its charts work, but it can't
reach your login or anything else in elrio. In Chrome and Edge from version 152 it can't
reach the internet either. Firefox and Safari have no setting that stops every way out,
so there, and in older versions of Chrome and Edge, a report written to do harm could
still pass on what is in the report itself. If a report loads something from a website,
that part stays blank. Download the report to see it whole.

If you accept a second run in an analysis, the page tells you that one is already
accepted, because somebody who takes the accepted results can't tell which of the two to
use. You can still accept both, for example one for each batch.

Without `--allow-launch` the pages only show things. That is the default so that you
can leave the pages open, or show them to others, without worrying that somebody
starts a run.

To start a run, press New run, above the list of runs or on a pipeline's page. The form
names the columns that the pipeline's samplesheet needs, and the values each may have.

To learn about a pipeline first, open it on the Pipelines page. Its page shows what a run
needs, who added the version and from which folder or git tag, and what each step reads,
makes and runs. Runs, Versions and Images have tabs of their own. If elrio still has to
build an image for a step, the Images tab says so and has a Build images button. A run
waits for its images, so building them earlier lets the run start at once. Image builds,
on the Pipelines page, lists every build with its log, also those of a pipeline that is
still only a folder. View runs, beside each pipeline there, opens the list of runs with
only that pipeline's.

The form takes files from the computer that elrio runs on. Type a path, such as
`~/batch-3/samples.csv`, or press Browse, which starts in your home folder. Nothing is
uploaded. elrio reads each of these files whole to check it, and again when the run
starts, so large FASTQ files make the review slow. Files whose names start with a dot are
not listed, but you can type their paths. If a FASTQ file in a folder can't be read,
such as a link to a disk that isn't connected, elrio names it and builds no
samplesheet, so that no sample goes missing. Two kinds of server take only files in S3 here:

- A server with logins. Its disk isn't yours, and anyone who can log in could look
  through it.
- One started without `--allow-launch`, because its pages only show things.

For files in S3, Browse looks through a bucket once you have typed its address, such as
`s3://lab-data/`, because elrio doesn't ask S3 which buckets you have. The next time, it
opens the folder you looked in last, on your computer or in S3. If the pipeline [allows it](writing-pipelines.md#name-the-inputs), you can
pick a folder of FASTQ files and elrio
pairs the files into a samplesheet by their names. It shows the files it couldn't
pair, so that a sample doesn't go missing without anyone noticing. Before anything
starts, you see how many times each step will run and which files it will read. The
form stays as you left it in that browser tab, also when you press Back or open the page
again, until the run starts.

These checks look at names and sizes. They can't tell that two samples' reads were
swapped. Checks of [what is inside the files](https://github.com/elrio-io/elrio/issues/96)
come later.

A run's page has a button to stop it. Steps that finished are kept, so you can resume
the run afterwards.

Once a run has ended, its page has a Run again button. It opens the form with the same
inputs, title and project, so after a mistake in one file you change that file and leave
the rest. On a server with logins, an input that was on someone's computer has to be put in
S3 first, because the server can't read it there. The new run runs every step. To keep the steps that finished,
use `--resume`, or ask your agent to; the page of a run that failed or was stopped shows the
command.

## With an AI agent

For Claude Code, one command connects it:

```sh
claude mcp add elrio -- elrio mcp
```

For Claude Desktop, add this to `claude_desktop_config.json`:

```json
{ "mcpServers": { "elrio": { "command": "elrio", "args": ["mcp"] } } }
```

Then ask it something like "run RNA-seq on the files in s3://lab-data/batch-3" or
"why did sample 4 fail?". The agent can list files in S3, read logs and measurements,
and give you a link to the page of anything it mentions. If the web pages aren't
running, elrio starts them. `elrio serve --stop` stops them again, and leaves runs
going.

elrio asks you before the agent starts or stops a run. The question appears as a
prompt in the agent's own app, and it shows the pipeline, the samples and what would
be reused. The AI can't answer it, but some apps can be set to say yes without asking
you, and elrio can't tell the difference. If your app can't show
prompts, the request waits for you, for up to 7 days:

```sh
elrio approve                 # lists what is waiting
elrio approve 01JB7Q…         # yes
elrio approve 01JB7Q… --no    # no
```

| An agent may | Rule |
|---|---|
| Look at runs, logs, files and pipelines | Always |
| Add a project or an analysis, give a run a title | Always |
| Start a run, stop a run, or reuse earlier results | Asks you |
| Move a run to another project | Asks you |
| Add a pipeline version for others to use | Asks you |
| Add or remove accounts, or sign off results | Never |

These rules cover what the agent does through this connection. An agent that can type
commands in your terminal can also type `elrio run` or `elrio approve`, so keep your
agent's own terminal prompts switched on. On a shared server a person approves in the
browser after signing in. An agent that controls that browser could still press the
button, so we plan to [ask for Touch ID or a security
key](https://github.com/elrio-io/elrio/issues/90).

The history says which agent started a run and how the yes was given, such as "agreed
in a prompt in claude-code". It doesn't claim that a person agreed, because elrio
can't know that.

## Keep runs in order

Every run gets a number from its pipeline, such as `RNASEQ-14`. The number never
changes and is never used twice, so you can put it in a report.

A project groups runs. An analysis groups the runs that tried to answer one
question. Say `RNASEQ-14` failed, `RNASEQ-15` used the wrong annotation, and
`RNASEQ-16` is right. Six months later nobody remembers which was which. Put all three
in one analysis and sign off the one that counts:

```console
$ elrio pipelines add count ./pipelines/count --version 1.0
added pipeline count, code COUNT: its runs are COUNT-1, COUNT-2, …, and its draft runs COUNT-DRAFT-1, …
added count 1.0 (the default) from the folder …
$ elrio projects add "Tumour atlas" --key ATLAS
Added project ATLAS, Tumour atlas.
$ elrio run count --samplesheet data/samples.csv --header data/words.txt --project ATLAS --title "First try"
run COUNT-1  plan …
  count[first]         committed  executed
  count[second]        committed  executed
  report               committed  executed
Succeeded
$ elrio analyses add "Batch 3 quantification" --project ATLAS
Added analysis 1, Batch 3 quantification, in project ATLAS.
$ elrio runs file COUNT-1 --analysis 1
COUNT-1 is now in analysis 1, Batch 3 quantification, and so in project ATLAS.
$ elrio runs sign-off COUNT-1 --accept
COUNT-1 is accepted in analysis 1, Batch 3 quantification.
$ elrio runs --project ATLAS
COUNT-1    succeeded …  3/3 done  count  "First try"
```

You can do all of this later, and in the browser too. Often you only see afterwards
that three runs belong together. In the browser, open Projects and then the project. Its
Analyses tab lists each analysis with the run that was accepted, so you see which result
to use without opening every run. Runs and analyses that you put in no project are under
No project, the last row of the list.

Agents can't sign off. A signed-off run says that a person stands behind the result. In the
browser, press Sign off on the page of a run that is in an analysis. You can accept it,
reject it with or without a reason, or take a sign-off back. A run that failed can't be
accepted. The run's History tab keeps every sign-off with who gave it and when, also those
that were replaced, beside who started, moved, renamed or stopped the run.

## Share a server

On your own laptop, only programs on that laptop can reach elrio, so there is no
login. A server that other computers can reach refuses to start without one.

elrio doesn't keep passwords. People sign in with the account they already have at
work, through Microsoft, Google, Okta or anything else that uses the OpenID Connect
standard. Storing passwords safely is hard, and those services already do it.

First add yourself as an admin, on the server:

```console
$ elrio accounts add priya@example.com --name "Priya Shah" --role admin
Added Priya Shah (priya@example.com) as account 1, an admin.
```

Then register elrio with your sign-in service. Give it the address
`https://elrio.example.com/sign-in/done`, with your own server's name, and start elrio
with what it gives you:

```sh
export ELRIO_SIGN_IN_SECRET=…
elrio serve --listen 0.0.0.0:8080 --address https://elrio.example.com \
  --sign-in microsoft:example.com --sign-in-client <id> --allow-launch
```

- For Microsoft, register a Web app in the Entra admin centre for your own directory
  only. Under Token configuration, add the optional ID-token claims `email` and
  `xms_edov`. Microsoft doesn't otherwise say whether it has checked an email address,
  and elrio only lets in people whose address was checked.
- For Google, create an OAuth client for a web application, set its consent screen to
  Internal, and use `--sign-in google`.
- For anything else, use its address, such as `--sign-in https://example.okta.com`.

An install on AWS made with `elrio cloud up` does all this for you with Amazon
Cognito.

elrio itself speaks plain HTTP, so put it behind something that adds HTTPS. Read
[SECURITY.md](../SECURITY.md) before you open a server to the internet.

### What a pipeline may do on a shared server

The person who starts a pipeline there often didn't write it, and may not have read
it. The server also holds the password to elrio's database. So a server with logins is
stricter than your laptop:

- Every step needs a container or a pixi folder. A step with `"env": {"process": {}}`
  runs straight on the machine, where it could read that password, so elrio refuses the
  pipeline and names the step. If you trust everyone who writes your pipelines, start
  the server with `--allow-process-steps`.
- A pipeline can use the files in its own folder and in S3. It can't use a path such as
  `/data/genome.fa` or `../genome.fa`. Put a small file in the pipeline's folder and a
  big one in S3.

### Who can do what

| Role | Can |
|---|---|
| Member | Look at everything in their projects |
| Launch | Also start and stop runs, name them, group them and sign them off |
| Admin | Everything, including accounts, projects and pipeline versions |

Admins add people under Settings, on the Accounts page. Only the people an admin has added can get in,
even if the whole company uses the same sign-in, unless an admin opens it to the
company's directory.

A project's runs, logs and files are visible only to its members and to admins. To
everyone else they don't seem to exist. A run in no project is visible to everybody
who can sign in. If you take someone off a project, remove their account or cancel
their key, any live log they have open stops within a few seconds. Admins change this in the project's
Members and folders tab. They can also list the project's S3 folders there, so that only
its members can browse them.

### Connect your terminal or your agent

```sh
elrio login https://elrio.example.com                       # your terminal
elrio login https://elrio.example.com --agent claude-code   # an agent
claude mcp add elrio -- elrio mcp --api https://elrio.example.com --agent claude-code
```

Your browser opens and asks you to allow it. That creates a key, which goes into the
Keychain on a Mac or the Credential Manager on Windows. Linux usually has neither, so
there it goes into a file that only you can read.

Your terminal can then show what is on the server. Name the server once, and the commands
that only look go there:

```sh
export ELRIO_API=https://elrio.example.com
elrio runs
elrio watch RNASEQ-14
elrio logs star[WT_REP1] --run RNASEQ-14 --follow
elrio cat <fingerprint> > counts.tsv
```

To do this for one command, add `--api https://elrio.example.com` to it. `elrio
status`, `compare`, `provenance`, `pipelines`, `builds`, `projects`, `analyses` and
`accounts` work the same way. You need no database password and no AWS access, and you
see only the runs that the web pages would show you. So nobody has to share the password
to the database, which would let anyone who has it read every project.

From a terminal you can only look. To start a run, sign one off or change anything else on
a server, use the browser. An agent that can type in your terminal could use your login
too, and the history would then say that you did it. The one exception is `elrio
pipelines add --api`, which waits until you approve it in the browser. A command that
would change something stops and says so, and does not run on your own computer instead,
because its results would then be missing from the server. `elrio pipelines history` can't
read a server's history yet. The pipeline's page has its versions. To work on your own
computer again, run `unset ELRIO_API`.

An agent acts for the person who made its key. It sees only what they see, and can't do
more than their role allows. What it asks for waits on the Requests page. The menu shows how many wait for your answer. Keys stop
working after 30 days, so a key you forgot about doesn't work forever. You can cancel
one at any time on the Agents page.

## Where things are kept

On a laptop, your files are in `.elrio` in your home folder, and your history is in a
Postgres database that elrio runs in Docker. To keep files on another disk, set
`ELRIO_STORE` to a folder there.

To use an S3 bucket, add `--cas s3://your-bucket/elrio` or set `ELRIO_CAS`. The folder
on your computer then only holds copies, which elrio deletes to save space. If it has
results that aren't in S3 yet, elrio stops and tells you to run `elrio store
copy-to-s3` first.

elrio doesn't delete old runs yet, and storage grows with each one. A 50 GB dataset run
ten times is about 500 GB. In S3 that costs about $12 a month.

To get a result out, download it from its page, or use `elrio cat <fingerprint>`.
There is no command yet to [save a whole run as a
folder](https://github.com/elrio-io/elrio/issues/106).

## Update elrio

Run the install command again to get the newest version. A new version sometimes needs
a change to the database. On a laptop elrio makes it the first time you use the new
version, and on AWS `elrio cloud upgrade` does it. If you run your own Postgres, elrio
stops and asks you to run `elrio db migrate`, because other people may be using that
database.

Versions after 0.2.4 are stricter about pipelines on a server with logins. If a
pipeline there has a step without a container, or names a file outside its own folder,
elrio now refuses to start it and says why. [What a pipeline may do on a shared
server](#what-a-pipeline-may-do-on-a-shared-server) says what to change. Neither rule
applies on your own laptop. Everywhere, a step now fails if one of its outputs is
reached through a link that leads out of the step's own folder. Write the file itself
there instead.

Before you add a pipeline that uses `"from": "tables.…"` or a `description`, update
every computer and server that shares your database. elrio 0.3.0 and older can't read
such a pipeline, and once one is in the catalogue they can't list or start any
pipeline.

In versions after 0.3.0, a pipeline that names its samplesheet's file a second time,
under `inputs`, no longer starts with a new samplesheet alone. Before, the steps that
read that input used the old one. elrio says which input it is. Give the new file for
both, or [change the pipeline](writing-pipelines.md#combine-the-samples).

The first `elrio cloud upgrade` to a version after 0.3.0 waits for the runs that are
going, and then for 15 more minutes. It makes the bucket on AWS [keep deleted
files](../deploy/aws/README.md#backups), and AWS says that a file written in the first 15
minutes may seem to be missing, which would fail a run. Update elrio on your own computer
before you start this upgrade, because older versions don't wait. Runs that someone starts
meanwhile begin when the upgrade is done.

In versions after 0.3.0, an input that can't be copied stops only the steps that need
it, and a run's history can say so in a way that older versions can't read. Update
every computer and server that shares your database. Until then, an older one can't
show or resume such a run, or show a list of runs with it in. It says `corrupt row` and
``unknown variant `input_failed` ``. No data is damaged, and updating that elrio fixes it.

Before anyone rejects a run without a reason, update every computer and server that
shares your database. One such rejection stops elrio 0.3.0 and older from showing its
list of runs, that run and its analysis. No data is damaged, and updating that elrio
fixes it.

In versions after 0.3.0, `--api` is an option of every command. A pipeline with an input or
samplesheet named `api` can no longer be started, because its option would have the same
name. Rename it in the pipeline.

## Windows

elrio should work in WSL2, the Linux that comes with Windows, but nobody has tried it.
Install WSL2 and Docker Desktop, switch on Docker's WSL integration, and follow the
Linux steps inside it. Keep your data in Linux's own folders, because reading files
under `/mnt/c` is slow. If you try it, [tell us how it
went](https://github.com/elrio-io/elrio/issues).

## Commands

`elrio <command> --help` lists the options of each. Most take `--json`, for scripts.

| Command | What it does |
|---|---|
| `elrio plan` | Checks a pipeline and its files, and shows what a run would reuse |
| `elrio run` | Runs a pipeline |
| `elrio pipelines` | Lists pipelines, and adds or retires versions |
| `elrio builds` | Lists container builds, with their logs |
| `elrio status` | Shows the state of each step in a run |
| `elrio watch` | Shows a run live |
| `elrio logs` | Prints a step's log |
| `elrio provenance` | Shows what made a file |
| `elrio compare` | Compares two runs step by step |
| `elrio runs` | Lists runs, and titles, files or signs off one |
| `elrio analyses` | Lists, adds and files analyses |
| `elrio projects` | Lists projects, and sets their members and S3 folders |
| `elrio accounts` | Lists, adds and removes the people who can sign in |
| `elrio cat` | Prints a stored file |
| `elrio store` | Shows which database the store belongs to, copies it to S3, or takes it over if its database was lost |
| `elrio serve` | Starts the web pages and the API ([its description](../schema/openapi.json)) |
| `elrio mcp` | Connects an AI agent |
| `elrio login` | Signs in your terminal or an agent to a server |
| `elrio cloud` | Sets up, upgrades or takes down elrio on AWS |
| `elrio approve` | Answers what agents have asked for |
| `elrio worker` | Makes this computer run steps for others |
| `elrio db` | Starts, stops or updates the database |
| `elrio schema` | Writes the schemas of elrio's file formats |
