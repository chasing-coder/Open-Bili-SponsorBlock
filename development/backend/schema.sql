BEGIN IMMEDIATE;

CREATE TABLE IF NOT EXISTS segments (
    uuid TEXT PRIMARY KEY NOT NULL,
    video_id TEXT NOT NULL COLLATE BINARY,
    cid TEXT NOT NULL,
    start_time REAL NOT NULL,
    end_time REAL NOT NULL,
    video_duration REAL NOT NULL,
    original_category TEXT NOT NULL,
    category TEXT NOT NULL,
    action_type TEXT NOT NULL,
    user_key TEXT,
    votes INTEGER NOT NULL DEFAULT 0,
    views INTEGER NOT NULL DEFAULT 0 CHECK (views >= 0),
    locked INTEGER NOT NULL DEFAULT 0 CHECK (locked IN (0, 1)),
    hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
    shadow_hidden INTEGER NOT NULL DEFAULT 0 CHECK (shadow_hidden IN (0, 1)),
    CHECK (start_time >= 0 AND end_time <= video_duration AND video_duration > 0),
    CHECK (CASE action_type
        WHEN 'skip' THEN start_time < end_time
        WHEN 'mute' THEN start_time < end_time
        WHEN 'full' THEN start_time = 0 AND end_time = 0
        WHEN 'poi' THEN start_time = end_time
        ELSE 0
    END)
) STRICT;

CREATE INDEX IF NOT EXISTS segments_by_video_part
ON segments (video_id, cid, start_time, end_time, action_type, original_category);

CREATE INDEX IF NOT EXISTS segments_by_cid ON segments (cid);

CREATE INDEX IF NOT EXISTS visible_segments_by_user
ON segments (user_key)
WHERE hidden = 0 AND shadow_hidden = 0 AND votes > -2;

CREATE TABLE IF NOT EXISTS segment_votes (
    segment_uuid TEXT NOT NULL REFERENCES segments (uuid),
    user_key TEXT NOT NULL,
    value INTEGER NOT NULL CHECK (value IN (-1, 1)),
    PRIMARY KEY (segment_uuid, user_key)
) WITHOUT ROWID, STRICT;

CREATE TABLE IF NOT EXISTS category_votes (
    segment_uuid TEXT NOT NULL REFERENCES segments (uuid),
    user_key TEXT NOT NULL,
    category TEXT NOT NULL,
    PRIMARY KEY (segment_uuid, user_key)
) WITHOUT ROWID, STRICT;

CREATE INDEX IF NOT EXISTS category_votes_by_segment
ON category_votes (segment_uuid, category);

CREATE TABLE IF NOT EXISTS ai_analyses (
    video_id TEXT NOT NULL,
    cid TEXT NOT NULL,
    input_kind TEXT NOT NULL CHECK (input_kind IN ('subtitle', 'asr')),
    analyzed_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (video_id, cid)
) WITHOUT ROWID, STRICT;

CREATE INDEX IF NOT EXISTS ai_analyses_by_cid ON ai_analyses (cid);

CREATE TABLE IF NOT EXISTS ai_segments (
    uuid TEXT PRIMARY KEY NOT NULL,
    video_id TEXT NOT NULL,
    cid TEXT NOT NULL,
    start_time REAL NOT NULL,
    end_time REAL NOT NULL,
    video_duration REAL NOT NULL,
    category TEXT NOT NULL DEFAULT 'sponsor',
    votes INTEGER NOT NULL DEFAULT 0,
    views INTEGER NOT NULL DEFAULT 0 CHECK (views >= 0),
    FOREIGN KEY (video_id, cid) REFERENCES ai_analyses (video_id, cid),
    CHECK (start_time >= 0 AND start_time < end_time AND end_time <= video_duration)
) STRICT;

CREATE INDEX IF NOT EXISTS ai_segments_by_video_part
ON ai_segments (video_id, cid, start_time, end_time);

CREATE INDEX IF NOT EXISTS ai_segments_by_cid ON ai_segments (cid);

CREATE TABLE IF NOT EXISTS ai_category_baselines (
    segment_uuid TEXT PRIMARY KEY NOT NULL REFERENCES ai_segments (uuid) ON DELETE CASCADE,
    category TEXT NOT NULL
) WITHOUT ROWID, STRICT;

CREATE TABLE IF NOT EXISTS ai_segment_votes (
    segment_uuid TEXT NOT NULL REFERENCES ai_segments (uuid) ON DELETE CASCADE,
    user_key TEXT NOT NULL,
    value INTEGER NOT NULL CHECK (value = 1),
    PRIMARY KEY (segment_uuid, user_key)
) WITHOUT ROWID, STRICT;

CREATE TABLE IF NOT EXISTS ai_category_votes (
    segment_uuid TEXT NOT NULL REFERENCES ai_segments (uuid) ON DELETE CASCADE,
    user_key TEXT NOT NULL,
    category TEXT NOT NULL,
    PRIMARY KEY (segment_uuid, user_key)
) WITHOUT ROWID, STRICT;

CREATE INDEX IF NOT EXISTS ai_category_votes_by_segment
ON ai_category_votes (segment_uuid, category);

CREATE TABLE IF NOT EXISTS policy_templates (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    active_version INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS policy_versions (
    template_id INTEGER NOT NULL REFERENCES policy_templates (id),
    version INTEGER NOT NULL,
    script TEXT NOT NULL,
    PRIMARY KEY (template_id, version)
) WITHOUT ROWID, STRICT;

INSERT INTO policy_templates (id, name, active_version) VALUES (1, 'default', 1)
ON CONFLICT (id) DO NOTHING;
INSERT INTO policy_versions (template_id, version, script) VALUES (1, 1,
    'return {{ priority = 1000, parallel = 2, pending = 2, daily_jobs = 8, weight = 1, review = false, hide_percent = 0 }}')
ON CONFLICT (template_id, version) DO NOTHING;

CREATE TABLE IF NOT EXISTS users (
    id INTEGER PRIMARY KEY,
    display_name TEXT NOT NULL,
    policy_id INTEGER NOT NULL DEFAULT 1 REFERENCES policy_templates (id),
    blocked INTEGER NOT NULL DEFAULT 0 CHECK (blocked IN (0, 1))
) STRICT;

CREATE INDEX IF NOT EXISTS users_by_policy ON users (policy_id);

WITH candidate_names (name) AS (
    SELECT 'anonymous' UNION ALL SELECT 'anonymous-' || id FROM policy_templates
)
INSERT INTO policy_templates (id, name, active_version)
SELECT 0, (
    SELECT candidate.name FROM candidate_names candidate
    WHERE NOT EXISTS (SELECT 1 FROM policy_templates WHERE name = candidate.name)
    ORDER BY candidate.name LIMIT 1
), 1
WHERE NOT EXISTS (SELECT 1 FROM users WHERE id = 0)
ON CONFLICT (id) DO NOTHING;

INSERT INTO policy_versions (template_id, version, script)
SELECT 0, 1, 'return {{ priority = 1000, parallel = 1, pending = 0, daily_jobs = 0, review = true }}'
WHERE NOT EXISTS (SELECT 1 FROM users WHERE id = 0)
ON CONFLICT (template_id, version) DO NOTHING;

INSERT INTO users (id, display_name, policy_id)
SELECT 0, '匿名与社区', 0
WHERE NOT EXISTS (SELECT 1 FROM users WHERE id = 0);

CREATE TABLE IF NOT EXISTS queue_hidden_users (
    user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE
) STRICT;

CREATE TABLE IF NOT EXISTS oauth_identities (
    provider TEXT NOT NULL CHECK (provider IN ('github', 'google')),
    subject TEXT NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users (id),
    PRIMARY KEY (provider, subject)
) WITHOUT ROWID, STRICT;

CREATE TABLE IF NOT EXISTS web_sessions (
    digest TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users (id),
    expires_at INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS web_sessions_expiry ON web_sessions (expires_at);

CREATE TABLE IF NOT EXISTS oauth_attempts (
    digest TEXT PRIMARY KEY NOT NULL,
    browser_digest TEXT NOT NULL,
    provider TEXT NOT NULL,
    verifier TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS oauth_attempts_expiry ON oauth_attempts (expires_at);

CREATE TABLE IF NOT EXISTS credentials (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users (id),
    label TEXT NOT NULL,
    token_digest TEXT NOT NULL UNIQUE,
    allow_ai INTEGER NOT NULL DEFAULT 1 CHECK (allow_ai IN (0, 1)),
    allow_write INTEGER NOT NULL DEFAULT 1 CHECK (allow_write IN (0, 1)),
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    rotated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    revoked_at INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS credentials_by_user ON credentials (user_id, id);

INSERT INTO credentials (id, user_id, label, token_digest, allow_ai, allow_write)
VALUES (0, 0, '匿名投稿', 'system:anonymous', 0, 1)
ON CONFLICT (id) DO NOTHING;

CREATE TABLE IF NOT EXISTS credential_segments (
    segment_uuid TEXT PRIMARY KEY NOT NULL REFERENCES segments (uuid) ON DELETE CASCADE,
    credential_id INTEGER NOT NULL REFERENCES credentials (id),
    review_state TEXT NOT NULL DEFAULT 'published' CHECK (review_state IN ('published', 'pending', 'approved', 'rejected')),
    verified INTEGER NOT NULL DEFAULT 0 CHECK (verified IN (0, 1))
) STRICT;

CREATE INDEX IF NOT EXISTS credential_segments_by_credential
ON credential_segments (credential_id, verified, review_state);

CREATE TABLE IF NOT EXISTS ai_user_rejections (
    user_id INTEGER NOT NULL REFERENCES users (id),
    segment_uuid TEXT NOT NULL REFERENCES ai_segments (uuid) ON DELETE CASCADE,
    PRIMARY KEY (user_id, segment_uuid)
) WITHOUT ROWID, STRICT;

CREATE INDEX IF NOT EXISTS ai_user_rejections_by_segment ON ai_user_rejections (segment_uuid);

CREATE TABLE IF NOT EXISTS credential_events (
    id INTEGER PRIMARY KEY,
    credential_id INTEGER NOT NULL REFERENCES credentials (id),
    kind TEXT NOT NULL,
    target_uuid TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

CREATE INDEX IF NOT EXISTS credential_events_by_credential ON credential_events (credential_id, id);

CREATE TABLE IF NOT EXISTS user_flags (
    user_id INTEGER NOT NULL REFERENCES users (id),
    flag TEXT NOT NULL,
    expires_at INTEGER,
    PRIMARY KEY (user_id, flag)
) WITHOUT ROWID, STRICT;

CREATE TABLE IF NOT EXISTS ai_usage (
    user_id INTEGER NOT NULL REFERENCES users (id),
    day INTEGER NOT NULL,
    jobs INTEGER NOT NULL CHECK (jobs >= 0),
    PRIMARY KEY (user_id, day)
) WITHOUT ROWID, STRICT;

CREATE TABLE IF NOT EXISTS public_revision (id INTEGER PRIMARY KEY CHECK (id = 1), revision INTEGER NOT NULL) STRICT;
INSERT INTO public_revision (id, revision) VALUES (1, 0) ON CONFLICT (id) DO NOTHING;

CREATE TABLE IF NOT EXISTS admin_sessions (
    digest TEXT PRIMARY KEY NOT NULL,
    operator TEXT NOT NULL,
    key_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS admin_sessions_expiry ON admin_sessions (expires_at);

CREATE TABLE IF NOT EXISTS admin_totp_used (
    key_id TEXT PRIMARY KEY NOT NULL,
    counter INTEGER NOT NULL
) WITHOUT ROWID, STRICT;

CREATE TABLE IF NOT EXISTS admin_login_attempts (
    scope TEXT PRIMARY KEY NOT NULL,
    expires_at INTEGER NOT NULL,
    attempts INTEGER NOT NULL
) WITHOUT ROWID, STRICT;

CREATE INDEX IF NOT EXISTS admin_login_attempts_expiry ON admin_login_attempts (expires_at);

CREATE TABLE IF NOT EXISTS admin_audit (
    id INTEGER PRIMARY KEY,
    operator TEXT NOT NULL,
    channel TEXT NOT NULL CHECK (channel IN ('web', 'cli')),
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    detail TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

CREATE INDEX IF NOT EXISTS credential_segments_pending
ON credential_segments (segment_uuid) WHERE review_state = 'pending';

CREATE INDEX IF NOT EXISTS credential_segments_unpublished
ON credential_segments (segment_uuid) WHERE review_state IN ('pending', 'rejected');

CREATE TABLE IF NOT EXISTS legacy_segment_attribution (
    segment_uuid TEXT PRIMARY KEY NOT NULL REFERENCES segments (uuid) ON DELETE CASCADE,
    original_user_key TEXT
) WITHOUT ROWID, STRICT;

CREATE TABLE IF NOT EXISTS schema_migrations (
    name TEXT PRIMARY KEY NOT NULL
) WITHOUT ROWID, STRICT;

-- Rows from older imports and anonymous clients did not have a credential link.
INSERT INTO legacy_segment_attribution (segment_uuid, original_user_key)
SELECT s.uuid, s.user_key FROM segments s
WHERE NOT EXISTS (SELECT 1 FROM schema_migrations WHERE name = 'legacy-owner-0')
  AND NOT EXISTS (SELECT 1 FROM credential_segments c WHERE c.segment_uuid = s.uuid)
  AND s.uuid NOT IN (SELECT target FROM admin_audit WHERE action = 'create_segment');

INSERT INTO credential_segments (segment_uuid, credential_id)
SELECT segment_uuid, 0 FROM legacy_segment_attribution
WHERE NOT EXISTS (SELECT 1 FROM schema_migrations WHERE name = 'legacy-owner-0');

UPDATE segments SET user_key = 'account:0'
WHERE NOT EXISTS (SELECT 1 FROM schema_migrations WHERE name = 'legacy-owner-0')
  AND uuid IN (SELECT segment_uuid FROM legacy_segment_attribution);

INSERT INTO schema_migrations VALUES ('legacy-owner-0') ON CONFLICT (name) DO NOTHING;

COMMIT;
