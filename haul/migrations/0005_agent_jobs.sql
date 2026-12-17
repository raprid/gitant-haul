-- エージェントへの依頼。コメントで `@claude` のように呼ばれると、ここに1行積まれる。
-- ワーカーが queued のものを取り出して処理し、結果を埋める。
CREATE TABLE agent_jobs (
    id            INTEGER PRIMARY KEY,
    note_id       INTEGER NOT NULL REFERENCES notes (id) ON DELETE CASCADE,   -- きっかけのコメント
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,   -- 呼ばれたアカウント
    state         TEXT    NOT NULL DEFAULT 'queued'
                  CHECK (state IN ('queued', 'running', 'done', 'failed')),
    created_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at    INTEGER,
    finished_at   INTEGER,
    error         TEXT,                                                       -- 失敗した理由
    reply_note_id INTEGER REFERENCES notes (id) ON DELETE SET NULL,           -- エージェントが付けた返信
    -- 同じコメントで同じアカウントを二重に呼ばない。
    UNIQUE (note_id, user_id)
);

CREATE INDEX agent_jobs_state ON agent_jobs (state, id);
