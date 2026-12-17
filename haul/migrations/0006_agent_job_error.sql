-- 失敗したジョブの状態名を 'failed' から 'error' に変える。原因は従来どおり error 列に入れる。
-- CHECK 制約は後から書き換えられないので、テーブルを作り直して中身を移す。
CREATE TABLE agent_jobs_new (
    id            INTEGER PRIMARY KEY,
    note_id       INTEGER NOT NULL REFERENCES notes (id) ON DELETE CASCADE,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    state         TEXT    NOT NULL DEFAULT 'queued'
                  CHECK (state IN ('queued', 'running', 'done', 'error')),
    created_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at    INTEGER,
    finished_at   INTEGER,
    error         TEXT,                                               -- state が 'error' のときの原因
    reply_note_id INTEGER REFERENCES notes (id) ON DELETE SET NULL,
    UNIQUE (note_id, user_id)
);

INSERT INTO agent_jobs_new (id, note_id, user_id, state, created_at, started_at, finished_at, error, reply_note_id)
SELECT id, note_id, user_id, CASE state WHEN 'failed' THEN 'error' ELSE state END,
       created_at, started_at, finished_at, error, reply_note_id
  FROM agent_jobs;

DROP TABLE agent_jobs;
ALTER TABLE agent_jobs_new RENAME TO agent_jobs;
CREATE INDEX agent_jobs_state ON agent_jobs (state, id);
