CREATE TABLE IF NOT EXISTS training_feedback (
    id INTEGER PRIMARY KEY,
    event_key TEXT NOT NULL UNIQUE,
    video_id TEXT NOT NULL,
    cid TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('downvote', 'override')),
    status TEXT NOT NULL CHECK (status IN ('applied', 'quarantined')),
    occurred_at INTEGER NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload))
) STRICT;

CREATE INDEX IF NOT EXISTS training_feedback_by_part ON training_feedback (video_id, cid, id);
CREATE INDEX IF NOT EXISTS training_feedback_by_cid ON training_feedback (cid, id);
