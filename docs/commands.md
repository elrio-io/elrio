# Every command

`elrio <command> --help` lists the options of each. Most take `--json`, for scripts.

| Command | What it does |
|---|---|
| `elrio run` | Runs a pipeline |
| `elrio plan` | Checks a pipeline and its files, and shows what a run would reuse |
| `elrio watch` | Shows a run live |
| `elrio status` | Shows the state of each step in a run |
| `elrio logs` | Prints a step's log |
| `elrio compare` | Compares two runs step by step |
| `elrio provenance` | Shows what made a file |
| `elrio export` | Saves a run's results as a folder |
| `elrio cat` | Prints a stored file |
| `elrio runs` | Lists runs, and titles, groups, signs off, [cleans up](free-space.md) or [takes over](failed-runs.md#the-run-says-interrupted) one |
| `elrio analyses` | Lists, adds and groups analyses |
| `elrio projects` | Lists projects, and sets their members, S3 folders and when their runs are [cleaned up](free-space.md) |
| `elrio buckets` | Lists what projects may use of [your own S3 buckets](your-buckets.md), and connects or disconnects one |
| `elrio pipelines` | Lists pipelines, and adds or retires versions |
| `elrio builds` | Lists container builds, with their logs |
| `elrio serve` | Starts the web UI and the [API](#the-api) |
| `elrio mcp` | Connects an AI agent |
| `elrio approve` | Answers what agents have asked for |
| `elrio login` | Signs in your terminal or an agent to a server |
| `elrio accounts` | Lists, adds and removes the people who can sign in |
| `elrio cloud` | Sets up, upgrades or takes down elrio on AWS, and changes which internet addresses can reach it |
| `elrio worker` | Makes this computer run steps for others |
| `elrio db` | Starts, stops or updates the database |
| `elrio store` | Shows which database the stored files belong to, copies them to S3, or takes them over if that database was lost |
| `elrio schema` | Writes the schemas of elrio's file formats |

## Settings

You can set these in your shell, so that you don't have to repeat the option.

| Variable | Option | What it sets |
|---|---|---|
| `ELRIO_STORE` | `--store` | The folder for files, `.elrio` in your home folder unless you say otherwise |
| `ELRIO_CAS` | `--cas` | An S3 address for files, such as `s3://your-bucket/elrio` |
| `ELRIO_DB` | `--db` | The address of a Postgres database of your own |
| `ELRIO_API` | `--api` | The address of a shared server to [look at](run-from-terminal.md#look-at-runs-on-a-shared-server), such as `https://elrio.example.com` |
| `ELRIO_PORT` | `--listen` | The port of the web UI, 8080 unless you say otherwise |
| `ELRIO_RUNTIME` | `--runtime` | `docker` or `podman` |
| `ELRIO_TAKE_OVER_WITHIN` | | For how many minutes a run on worker machines may be [interrupted](failed-runs.md#the-run-says-interrupted) before it is lost: 60 unless you say otherwise, 0 for not at all, and a year at most |
| `ELRIO_CACHE_MAX_GB` | `--cache-max-gb` | With S3, how much disk to use for copies |

## The API

`elrio serve` answers the same questions over HTTP, so that you can write programs that use
it. [Its description](../schema/openapi.json) is in the OpenAPI format, which most
languages have tools for.
