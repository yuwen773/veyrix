CREATE TABLE IF NOT EXISTS traffic_clock (
    slot INTEGER PRIMARY KEY CHECK (slot = 1),
    minute INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS traffic_coverage (
    minute INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('application', 'interface')),
    PRIMARY KEY (minute, kind)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS traffic_counters (
    minute INTEGER NOT NULL,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    upload INTEGER NOT NULL CHECK (upload >= 0),
    download INTEGER NOT NULL CHECK (download >= 0),
    physical BOOLEAN NOT NULL,
    PRIMARY KEY (minute, kind, target),
    FOREIGN KEY (minute, kind) REFERENCES traffic_coverage ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS traffic_rule_window ON traffic_counters (kind, target, minute);
CREATE TABLE IF NOT EXISTS traffic_rules (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL CHECK (kind IN ('application', 'interface', 'physical_total')),
    target TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('upload', 'download', 'total')),
    threshold INTEGER NOT NULL CHECK (threshold > 0),
    latched BOOLEAN NOT NULL DEFAULT 0,
    evaluated_through INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS traffic_alerts (
    rule_id INTEGER NOT NULL REFERENCES traffic_rules ON DELETE CASCADE,
    minute INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    PRIMARY KEY (rule_id, minute)
) WITHOUT ROWID;
