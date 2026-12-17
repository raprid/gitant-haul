-- スコープ: review の変更を、独立して読める範囲に分けたもの。
--
-- 分け方（計画）は、Scope タブのスレッドでエージェントと相談して決める。決まった計画から、
-- 作業場所の review 用の作業ツリーに、スコープ1つにつきコミット1つのブランチを作る。

-- Scope タブのスレッド（計画の相談）。Conversation には出さない。
ALTER TABLE discussions ADD COLUMN scope INTEGER NOT NULL DEFAULT 0;

-- review ごとの、いまの計画。作業場所は消えることがあるので、計画はここに持ち、コミット列は
-- いつでも作り直せるようにする。
CREATE TABLE scope_plans (
    pull_id    INTEGER PRIMARY KEY REFERENCES pulls (id) ON DELETE CASCADE,
    plan       TEXT    NOT NULL,               -- JSON（スコープの名前、説明、依存、含む変更）
    updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    built_head TEXT,                           -- コミット列を作ったときの source の先端。まだなら NULL
    built_at   INTEGER
);

-- 依頼の種別に scope（分割の計画）を足す。種別が増えるたびに作り直さずに済むよう、種別の
-- CHECK 制約は外す（アプリ側の `agents::Kind` で決まる）。
CREATE TABLE agent_jobs_new (
    id            INTEGER PRIMARY KEY,
    note_id       INTEGER NOT NULL REFERENCES notes (id) ON DELETE CASCADE,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind          TEXT    NOT NULL DEFAULT 'ask',
    state         TEXT    NOT NULL DEFAULT 'queued'
                  CHECK (state IN ('queued', 'running', 'done', 'error')),
    created_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at    INTEGER,
    finished_at   INTEGER,
    error         TEXT,
    reply_note_id INTEGER REFERENCES notes (id) ON DELETE SET NULL,
    changes       TEXT,
    proposal      TEXT CHECK (proposal IN ('pending', 'approved', 'rejected')),
    model         TEXT,
    UNIQUE (note_id, user_id)
);

INSERT INTO agent_jobs_new (id, note_id, user_id, kind, state, created_at, started_at, finished_at, error, reply_note_id, changes, proposal, model)
SELECT id, note_id, user_id, kind, state, created_at, started_at, finished_at, error, reply_note_id, changes, proposal, model
  FROM agent_jobs;

DROP TABLE agent_jobs;
ALTER TABLE agent_jobs_new RENAME TO agent_jobs;
CREATE INDEX agent_jobs_state ON agent_jobs (state, id);
