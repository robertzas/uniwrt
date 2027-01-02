-- Covering index for the logs histogram (features/observability.md, Logs; D-149):
-- an unfiltered histogram counts a range by severity from the index alone.
CREATE INDEX logs_time_severity ON logs (time, severity);
