-- Machines of several sizes, each of which takes only steps that fit it
-- (ARCHITECTURE.md §14.3).
ALTER TABLE elrio_workers
  -- What a worker that takes only what fits has for steps; NULL for one that
  -- takes any step, as all did before this.
  ADD COLUMN cpus INT,
  ADD COLUMN memory_mb BIGINT,
  -- The pool needs its place for a larger machine: it takes no more steps,
  -- and leaves once it has finished those it has.
  ADD COLUMN make_room BOOLEAN NOT NULL DEFAULT FALSE;
