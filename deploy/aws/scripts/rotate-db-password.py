#!/usr/bin/env python3
"""Gives the install's database a new random password, and moves the server
machine to it: python3 deploy/aws/scripts/rotate-db-password.py

Run it with admin rights in the AWS account (AWS_PROFILE, AWS_REGION,
ELRIO_STACK), while no run is in progress. It never prints a password, nor
gives one to a program as an argument, which other programs could read.

If it stops half-way, run it again: it carries on. The new password is kept
in the database's secret as AWSPENDING before the database gets it, and stays
marked so until the server machine works with it.
"""

import json
import os
import subprocess
import sys
import tempfile
import time
import uuid

# What RDS does not take, and what a web address or a shell reads as its own.
EXCLUDED = " %+~`#$&*()|[]{}:;<>?!'/@\"\\"

# On the server machine, as root. `ELRIO_ETC` and `ELRIO_BIN` are for the tests.
COMMON = """\
set -euo pipefail
etc=${ELRIO_ETC:-/etc/elrio} elrio=${ELRIO_BIN:-/usr/local/bin/elrio}
region=@REGION@ secret=@SECRET@
# The database's address with the password at a stage of the secret, made as
# lib/elrio-stack.ts makes it when a machine starts.
url() {
  aws secretsmanager get-secret-value --region "$region" --secret-id "$secret" \\
    --version-stage "$1" --query SecretString --output text |
    python3 -c 'import json,sys,urllib.parse as u; s=json.load(sys.stdin); print("postgres://%s:%s@%s:%s/%s?sslmode=require&sslrootcert=/etc/elrio/rds-ca.pem" % (u.quote(s["username"],safe=""), u.quote(s["password"],safe=""), s["host"], s["port"], s.get("dbname","elrio")))'
}
"""

# Whether the database takes the password at a stage: yes, no or unknown.
TRY = """\
db=$(url @STAGE@)
if said=$(ELRIO_DB="$db" "$elrio" db ping 2>&1); then echo yes
elif [[ $said == *"password authentication failed"* ]]; then echo no
else echo unknown; fi
"""

# Moves the server machine to the current password.
MOVE = """\
db=$(url AWSCURRENT)
ELRIO_DB="$db" python3 - "$etc/env" <<'PY'
import os, sys
path = sys.argv[1]
lines = open(path).read().splitlines()
assert sum(l.startswith("ELRIO_DB=") for l in lines) == 1, "no ELRIO_DB in " + path
new = ["ELRIO_DB='%s'" % os.environ["ELRIO_DB"] if l.startswith("ELRIO_DB=") else l for l in lines]
fd = os.open(path + ".new", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w") as f:
    f.write("\\n".join(new) + "\\n")
os.replace(path + ".new", path)
PY
systemctl restart elrio-serve
for i in $(seq 60); do
  if curl -sf -o /dev/null http://127.0.0.1:8080/; then echo answers; exit; fi
  sleep 2
done
echo "elrio serve does not answer" >&2
exit 1
"""

HOLD = "mkdir -p /run/elrio && touch -d '+1 hour' /run/elrio/launches-held"
RELEASE = "rm -f /run/elrio/launches-held"
RUNNING = """\
set -euo pipefail
/usr/local/bin/elrio-env /usr/local/bin/elrio --json runs --limit 100000 |
  python3 -c 'import json,sys; print(" ".join(r.get("number") or r["run_id"] for r in json.load(sys.stdin) if r["state"] in ("running", "interrupted")))'
"""


class Stop(Exception):
    pass


def aws(*args, given=None):
    """Asks AWS. `given`, what may hold a password, goes through a file that
    only this person can read, and only while AWS is asked."""
    path = None
    try:
        if given is not None:
            fd, path = tempfile.mkstemp()
            with os.fdopen(fd, "w") as f:
                json.dump(given, f)
            args = (*args, "--cli-input-json", f"file://{path}")
        done = subprocess.run(["aws", *args, "--output", "json"], capture_output=True, text=True)
    finally:
        if path:
            os.remove(path)
    if done.returncode != 0:
        raise Stop(f"aws {args[0]} {args[1]}: {done.stderr.strip()}")
    return json.loads(done.stdout) if done.stdout.strip() else {}


class Install:
    def __init__(self, stack, region):
        self.region = region
        outputs = aws("cloudformation", "describe-stacks", "--stack-name", stack)["Stacks"][0]["Outputs"]
        out = {o["OutputKey"]: o["OutputValue"] for o in outputs}
        self.secret, self.server = out["DbSecretArn"], out["OrchestratorId"]
        parts = aws("cloudformation", "describe-stack-resources", "--stack-name", stack)["StackResources"]
        (self.db,) = [r["PhysicalResourceId"] for r in parts if r["ResourceType"] == "AWS::RDS::DBInstance"]

    def script(self, body, stage=""):
        filled = (COMMON + body).replace("@REGION@", self.region).replace("@SECRET@", self.secret)
        return filled.replace("@STAGE@", stage)

    def on_server(self, script, comment):
        """What `script` prints on the server machine."""
        asked = {
            "DocumentName": "AWS-RunShellScript",
            "InstanceIds": [self.server],
            "Comment": comment,
            "Parameters": {"commands": ["#!/bin/bash\n" + script]},
        }
        sent = aws("ssm", "send-command", given=asked)["Command"]["CommandId"]
        for _ in range(150):
            time.sleep(2)
            try:
                got = aws("ssm", "get-command-invocation", "--command-id", sent, "--instance-id", self.server)
            except Stop as e:
                if "InvocationDoesNotExist" in str(e):
                    continue
                raise
            if got["Status"] == "Success":
                return got["StandardOutputContent"].strip()
            if got["Status"] not in ("Pending", "InProgress", "Delayed"):
                raise Stop(f"{comment}: {got['Status']}: {got['StandardErrorContent'].strip()}")
        raise Stop(f"{comment}: no answer from the server machine within 5 minutes")

    def takes(self, stage):
        return self.on_server(self.script(TRY, stage), "elrio: try the database password")

    def stages(self):
        """Each stage's version of the secret."""
        got = aws("secretsmanager", "describe-secret", "--secret-id", self.secret)["VersionIdsToStages"]
        return {stage: version for version, stages in got.items() for stage in stages}

    def workers(self):
        got = aws(
            "ec2", "describe-instances", "--filters", "Name=tag:elrio-pool,Values=*",
            "Name=instance-state-name,Values=pending,running",
        )
        return [i["InstanceId"] for r in got["Reservations"] for i in r["Instances"]]

    def make_pending(self):
        made = aws(
            "secretsmanager", "get-random-password", "--password-length", "32",
            "--exclude-characters", EXCLUDED, "--require-each-included-type",
        )["RandomPassword"]
        # Everything else in it stays: the user, the host, the port.
        kept = self.read("AWSCURRENT")
        kept["password"] = made
        aws("secretsmanager", "put-secret-value", given={
            "SecretId": self.secret,
            "ClientRequestToken": str(uuid.uuid4()),
            "SecretString": json.dumps(kept),
            "VersionStages": ["AWSPENDING"],
        })

    def read(self, stage):
        got = aws("secretsmanager", "get-secret-value", "--secret-id", self.secret, "--version-stage", stage)
        return json.loads(got["SecretString"])

    def give_to_database(self):
        aws("rds", "modify-db-instance", given={
            "DBInstanceIdentifier": self.db,
            "MasterUserPassword": self.read("AWSPENDING")["password"],
            "ApplyImmediately": True,
        })

    def make_current(self):
        at = self.stages()
        aws(
            "secretsmanager", "update-secret-version-stage", "--secret-id", self.secret,
            "--version-stage", "AWSCURRENT", "--move-to-version-id", at["AWSPENDING"],
            "--remove-from-version-id", at["AWSCURRENT"],
        )

    def finish(self):
        aws(
            "secretsmanager", "update-secret-version-stage", "--secret-id", self.secret,
            "--version-stage", "AWSPENDING", "--remove-from-version-id", self.stages()["AWSPENDING"],
        )


def rotate(install, say=print, wait=time.sleep):
    install.on_server(HOLD, "elrio: hold new runs")
    # Once the database may have the new password, the only way is forward.
    forward = False
    try:
        pending = "AWSPENDING" in install.stages()
        forward = pending and install.takes("AWSPENDING") == "yes"
        if pending:
            say("Carrying on with the new password that is already in the secret.")
        if not forward:
            # A run or worker would lose the database half-way.
            if running := install.on_server(RUNNING, "elrio: list the runs in progress"):
                raise Stop(f"runs are in progress: {running}. Wait for them, then run this again")
            if workers := install.workers():
                raise Stop(f"worker machines are up: {' '.join(workers)}. They leave after 15 idle minutes; then run this again")
            say("New runs wait. No run is in progress.")
            if not pending:
                install.make_pending()
                say("Made a new password, and kept it in the secret.")
            forward = True
            install.give_to_database()
            for _ in range(40):
                if install.takes("AWSPENDING") == "yes":
                    break
                wait(10)
            else:
                raise Stop("the database does not take the new password yet")
        say("The database takes the new password.")
        at = install.stages()
        if at["AWSPENDING"] != at["AWSCURRENT"]:
            install.make_current()
        install.on_server(install.script(MOVE), "elrio: move the server to the new password")
        say("The server machine uses it, and answers.")
        old = install.takes("AWSPREVIOUS")
        if old != "no":
            raise Stop(f"the database should refuse the old password. Does it take it? {old}")
        say("The database refuses the old one.")
        install.finish()
    except BaseException:
        if forward:
            say("Stopped half-way. New runs wait for up to an hour and a quarter. Run this again to carry on.")
        else:
            install.on_server(RELEASE, "elrio: let runs start again")
        raise
    install.on_server(RELEASE, "elrio: let runs start again")
    say("Done. Runs start again.")


def main():
    install = Install(os.environ.get("ELRIO_STACK", "Elrio"), os.environ.setdefault("AWS_REGION", "eu-west-1"))
    print(f"This changes the password of the database {install.db}, and restarts elrio on {install.server}.")
    print("Pages may show errors for a few minutes. No data changes.")
    if input("Go ahead? [y/N] ").strip().lower() != "y":
        sys.exit("Nothing changed.")
    try:
        rotate(install)
    except Stop as e:
        sys.exit(f"error: {e}")


if __name__ == "__main__":
    main()
