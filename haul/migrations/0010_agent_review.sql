-- 依頼の種別に review を足す。
--
--   review: review（pull request）の変更を読んで、指摘を挙げる。指摘は1件ずつ新しいスレッドになる
--
-- CHECK 制約は後から書き換えられないので、テーブルを作り直して中身を移す。
CREATE TABLE agent_jobs_new (
    id            INTEGER PRIMARY KEY,
    note_id       INTEGER NOT NULL REFERENCES notes (id) ON DELETE CASCADE,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind          TEXT    NOT NULL DEFAULT 'ask'
                  CHECK (kind IN ('ask', 'fix', 'approve', 'reject', 'review')),
    state         TEXT    NOT NULL DEFAULT 'queued'
                  CHECK (state IN ('queued', 'running', 'done', 'error')),
    created_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at    INTEGER,
    finished_at   INTEGER,
    error         TEXT,
    reply_note_id INTEGER REFERENCES notes (id) ON DELETE SET NULL,
    changes       TEXT,
    proposal      TEXT CHECK (proposal IN ('pending', 'approved', 'rejected')),
    UNIQUE (note_id, user_id)
);

INSERT INTO agent_jobs_new (id, note_id, user_id, kind, state, created_at, started_at, finished_at, error, reply_note_id, changes, proposal)
SELECT id, note_id, user_id, kind, state, created_at, started_at, finished_at, error, reply_note_id, changes, proposal
  FROM agent_jobs;

DROP TABLE agent_jobs;
ALTER TABLE agent_jobs_new RENAME TO agent_jobs;
CREATE INDEX agent_jobs_state ON agent_jobs (state, id);
