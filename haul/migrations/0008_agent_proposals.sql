-- 依頼の種別に approve / reject を足し、fix の結果を「提案」として記録できるようにする。
--
--   approve: そのスレッドで提案された変更を、コミットして push する
--   reject:  そのスレッドで提案された変更を、取り消す
--
-- fix のジョブは、変更をコミットせずに作業ツリーへ残す。そのジョブが加えた変更（差分）を
-- changes に、扱いを proposal に持つ。
--   pending: 承認待ち / approved: コミットされた / rejected: 取り消された
-- CHECK 制約は後から書き換えられないので、テーブルを作り直して中身を移す。
CREATE TABLE agent_jobs_new (
    id            INTEGER PRIMARY KEY,
    note_id       INTEGER NOT NULL REFERENCES notes (id) ON DELETE CASCADE,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind          TEXT    NOT NULL DEFAULT 'ask'
                  CHECK (kind IN ('ask', 'fix', 'approve', 'reject')),
    state         TEXT    NOT NULL DEFAULT 'queued'
                  CHECK (state IN ('queued', 'running', 'done', 'error')),
    created_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at    INTEGER,
    finished_at   INTEGER,
    error         TEXT,
    reply_note_id INTEGER REFERENCES notes (id) ON DELETE SET NULL,
    changes       TEXT,                                   -- fix が加えた変更（unified diff）
    proposal      TEXT CHECK (proposal IN ('pending', 'approved', 'rejected')),
    UNIQUE (note_id, user_id)
);

INSERT INTO agent_jobs_new (id, note_id, user_id, kind, state, created_at, started_at, finished_at, error, reply_note_id)
SELECT id, note_id, user_id, kind, state, created_at, started_at, finished_at, error, reply_note_id
  FROM agent_jobs;

DROP TABLE agent_jobs;
ALTER TABLE agent_jobs_new RENAME TO agent_jobs;
CREATE INDEX agent_jobs_state ON agent_jobs (state, id);
