-- 内置助手接口类型新增 `openai_responses`（V2-U73）。
--
-- SQLite 不能直接修改已有列的 CHECK 约束，按官方推荐的「新建表 → 搬数据 → 删旧表 → 改名 → 重建索引」
-- 在事务里原地放宽 kind 约束；保留既有全部数据、id、外键（key_identity_id REFERENCES identities(id)
-- ON DELETE SET NULL）和两张索引。
CREATE TABLE ai_endpoints_new (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    uid             TEXT    NOT NULL,
    name            TEXT    NOT NULL,
    kind            TEXT    NOT NULL CHECK (kind IN ('openai_chat', 'openai_responses', 'anthropic')),
    base_url        TEXT    NOT NULL,
    key_identity_id INTEGER REFERENCES identities(id) ON DELETE SET NULL,
    default_model   TEXT,
    models          TEXT    NOT NULL DEFAULT '[]',
    overrides       TEXT    NOT NULL DEFAULT '{}',
    openai_options  TEXT    NOT NULL DEFAULT '{}',
    preset_id       TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

INSERT INTO ai_endpoints_new (
    id, uid, name, kind, base_url, key_identity_id, default_model,
    models, overrides, openai_options, preset_id, created_at, updated_at
)
SELECT
    id, uid, name, kind, base_url, key_identity_id, default_model,
    models, overrides, openai_options, preset_id, created_at, updated_at
FROM ai_endpoints;

-- 把旧表的自增计数带过去：只按现存最大 id 算的话，删掉过的接口编号会被新接口复用。
-- 旧表从没插过行时 sqlite_sequence 里没有它，这两句什么都不做。
INSERT INTO sqlite_sequence (name, seq)
SELECT 'ai_endpoints_new', seq FROM sqlite_sequence
WHERE name = 'ai_endpoints'
  AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'ai_endpoints_new');
UPDATE sqlite_sequence
SET seq = MAX(seq, (SELECT seq FROM sqlite_sequence WHERE name = 'ai_endpoints'))
WHERE name = 'ai_endpoints_new'
  AND EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'ai_endpoints');

DROP TABLE ai_endpoints;
ALTER TABLE ai_endpoints_new RENAME TO ai_endpoints;

CREATE UNIQUE INDEX idx_ai_endpoints_uid ON ai_endpoints(uid);
CREATE INDEX idx_ai_endpoints_key_identity ON ai_endpoints(key_identity_id);
