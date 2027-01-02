# Let people sign in

This page is for the admin of an elrio that a team shares. It shows how to add people,
choose what they can do, and connect their terminals. If you
[set up elrio on AWS](../deploy/aws/README.md), logins already work, and you can start with
[adding people](#add-people).

## Add people

Open **Settings**, then **Accounts**, and add each person with their work email address and
a role. Nobody else can get in, even if the whole company uses the same sign-in, unless you
open elrio to your company's directory there.

elrio never sees a password. People sign in with an account they already have, or on AWS
with one that AWS makes for them.

## Who can do what

| Role | Can |
|---|---|
| Member | Look at everything in their projects |
| Launch | Also start and stop runs, name them, group them and sign them off |
| Admin | Everything, including accounts, projects and pipeline versions |

These roles are fixed for now.

## Keep a project private

Only a project's members and admins can see its runs, logs and files. For everyone else the
project doesn't seem to exist. **A run in no project is visible to everybody who can sign
in.**

Open the project and its **Members and folders** tab to add people. You can also list the
project's S3 folders there, so that only its members can browse them, and [connect your
team's own buckets](your-buckets.md) to it.

If you remove someone from a project, or remove their account, they lose access within a few
seconds. A run that they or their agent asked for there, and that hasn't started yet, then
doesn't start. If you change someone's role to Member, no run of theirs that is still waiting
starts.

## Connect a terminal

Each person can sign in from their own terminal:

```sh
elrio login https://elrio.example.com
```

The browser opens and asks them to allow it. The key goes into the Keychain on a Mac. On
Linux it goes into a file that only that person can read. It stops working after 30 days,
and they then sign in again. They can cancel a key at any time on the **Agents** page.

They can then [look at the server's runs](run-from-terminal.md#look-at-runs-on-a-shared-server)
from that terminal. Nobody needs the password to the database for it. Don't share that
password, because whoever has it can read every project.

[An AI agent](ai-agent.md#connect-it) gets a key of its own in the same way.

## Set up sign-in on a server of your own

You only need this if you run `elrio serve` yourself, without `elrio cloud up`. A server
that other computers can reach refuses to start without logins.

1. On the server, add yourself as the first admin:

   ```console
   $ elrio accounts add priya@example.com --name "Priya Shah" --role admin
   Added Priya Shah (priya@example.com) as account 1, an admin.
   ```

2. Register elrio with the service that holds your company's accounts. As the address to
   return to, give `https://elrio.example.com/sign-in/done`, with your own server's name.

   | Service | What to do there | `--sign-in` |
   |---|---|---|
   | Microsoft | In the Entra admin center, register a Web app for your own directory only. Under Token configuration, add the optional ID-token claims `email` and `xms_edov` | `microsoft:example.com` |
   | Google | Create an OAuth client for a web application, and set its consent screen to Internal | `google` |
   | Okta or another OpenID Connect service | Create a web application | Its address, such as `https://example.okta.com` |

3. Start elrio with the ID and secret that the service gives you:

   ```sh
   export ELRIO_SIGN_IN_SECRET=…
   elrio serve --listen 0.0.0.0:8080 --address https://elrio.example.com \
     --sign-in microsoft:example.com --sign-in-client <id> --allow-launch
   ```

4. Put something in front of it that adds HTTPS, because elrio itself doesn't.

Read [SECURITY.md](../SECURITY.md) before you open a server to the internet.

A server with logins [refuses some pipelines](share-a-pipeline.md#rules-on-a-server) that
could read its secrets. If you trust everyone who writes your pipelines, you can start it
with `--allow-process-steps`.
