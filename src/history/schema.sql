CREATE TABLE history_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    collected_since_ms INTEGER NOT NULL
);
CREATE TABLE history_gap (
    date TEXT PRIMARY KEY NOT NULL
);
CREATE TABLE recovery_episode (
    id TEXT PRIMARY KEY NOT NULL,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    elapsed_ms INTEGER CHECK (elapsed_ms >= 0),
    origin TEXT NOT NULL CHECK (origin IN ('observed_transition', 'initial_fault')),
    state TEXT NOT NULL CHECK (state IN (
        'recovering', 'attention_required', 'recovered_with_guard',
        'recovered_observed', 'recovered_with_user_action', 'observation_ended'
    )),
    CHECK ((finished_at_ms IS NULL) = (state IN ('recovering', 'attention_required'))),
    CHECK (elapsed_ms IS NULL OR state IN (
        'recovered_with_guard', 'recovered_observed', 'recovered_with_user_action'
    ))
);
CREATE TABLE recovery_step (
    episode_id TEXT NOT NULL REFERENCES recovery_episode(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK (seq > 0),
    happened_at_ms INTEGER NOT NULL,
    kind TEXT NOT NULL,
    result TEXT NOT NULL,
    PRIMARY KEY (episode_id, seq)
);
CREATE INDEX recovery_episode_date ON recovery_episode(started_at_ms DESC, id DESC);
PRAGMA user_version = 1;
