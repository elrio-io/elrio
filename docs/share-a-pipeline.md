# Share a pipeline with your team

When your pipeline works, save it as a version. Your colleagues can then start it by name,
and what they run doesn't change while you go on editing.

## Save a version

```console
$ elrio pipelines add count ./pipelines/count --version 1.0
added pipeline count, code COUNT: its runs are COUNT-1, COUNT-2, …, and its draft runs COUNT-DRAFT-1, …
added count 1.0 (the default) from the folder …
$ elrio run count --samplesheet data/samples.csv --header data/words.txt
run COUNT-1  plan …
  count[first]         committed  executed
  count[second]        committed  executed
  report               committed  executed
Succeeded
```

elrio copies the folder and its containers. A version never changes after that. To correct
something, add another version.

This adds it on your own computer. For a server that your team shares, use the next
section.

## Put it on your team's server

The server fetches pipelines from a git repository. Push your pipeline there and give the
commit a tag, such as `rnaseq-v1.0`.

An admin can then add it on the server's **Pipelines** page, or from a terminal:

```sh
elrio login https://elrio.example.com
elrio pipelines add rnaseq github.com/your-lab/pipelines//rnaseq@rnaseq-v1.0 \
  --version 1.0 --api https://elrio.example.com
```

The two slashes come before the folder that the pipeline is in. After the `@` is the tag.
Your browser opens, and the version is added when you approve it there.

[Our own pipelines](https://github.com/elrio-io/pipelines) are laid out this way, with a folder and a tag for each.

For a private repository, [give the server a key](#give-the-server-a-key-to-a-private-repository)
first.

### Rules on a server

People who start a pipeline on a server may not have read it, so a server with logins is
stricter than your laptop:

- Every step needs a container or a list of packages.
- The pipeline can only use files in its own folder and in S3. Put small files in the
  folder and big ones, such as a genome, in S3.
- A symbolic link must lead to a file in the same repository.

## Choose the version people get

The first version is the default. A new one isn't, so that adding it changes nothing for
colleagues who are in the middle of something. When it is ready:

```sh
elrio pipelines default rnaseq 1.1
```

To try a version before that, run `elrio run rnaseq@1.1`. To stop people from starting an
old one, use `elrio pipelines retire rnaseq 1.0`. It can't be deleted, because old runs
refer to it.

For a shared server, both commands have to be run on the server machine itself. On AWS,
[`scripts/orch.sh`](look-after-aws.md#scripts-for-looking-inside) does that from
your laptop.

## Help people fill in the form

People who start your pipeline see its names for files, such as `gtf`. Add a sentence that
says what each one is:

```json
"description": "Counts the reads of each gene in RNA-seq samples.",
"inputs": {
  "gtf": { "description": "The gene annotation, as GTF. Use the same release as the genome." }
}
```

An input without a `path`, like this one, has to be given for every run. That is right for
a genome or an annotation, where a default could be the wrong one.

If the samplesheet lists FASTQ files, add `"from_folder": "fastq"` to the table. The form
then offers to fill it in from a folder. [`prefill`](pipeline-json.md#tables) gives the other
columns a value to start with. Use it only where the value is safe for every sample, such
as `auto`, because people may not change it.

## Give the server a key to a private repository

On AWS, make a key that can only read, and store it in the AWS account. Give the region that
elrio is in, or the server won't find the key:

```sh
ssh-keygen -t ed25519 -N '' -C elrio-pipelines -f pipelines-deploy-key
aws secretsmanager create-secret --region us-east-1 --name elrio/pipelines-deploy-key \
  --secret-string file://pipelines-deploy-key
```

1. On GitHub, open the repository's **Settings**, then **Deploy keys**, and add the content of
   `pipelines-deploy-key.pub`. Leave **Allow write access** off.
2. Delete both files from your computer.
3. Restart elrio with [`scripts/orch.sh`](look-after-aws.md#scripts-for-looking-inside):

   ```sh
   scripts/orch.sh 'systemctl restart elrio-serve'
   ```

Then name the pipeline as `git@github.com:your-lab/pipelines.git//rnaseq@rnaseq-v1.0`. Worker
machines can read this key too.

On a server of your own, elrio uses whatever git sign-in that machine has.
