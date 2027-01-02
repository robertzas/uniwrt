-- Retention and query indexes for the audit log and logs (features/security.md,
-- features/observability.md; D-171): audit pages and prune walk by time and user, and a node's
-- newest log is found by its id without scanning the timeline.
CREATE INDEX audit_at ON audit (at, id);
CREATE INDEX audit_user_at ON audit (user_id, at);
CREATE INDEX logs_node_id ON logs (node, id);
