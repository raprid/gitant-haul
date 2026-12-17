-- エージェントへの依頼は、質問だけになった。依頼のテーブルから、種別、モデルの指定、変更の提案
-- （中身・状態・コミット・push 先）、開いた review の控えをなくす。前に別の種別だった依頼も、
-- 「誰に頼んで、どうなったか」の記録として残る。
CREATE TABLE agent_jobs_new (
    id            INTEGER PRIMARY KEY,
    note_id       INTEGER NOT NULL REFERENCES notes (id) ON DELETE CASCADE,   -- きっかけのコメント
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,   -- 呼ばれたアカウント
    state         TEXT    NOT NULL DEFAULT 'queued'
                  CHECK (state IN ('queued', 'running', 'done', 'error')),
    created_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at    INTEGER,
    finished_at   INTEGER,
    error         TEXT,                                                       -- state が 'error' のときの原因
    reply_note_id INTEGER REFERENCES notes (id) ON DELETE SET NULL,           -- エージェントが付けた返信
    worker_id     INTEGER REFERENCES workers (id) ON DELETE SET NULL,         -- 渡したワーカー
    heartbeat_at  INTEGER,
    token_hash    TEXT,
    UNIQUE (note_id, user_id)
);

INSERT INTO agent_jobs_new (id, note_id, user_id, state, created_at, started_at, finished_at, error, reply_note_id, worker_id, heartbeat_at, token_hash)
SELECT id, note_id, user_id, state, created_at, started_at, finished_at, error, reply_note_id, worker_id, heartbeat_at, token_hash
  FROM agent_jobs;

DROP TABLE agent_jobs;
ALTER TABLE agent_jobs_new RENAME TO agent_jobs;
CREATE INDEX agent_jobs_state ON agent_jobs (state, id);
