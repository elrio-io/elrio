-- 1: every table as of 0.1.353, the last release before numbered migrations.
-- Everything here is IF NOT EXISTS or OR REPLACE, because it is also applied,
-- once, to databases that those releases made. Later migrations need not be.
-- Never edit a released migration: add another (ARCHITECTURE.md §10).

-- The work queue (ARCHITECTURE.md §14.3).
CREATE TABLE IF NOT EXISTS elrio_events (
  seq     BIGSERIAL PRIMARY KEY,
  run_id  TEXT NOT NULL,
  ts_ms   BIGINT NOT NULL,          -- wall clock; the log is never hashed
  kind    TEXT NOT NULL,
  payload JSONB NOT NULL
);
CREATE INDEX IF NOT EXISTS elrio_events_run ON elrio_events (run_id, seq);
CREATE INDEX IF NOT EXISTS elrio_events_kind ON elrio_events (kind, seq);
CREATE OR REPLACE FUNCTION elrio_events_append_only() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  RAISE EXCEPTION 'events are append-only';
END
$$;
CREATE OR REPLACE TRIGGER elrio_events_no_change BEFORE UPDATE OR DELETE ON elrio_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_events_no_truncate BEFORE TRUNCATE ON elrio_events
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();
-- Projection: written in the same statement as its event, rebuildable from elrio_events.
CREATE TABLE IF NOT EXISTS elrio_blob_producers (
  blob      TEXT NOT NULL,
  task_hash TEXT NOT NULL,
  manifest  TEXT NOT NULL,
  seq       BIGINT NOT NULL REFERENCES elrio_events (seq)
);
CREATE INDEX IF NOT EXISTS elrio_blob_producers_blob ON elrio_blob_producers (blob);
-- Projection (ARCHITECTURE.md §16.2): each run's result for each step,
-- written in the same statement as its OutputsCommitted or TaskReused.
-- Committing a result is appending that event.
CREATE TABLE IF NOT EXISTS elrio_run_results (
  run_id    TEXT NOT NULL,
  step      TEXT NOT NULL,
  task_hash TEXT NOT NULL,
  manifest  TEXT NOT NULL,
  from_run  TEXT,
  seq       BIGINT NOT NULL REFERENCES elrio_events (seq),
  PRIMARY KEY (run_id, step)
);
CREATE INDEX IF NOT EXISTS elrio_run_results_hash ON elrio_run_results (run_id, task_hash);
-- Imported data (ARCHITECTURE.md §16.4): the digest an exact S3 object
-- (location, version, ETag and size) was imported as. A lookup, like the
-- workers' inventory, not provenance: SourceMirrored records each use.
CREATE TABLE IF NOT EXISTS elrio_imports (
  memo_key TEXT PRIMARY KEY,
  digest   TEXT NOT NULL,
  size     BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS elrio_migrations (name TEXT PRIMARY KEY);
-- Once per database: results recorded before elrio_run_results existed.
WITH m AS (
  INSERT INTO elrio_migrations VALUES ('run_results_backfill') ON CONFLICT DO NOTHING RETURNING name)
INSERT INTO elrio_run_results (run_id, step, task_hash, manifest, from_run, seq)
SELECT run_id, payload->>'step', payload->>'task_hash',
       COALESCE(payload->>'manifest', payload->>'committed'), NULL, seq
FROM elrio_events, m
WHERE kind IN ('outputs_committed', 'commit_deduplicated', 'determinism_violation', 'task_cache_hit')
ON CONFLICT DO NOTHING;

-- The install (ARCHITECTURE.md §5.3): its one-row ID, made in the same
-- transaction as the schema, and its own append-only history of the
-- stores it claimed or took over. After the event schema, whose
-- append-only function it uses.
CREATE TABLE IF NOT EXISTS elrio_install (
  id         TEXT PRIMARY KEY,
  created_ms BIGINT NOT NULL,
  one        BOOLEAN NOT NULL DEFAULT TRUE UNIQUE CHECK (one)
);
CREATE OR REPLACE TRIGGER elrio_install_no_change BEFORE UPDATE OR DELETE ON elrio_install
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_install_no_truncate BEFORE TRUNCATE ON elrio_install
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();
CREATE TABLE IF NOT EXISTS elrio_install_events (
  seq     BIGSERIAL PRIMARY KEY,
  ts_ms   BIGINT NOT NULL,
  payload JSONB NOT NULL
);
CREATE OR REPLACE TRIGGER elrio_install_events_no_change BEFORE UPDATE OR DELETE ON elrio_install_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_install_events_no_truncate BEFORE TRUNCATE ON elrio_install_events
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();

-- The pipeline catalogue (ARCHITECTURE.md §17): its own append-only
-- history, and the current catalogue as a projection written in the same
-- statement as each event.
CREATE TABLE IF NOT EXISTS elrio_catalogue_events (
  seq     BIGSERIAL PRIMARY KEY,
  ts_ms   BIGINT NOT NULL,
  payload JSONB NOT NULL
);
CREATE OR REPLACE TRIGGER elrio_catalogue_events_no_change BEFORE UPDATE OR DELETE ON elrio_catalogue_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_catalogue_events_no_truncate BEFORE TRUNCATE ON elrio_catalogue_events
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();
CREATE TABLE IF NOT EXISTS elrio_catalogue (
  name       TEXT NOT NULL,
  version    TEXT NOT NULL,
  tree       TEXT NOT NULL,
  source     JSONB NOT NULL,
  spec       JSONB NOT NULL,
  is_default BOOLEAN NOT NULL,
  retired    BOOLEAN NOT NULL DEFAULT FALSE,
  added_ms   BIGINT NOT NULL,
  seq        BIGINT NOT NULL,        -- when it was added: the listing's order
  PRIMARY KEY (name, version)
);
-- Every pipeline in the catalogue, with its code (ARCHITECTURE.md §18),
-- written in the same statement as its PipelineAdded event. It may have
-- no versions yet.
CREATE TABLE IF NOT EXISTS elrio_pipelines (
  name     TEXT PRIMARY KEY,
  code     TEXT NOT NULL UNIQUE,
  added_ms BIGINT NOT NULL,
  seq      BIGINT NOT NULL REFERENCES elrio_catalogue_events (seq)
);

-- Projects and run numbers (ARCHITECTURE.md §18): the projects' own
-- append-only history with the current projects as its projection; every
-- number each run was given, written in the same statement as its
-- `RunNumbered` event; and every filing, with its `RunFiled`. After the
-- event and catalogue schemas, which it refers to.
CREATE TABLE IF NOT EXISTS elrio_project_events (
  seq     BIGSERIAL PRIMARY KEY,
  ts_ms   BIGINT NOT NULL,
  payload JSONB NOT NULL
);
CREATE OR REPLACE TRIGGER elrio_project_events_no_change BEFORE UPDATE OR DELETE ON elrio_project_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_project_events_no_truncate BEFORE TRUNCATE ON elrio_project_events
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();
CREATE TABLE IF NOT EXISTS elrio_projects (
  key        TEXT PRIMARY KEY,
  name       TEXT NOT NULL,
  created_ms BIGINT NOT NULL,
  seq        BIGINT NOT NULL REFERENCES elrio_project_events (seq)
);
CREATE TABLE IF NOT EXISTS elrio_run_numbers (
  pipeline TEXT NOT NULL REFERENCES elrio_pipelines (code),
  kind     TEXT NOT NULL CHECK (kind IN ('run', 'draft', 'test')),
  number   BIGINT NOT NULL,
  run_id   TEXT NOT NULL,
  seq      BIGINT NOT NULL REFERENCES elrio_events (seq),
  PRIMARY KEY (pipeline, kind, number)
);
CREATE INDEX IF NOT EXISTS elrio_run_numbers_run ON elrio_run_numbers (run_id, seq);
CREATE TABLE IF NOT EXISTS elrio_project_members (
  project TEXT NOT NULL REFERENCES elrio_projects (key),
  account BIGINT NOT NULL,
  seq     BIGINT NOT NULL REFERENCES elrio_project_events (seq),
  PRIMARY KEY (project, account)
);
CREATE INDEX IF NOT EXISTS elrio_project_members_account ON elrio_project_members (account);
CREATE INDEX IF NOT EXISTS elrio_events_mirrored ON elrio_events ((payload->>'digest'))
  WHERE kind = 'source_mirrored';
CREATE TABLE IF NOT EXISTS elrio_run_filings (
  run_id  TEXT NOT NULL,
  project TEXT REFERENCES elrio_projects (key),
  seq     BIGINT NOT NULL REFERENCES elrio_events (seq)
);
CREATE INDEX IF NOT EXISTS elrio_run_filings_run ON elrio_run_filings (run_id, seq);
CREATE TABLE IF NOT EXISTS elrio_analysis_events (
  seq     BIGSERIAL PRIMARY KEY,
  ts_ms   BIGINT NOT NULL,
  payload JSONB NOT NULL
);
CREATE OR REPLACE TRIGGER elrio_analysis_events_no_change BEFORE UPDATE OR DELETE ON elrio_analysis_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_analysis_events_no_truncate BEFORE TRUNCATE ON elrio_analysis_events
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();
CREATE TABLE IF NOT EXISTS elrio_analyses (
  number     BIGINT PRIMARY KEY CHECK (number >= 1),
  name       TEXT NOT NULL,
  project    TEXT REFERENCES elrio_projects (key),
  created_ms BIGINT NOT NULL,
  seq        BIGINT NOT NULL REFERENCES elrio_analysis_events (seq)
);
ALTER TABLE elrio_run_filings ADD COLUMN IF NOT EXISTS analysis BIGINT REFERENCES elrio_analyses (number);
CREATE OR REPLACE VIEW elrio_run_places AS
  SELECT DISTINCT ON (f.run_id) f.run_id, f.analysis,
         CASE WHEN f.analysis IS NULL THEN f.project ELSE a.project END AS project
  FROM elrio_run_filings f LEFT JOIN elrio_analyses a ON a.number = f.analysis
  ORDER BY f.run_id, f.seq DESC;

-- Live logs and readings (ARCHITECTURE.md §14.3). Working tables: an
-- attempt's rows are deleted once its `AttemptLogged` event is appended.
-- Created with the event schema, because runs on one machine use them too.
CREATE TABLE IF NOT EXISTS elrio_log_pieces (
  attempt      TEXT NOT NULL,
  run_id       TEXT NOT NULL,
  stream       TEXT NOT NULL CHECK (stream IN ('stdout', 'stderr')),
  seq          INTEGER NOT NULL,
  offset_bytes BIGINT NOT NULL,
  ts_ms        BIGINT NOT NULL,
  bytes        BYTEA NOT NULL,
  PRIMARY KEY (attempt, seq)
);
CREATE INDEX IF NOT EXISTS elrio_log_pieces_run ON elrio_log_pieces (run_id);
CREATE TABLE IF NOT EXISTS elrio_readings (
  attempt TEXT NOT NULL,
  run_id  TEXT NOT NULL,
  seq     INTEGER NOT NULL,
  ts_ms   BIGINT NOT NULL,
  reading JSONB NOT NULL,
  -- What the step asked for, so a live view can show use against it.
  cpus      INTEGER NOT NULL,
  memory_mb BIGINT NOT NULL,
  PRIMARY KEY (attempt, seq)
);
CREATE INDEX IF NOT EXISTS elrio_readings_run ON elrio_readings (run_id);

-- The work queue (ARCHITECTURE.md §14.3).
CREATE TABLE IF NOT EXISTS elrio_tasks (
  id               BIGSERIAL PRIMARY KEY,
  queue            TEXT NOT NULL,
  run_id           TEXT NOT NULL,
  attempt          TEXT NOT NULL UNIQUE,
  task_hash        TEXT NOT NULL,
  step             TEXT NOT NULL,
  spec             JSONB NOT NULL,
  state            TEXT NOT NULL CHECK (state IN ('queued', 'claimed', 'done')),
  worker           TEXT,
  lease_expires    TIMESTAMPTZ,
  claims           INTEGER NOT NULL DEFAULT 0,
  cancel_requested BOOLEAN NOT NULL DEFAULT FALSE,
  result           JSONB,
  created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- What a job needs, so workers only claim what fits (ARCHITECTURE.md 14.3).
ALTER TABLE elrio_tasks ADD COLUMN IF NOT EXISTS cpus INTEGER NOT NULL DEFAULT 1;
ALTER TABLE elrio_tasks ADD COLUMN IF NOT EXISTS memory_mb BIGINT NOT NULL DEFAULT 0;
-- What the attempt used (ARCHITECTURE.md 6.4): the latest heartbeat's
-- reading while it runs, then its final usage.
ALTER TABLE elrio_tasks ADD COLUMN IF NOT EXISTS usage JSONB;
-- Where the attempt's logs were saved (ARCHITECTURE.md 5.2), reported by
-- the worker with its result.
ALTER TABLE elrio_tasks ADD COLUMN IF NOT EXISTS logs JSONB;
-- The elrio version that queued the job; a worker takes only its own
-- version's jobs, and '' (queued before versions) by any
-- (docs/design/cloud-commands.md).
ALTER TABLE elrio_tasks ADD COLUMN IF NOT EXISTS version TEXT NOT NULL DEFAULT '';
-- Each time a worker handed the attempt back because its machine was
-- shutting down (ARCHITECTURE.md 14.3), oldest first.
ALTER TABLE elrio_tasks ADD COLUMN IF NOT EXISTS handbacks JSONB NOT NULL DEFAULT '[]'::jsonb;
CREATE INDEX IF NOT EXISTS elrio_tasks_claimable ON elrio_tasks (queue, state, id);
CREATE INDEX IF NOT EXISTS elrio_tasks_run ON elrio_tasks (run_id);
-- Placement (ARCHITECTURE.md 14.3): what each task reads, which workers are
-- alive, and which blobs each worker holds in its local cache.
CREATE TABLE IF NOT EXISTS elrio_task_inputs (
  task_id BIGINT NOT NULL REFERENCES elrio_tasks (id) ON DELETE CASCADE,
  digest  TEXT NOT NULL,
  size    BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS elrio_task_inputs_task ON elrio_task_inputs (task_id);
CREATE TABLE IF NOT EXISTS elrio_workers (
  queue     TEXT NOT NULL,
  worker    TEXT NOT NULL,
  last_seen TIMESTAMPTZ NOT NULL,
  PRIMARY KEY (queue, worker)
);
CREATE TABLE IF NOT EXISTS elrio_worker_blobs (
  queue  TEXT NOT NULL,
  worker TEXT NOT NULL,
  digest TEXT NOT NULL,
  size   BIGINT NOT NULL,
  PRIMARY KEY (queue, worker, digest)
);
CREATE INDEX IF NOT EXISTS elrio_worker_blobs_digest ON elrio_worker_blobs (queue, digest);
-- Imported data (run_id '') serves every run's tasks; a run's own files
-- only that run's (ARCHITECTURE.md 16.8).
ALTER TABLE elrio_worker_blobs ADD COLUMN IF NOT EXISTS run_id TEXT NOT NULL DEFAULT '';
ALTER TABLE elrio_worker_blobs DROP CONSTRAINT IF EXISTS elrio_worker_blobs_pkey;
CREATE UNIQUE INDEX IF NOT EXISTS elrio_worker_blobs_key ON elrio_worker_blobs (queue, worker, digest, run_id);
-- Liveness of running orchestrators (not provenance, so not an event): each
-- refreshes its run's row while it runs. A run whose row has gone stale has
-- lost its orchestrator; its queued jobs are cancelled.
CREATE TABLE IF NOT EXISTS elrio_runs (
  run_id    TEXT PRIMARY KEY,
  host      TEXT NOT NULL,
  last_seen TIMESTAMPTZ NOT NULL
);

-- Agents' requests that a rule had to allow (ARCHITECTURE.md §15.1): an
-- append-only history, folded when read.
CREATE TABLE IF NOT EXISTS elrio_request_events (
  seq     BIGSERIAL PRIMARY KEY,
  ts_ms   BIGINT NOT NULL,
  payload JSONB NOT NULL
);
CREATE OR REPLACE TRIGGER elrio_request_events_no_change BEFORE UPDATE OR DELETE ON elrio_request_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_request_events_no_truncate BEFORE TRUNCATE ON elrio_request_events
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();
-- What a waiting request would do once a person says yes, and its summary,
-- written in the same statement as its Asked event so that it outlasts a
-- restart of elrio serve. Never changed: an answer is an event.
CREATE TABLE IF NOT EXISTS elrio_request_holds (
  request TEXT PRIMARY KEY,
  summary TEXT NOT NULL,
  hold    JSONB NOT NULL
);
CREATE OR REPLACE TRIGGER elrio_request_holds_no_change BEFORE UPDATE OR DELETE ON elrio_request_holds
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_request_holds_no_truncate BEFORE TRUNCATE ON elrio_request_holds
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();

-- Accounts and logins (ARCHITECTURE.md §19). The accounts' history holds
-- numbers and roles only; names, emails and the sign-in service's
-- identifiers live only in `elrio_accounts`, so that a person can be
-- erased without changing an event. Logins are deletable, and stored only
-- as a hash.
CREATE TABLE IF NOT EXISTS elrio_account_events (
  seq     BIGSERIAL PRIMARY KEY,
  ts_ms   BIGINT NOT NULL,
  payload JSONB NOT NULL
);
CREATE OR REPLACE TRIGGER elrio_account_events_no_change BEFORE UPDATE OR DELETE ON elrio_account_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_account_events_no_truncate BEFORE TRUNCATE ON elrio_account_events
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();
CREATE TABLE IF NOT EXISTS elrio_accounts (
  number     BIGINT PRIMARY KEY CHECK (number >= 1),
  role       TEXT NOT NULL CHECK (role IN ('member', 'launch', 'admin')),
  email      TEXT NOT NULL,
  name       TEXT NOT NULL,
  issuer     TEXT,
  subject    TEXT,
  removed_ms BIGINT,
  created_ms BIGINT NOT NULL,
  seq        BIGINT NOT NULL REFERENCES elrio_account_events (seq)
);
CREATE UNIQUE INDEX IF NOT EXISTS elrio_accounts_email ON elrio_accounts (email) WHERE removed_ms IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS elrio_accounts_identity ON elrio_accounts (issuer, subject);
CREATE TABLE IF NOT EXISTS elrio_logins (
  token_hash TEXT PRIMARY KEY,
  account    BIGINT NOT NULL REFERENCES elrio_accounts (number),
  created_ms BIGINT NOT NULL,
  expires_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS elrio_logins_account ON elrio_logins (account);
CREATE TABLE IF NOT EXISTS elrio_agent_keys (
  id         TEXT PRIMARY KEY,
  token_hash TEXT NOT NULL UNIQUE,
  account    BIGINT NOT NULL REFERENCES elrio_accounts (number),
  agent      TEXT NOT NULL,
  created_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS elrio_agent_keys_account ON elrio_agent_keys (account);
-- Keys end after 30 days (decided by Jordan on 2026-12-16); those made
-- before then end 30 days after this upgrade.
ALTER TABLE elrio_agent_keys ADD COLUMN IF NOT EXISTS expires_ms BIGINT;
UPDATE elrio_agent_keys
  SET expires_ms = floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint + 2592000000
  WHERE expires_ms IS NULL;
CREATE TABLE IF NOT EXISTS elrio_key_hand_offs (
  code_hash  TEXT PRIMARY KEY,
  account    BIGINT NOT NULL REFERENCES elrio_accounts (number),
  agent      TEXT NOT NULL,
  challenge  TEXT NOT NULL,
  expires_ms BIGINT NOT NULL
);
-- A person's own command line acts as them, not as an agent (elrio login
-- without --agent).
ALTER TABLE elrio_agent_keys ADD COLUMN IF NOT EXISTS as_person BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE elrio_key_hand_offs ADD COLUMN IF NOT EXISTS as_person BOOLEAN NOT NULL DEFAULT false;

-- The build history (ARCHITECTURE.md §6.7): every build of a container
-- image, append-only, folded when read.
CREATE TABLE IF NOT EXISTS elrio_build_events (
  seq      BIGSERIAL PRIMARY KEY,
  build_id TEXT NOT NULL,
  ts_ms    BIGINT NOT NULL,
  payload  JSONB NOT NULL
);
CREATE INDEX IF NOT EXISTS elrio_build_events_build ON elrio_build_events (build_id, seq);
CREATE OR REPLACE TRIGGER elrio_build_events_no_change BEFORE UPDATE OR DELETE ON elrio_build_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_build_events_no_truncate BEFORE TRUNCATE ON elrio_build_events
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();

-- Launches that wait for their images (ARCHITECTURE.md §6.7):
-- append-only, folded when read.
CREATE TABLE IF NOT EXISTS elrio_launch_events (
  seq     BIGSERIAL PRIMARY KEY,
  run_id  TEXT NOT NULL,
  ts_ms   BIGINT NOT NULL,
  payload JSONB NOT NULL
);
CREATE INDEX IF NOT EXISTS elrio_launch_events_run ON elrio_launch_events (run_id, seq);
CREATE OR REPLACE TRIGGER elrio_launch_events_no_change BEFORE UPDATE OR DELETE ON elrio_launch_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_launch_events_no_truncate BEFORE TRUNCATE ON elrio_launch_events
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();

-- The migrations this database has had (ARCHITECTURE.md §10), append-only.
CREATE TABLE IF NOT EXISTS elrio_schema_changes (
  number        INTEGER PRIMARY KEY,
  name          TEXT NOT NULL,
  breaks_older  BOOLEAN NOT NULL,   -- whether programs without it must stop
  applied_ms    BIGINT NOT NULL,
  elrio_version TEXT NOT NULL       -- the program that applied it
);
CREATE OR REPLACE TRIGGER elrio_schema_changes_no_change BEFORE UPDATE OR DELETE ON elrio_schema_changes
  FOR EACH ROW EXECUTE FUNCTION elrio_events_append_only();
CREATE OR REPLACE TRIGGER elrio_schema_changes_no_truncate BEFORE TRUNCATE ON elrio_schema_changes
  FOR EACH STATEMENT EXECUTE FUNCTION elrio_events_append_only();
