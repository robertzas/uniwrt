-- DNS query statistics at scale (features/network.md, Query statistics; D-133): client and
-- address filters walk a client's timeline from the client index, doctor counts read one client's
-- hours, substring domain filters use a trigram full-text index, and the top domains are served
-- from hourly rollups written with each batch instead of grouping the whole raw day.
CREATE INDEX dns_queries_client_at ON dns_queries (mac, at, id);
CREATE INDEX dns_queries_address_at ON dns_queries (client, at, id) WHERE mac IS NULL;
CREATE INDEX dns_hours_client_hour ON dns_hours (client, hour);

CREATE VIRTUAL TABLE dns_queries_fts USING fts5 (
    domain,
    content = '',
    contentless_delete = 1,
    tokenize = 'trigram'
);
CREATE TRIGGER dns_queries_fts_insert AFTER INSERT ON dns_queries BEGIN
    INSERT INTO dns_queries_fts (rowid, domain) VALUES (new.id, new.domain);
END;
CREATE TRIGGER dns_queries_fts_delete AFTER DELETE ON dns_queries BEGIN
    DELETE FROM dns_queries_fts WHERE rowid = old.id;
END;
INSERT INTO dns_queries_fts (rowid, domain) SELECT id, domain FROM dns_queries;

-- Hourly domain counts by outcome: updated with each batch of raw queries, pruned with them.
-- The pre-migration raw day is rolled up once here so the statistics stay continuous.
CREATE TABLE dns_domains (
    hour INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    domain TEXT NOT NULL,
    queries INTEGER NOT NULL,
    PRIMARY KEY (hour, outcome, domain)
) STRICT, WITHOUT ROWID;
CREATE INDEX dns_domains_by_outcome ON dns_domains (outcome, hour, domain);
INSERT INTO dns_domains (hour, outcome, domain, queries)
    SELECT (at / 3600000) * 3600000, outcome, domain, COUNT(*)
    FROM dns_queries GROUP BY 1, 2, 3;
