-- Sealed configuration snapshots (features/lifecycle.md, Drift; threat-model A6): the files in
-- `node_config` and `config_drift` resolve the vault's secrets (Wi-Fi PSKs, PPPoE/DDNS/WireGuard
-- keys and raw-section secrets), so their bytes are sealed with the master key under an
-- associated data name that binds the table, node and package. Rows from older schemas keep
-- their text as `alg = 'plain'` until the vault opens, which seals them with the master key.
CREATE TABLE node_config_new (
    node_id INTEGER NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    package TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    alg TEXT NOT NULL,
    value BLOB NOT NULL,
    revision_id INTEGER NOT NULL REFERENCES revisions (id),
    confirmed_at INTEGER NOT NULL,
    PRIMARY KEY (node_id, package)
) STRICT;
INSERT INTO node_config_new (node_id, package, sha256, alg, value, revision_id, confirmed_at)
SELECT node_id, package, sha256, 'plain', CAST(text AS BLOB), revision_id, confirmed_at
FROM node_config;
DROP TABLE node_config;
ALTER TABLE node_config_new RENAME TO node_config;

CREATE TABLE config_drift_new (
    node_id INTEGER NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    package TEXT NOT NULL,
    sha256 TEXT,
    alg TEXT,
    value BLOB,
    detected_at INTEGER NOT NULL,
    changed_at INTEGER NOT NULL,
    acknowledged_at INTEGER,
    acknowledged_by TEXT,
    PRIMARY KEY (node_id, package)
) STRICT;
INSERT INTO config_drift_new
    (node_id, package, sha256, alg, value, detected_at, changed_at, acknowledged_at,
     acknowledged_by)
SELECT node_id, package, sha256,
       CASE WHEN text IS NULL THEN NULL ELSE 'plain' END,
       CASE WHEN text IS NULL THEN NULL ELSE CAST(text AS BLOB) END,
       detected_at, changed_at, acknowledged_at, acknowledged_by
FROM config_drift;
DROP TABLE config_drift;
ALTER TABLE config_drift_new RENAME TO config_drift;
