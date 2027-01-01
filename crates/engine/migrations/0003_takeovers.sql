-- Another orchestrator can carry on a run whose own one went silent
-- (ARCHITECTURE.md §14.8). Runs from before this keep NULL here: nobody takes
-- them over, and nothing below holds for them.
ALTER TABLE elrio_runs
  -- Who is in charge: raised by one each time the run is taken over.
  ADD COLUMN token BIGINT,
  -- The queue its steps go to, and the elrio that must run it.
  ADD COLUMN queue TEXT,
  ADD COLUMN engine_version TEXT,
  -- How many seconds it may be silent before it is lost, if that is longer
  -- than for any run. 0 when nobody may take it over.
  ADD COLUMN held_for_s BIGINT NOT NULL DEFAULT 0,
  -- What a takeover needs and the history does not hold, such as its plan.
  -- JSON, not JSONB, so that it reads back exactly as written.
  ADD COLUMN launch JSON,
  ADD COLUMN ended_at TIMESTAMPTZ;
UPDATE elrio_runs r SET ended_at = now() WHERE EXISTS (
  SELECT 1 FROM elrio_events e WHERE e.run_id = r.run_id AND e.kind IN ('run_finished', 'run_lost'));

-- Who was in charge when an entry was written; NULL for what people do to a
-- run, and for entries from before this.
ALTER TABLE elrio_events ADD COLUMN token BIGINT;

-- Refuses (TBREP) unless `tok` is the number of whoever is in charge of
-- `run`. It locks the run's row, so that nobody takes the run over between
-- this and the end of the write that asked. No number is no claim to check.
CREATE FUNCTION elrio_in_charge(run TEXT, tok BIGINT) RETURNS BOOLEAN LANGUAGE plpgsql AS $$
BEGIN
  IF tok IS NOT NULL THEN
    PERFORM 1 FROM elrio_runs WHERE run_id = run AND token = tok FOR SHARE;
    IF NOT FOUND THEN
      RAISE EXCEPTION 'another orchestrator is in charge of run %', run USING ERRCODE = 'TBREP';
    END IF;
  END IF;
  RETURN TRUE;
END
$$;

-- The same for every history entry, whatever program writes it. What an
-- orchestrator writes must carry its number while the run goes on. The
-- entry that ends a run also closes its row.
CREATE FUNCTION elrio_events_in_charge() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  r RECORD;
BEGIN
  IF NEW.kind IN ('run_finished', 'run_lost') THEN
    SELECT token, ended_at INTO r FROM elrio_runs WHERE run_id = NEW.run_id FOR NO KEY UPDATE;
  ELSE
    SELECT token, ended_at INTO r FROM elrio_runs WHERE run_id = NEW.run_id FOR SHARE;
  END IF;
  IF NOT FOUND THEN
    RETURN NEW;
  END IF;
  IF r.token IS NOT NULL AND (
       NEW.token <> r.token
       OR (NEW.token IS NULL AND r.ended_at IS NULL AND NEW.kind NOT IN
           ('run_titled', 'run_filed', 'run_signed_off', 'run_stop_asked'))) THEN
    RAISE EXCEPTION 'another orchestrator is in charge of run %', NEW.run_id USING ERRCODE = 'TBREP';
  END IF;
  IF NEW.kind IN ('run_finished', 'run_lost') THEN
    UPDATE elrio_runs SET ended_at = COALESCE(ended_at, now()), launch = NULL WHERE run_id = NEW.run_id;
  END IF;
  RETURN NEW;
END
$$;
CREATE TRIGGER elrio_events_in_charge BEFORE INSERT ON elrio_events
  FOR EACH ROW EXECUTE FUNCTION elrio_events_in_charge();
