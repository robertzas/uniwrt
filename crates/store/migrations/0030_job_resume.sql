-- What a running job needs to go on after the controller restarts (ARCHITECTURE.md, Job runner;
-- D-166): a JSON model::job::JobResume, cleared when the job ends.
ALTER TABLE jobs ADD COLUMN resume TEXT;
