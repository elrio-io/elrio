"""Tests for rotate-db-password.py: python3 deploy/aws/scripts/test_rotate_db_password.py"""

import importlib.util
import json
import os
import pathlib
import stat
import subprocess
import tempfile
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location("rotate", pathlib.Path(__file__).with_name("rotate-db-password.py"))
rotate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rotate)


class Down(Exception):
    """The laptop went away."""


class Pretend(rotate.Install):
    """An install in memory: a secret with stages, a database that takes one
    password, and a server machine that uses one."""

    def __init__(self, running="", workers=(), stop_at=None):
        self.region, self.secret, self.server, self.db = "eu-west-1", "arn", "i-1", "db-1"
        self.at = {"AWSCURRENT": "old", "AWSPREVIOUS": "older"}
        self.database = self.machine = "old"
        self.running, self.up, self.held = running, list(workers), False
        self.stop_at, self.made, self.said = stop_at, 0, []

    def step(self, name):
        if self.stop_at == name:
            self.stop_at = None
            raise Down(name)

    def on_server(self, script, comment):
        if script == rotate.HOLD:
            self.held = True
        elif script == rotate.RELEASE:
            self.held = False
        elif script == rotate.RUNNING:
            return self.running
        else:
            self.step("move")
            self.machine = self.at["AWSCURRENT"]
        return ""

    def takes(self, stage):
        return "yes" if self.at[stage] == self.database else "no"

    def stages(self):
        return dict(self.at)

    def workers(self):
        return self.up

    def make_pending(self):
        self.made += 1
        self.at["AWSPENDING"] = f"new{self.made}"
        self.step("made")

    def give_to_database(self):
        self.step("give")
        self.database = self.at["AWSPENDING"]
        self.step("given")

    def make_current(self):
        self.at["AWSPREVIOUS"], self.at["AWSCURRENT"] = self.at["AWSCURRENT"], self.at["AWSPENDING"]
        self.step("current")

    def finish(self):
        self.step("finish")
        del self.at["AWSPENDING"]

    def rotate(self):
        rotate.rotate(self, say=self.said.append, wait=lambda s: None)


class Rotate(unittest.TestCase):
    def done(self, i):
        self.assertEqual((i.database, i.machine, i.at["AWSCURRENT"]), ("new1", "new1", "new1"))
        self.assertEqual(i.at["AWSPREVIOUS"], "old")
        self.assertNotIn("AWSPENDING", i.at)
        self.assertFalse(i.held)

    def test_the_database_the_secret_and_the_server_get_the_new_password(self):
        i = Pretend()
        i.rotate()
        self.done(i)

    def test_it_carries_on_from_wherever_it_stopped(self):
        for where in ("made", "give", "given", "current", "move", "finish"):
            with self.subTest(where):
                i = Pretend(stop_at=where)
                with self.assertRaises(Down):
                    i.rotate()
                # The password the database takes is never lost.
                self.assertIn(i.database, i.at.values())
                i.rotate()
                self.done(i)

    def test_nothing_changes_while_a_run_or_a_worker_is_up(self):
        for i in (Pretend(running="RNASEQ-4"), Pretend(workers=["i-9"])):
            with self.assertRaises(rotate.Stop):
                i.rotate()
            self.assertEqual((i.database, i.machine, i.made, i.held), ("old", "old", 0, False))

    def test_it_is_not_done_while_the_database_takes_the_old_password(self):
        i = Pretend()
        i.takes = lambda stage: "yes"
        with self.assertRaises(rotate.Stop):
            i.rotate()
        self.assertIn("AWSPENDING", i.at)

    def test_no_password_is_an_argument_or_stays_in_a_file(self):
        i = Pretend()
        asked, files = [], []
        secret = {"username": "elrio", "password": "s3cret-old", "host": "h", "port": 5432}

        def run(args, **_):
            asked.append(args)
            if "--cli-input-json" in args:
                path = pathlib.Path(args[args.index("--cli-input-json") + 1][len("file://") :])
                self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
                files.append((path, json.loads(path.read_text())))
            says = {
                "get-random-password": {"RandomPassword": "s3cret-new"},
                "get-secret-value": {"SecretString": json.dumps(secret)},
            }.get(args[2], {})
            return subprocess.CompletedProcess(args, 0, json.dumps(says), "")

        with mock.patch.object(subprocess, "run", run):
            rotate.Install.make_pending(i)
            rotate.Install.give_to_database(i)
        self.assertNotIn("s3cret", json.dumps(asked))
        (_, put), (_, change) = files
        self.assertEqual(json.loads(put["SecretString"]), {**secret, "password": "s3cret-new"})
        self.assertEqual(put["VersionStages"], ["AWSPENDING"])
        self.assertEqual(change["MasterUserPassword"], "s3cret-old")  # what the secret says
        self.assertFalse(any(path.exists() for path, _ in files))


class OnTheServer(unittest.TestCase):
    """The scripts themselves, with stand-ins for the programs they use."""

    def test_a_run_that_waits_to_be_taken_over_is_in_progress_too(self):
        runs = [
            {"run_id": "01A", "number": "TOY-1", "state": "running"},
            {"run_id": "01B", "number": "TOY-2", "state": "interrupted"},
            {"run_id": "01C", "state": "succeeded"},
            {"run_id": "01D", "state": "lost"},
        ]
        with tempfile.TemporaryDirectory() as d:
            says = pathlib.Path(d) / "elrio"
            says.write_text(f"#!/bin/sh\ncat <<'EOF'\n{json.dumps(runs)}\nEOF\n")
            says.chmod(0o755)
            script = rotate.RUNNING.replace("/usr/local/bin/elrio-env /usr/local/bin/elrio", str(says))
            out = subprocess.run(["bash", "-c", script], capture_output=True, text=True, check=True)
        self.assertEqual(out.stdout.split(), ["TOY-1", "TOY-2"])

    def run_script(self, body, stage="", ping="exit 0", serve="exit 0"):
        with tempfile.TemporaryDirectory() as d:
            d = pathlib.Path(d)
            secret = json.dumps({"username": "elrio", "password": "a^b=c", "host": "h", "port": 5432, "dbname": "elrio"})
            for name, does in {
                "aws": f"echo '{secret}'",
                "elrio": ping,
                "systemctl": f'echo "$*" >> {d}/restarted',
                "curl": serve,
                "sleep": "exit 0",
            }.items():
                (d / name).write_text(f"#!/bin/bash\n{does}\n")
                (d / name).chmod(0o755)
            (d / "env").write_text("ELRIO_DB='postgres://old'\nAWS_REGION='eu-west-1'\n")
            env = {"PATH": f"{d}:{os.environ['PATH']}", "ELRIO_ETC": str(d), "ELRIO_BIN": str(d / "elrio")}
            script = Pretend().script(body, stage)
            done = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)
            self.assertNotIn("a%5Eb", done.stdout + done.stderr)
            return done, (d / "env").read_text(), stat.S_IMODE((d / "env").stat().st_mode), (d / "restarted").exists()

    def test_it_says_whether_the_database_takes_a_password(self):
        refused = "echo 'db error: FATAL: password authentication failed for user \"elrio\"' >&2; exit 2"
        for ping, says in (("exit 0", "yes"), (refused, "no"), ("echo 'cannot connect' >&2; exit 2", "unknown")):
            done, *_ = self.run_script(rotate.TRY, "AWSPENDING", ping=ping)
            self.assertEqual((done.returncode, done.stdout.strip()), (0, says), done.stderr)

    def test_the_server_moves_to_the_new_password_and_keeps_its_other_settings(self):
        done, env, mode, restarted = self.run_script(rotate.MOVE)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(
            env,
            "ELRIO_DB='postgres://elrio:a%5Eb%3Dc@h:5432/elrio?sslmode=require&sslrootcert=/etc/elrio/rds-ca.pem'\n"
            "AWS_REGION='eu-west-1'\n",
        )
        self.assertEqual(mode, 0o600)
        self.assertTrue(restarted)

    def test_a_server_that_does_not_answer_is_a_failure(self):
        done, *_ = self.run_script(rotate.MOVE, serve="exit 7")
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("does not answer", done.stderr)


if __name__ == "__main__":
    unittest.main()
