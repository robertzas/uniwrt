-- Active alert snapshots order by started_at, id while only active rows are needed; the partial
-- index answers the newest-first scan directly instead of filtering all alert history.
CREATE INDEX alerts_active_started ON alerts (started_at, id) WHERE resolved_at IS NULL;

-- Event age pruning selects rows whose last repeat went past the window (a folded old event can
-- stay fresh), not just an id prefix; the index finds them by last_at.
CREATE INDEX events_last_at ON events (last_at, id);
