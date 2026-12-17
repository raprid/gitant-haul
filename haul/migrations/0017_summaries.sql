-- 結論（`@<agent> conclude`）をやめて、issue の summary にする。
-- Summarize ボタンを押すと、エージェントが issue の全スレッドを読んで summary を書く。
-- 手でも直せる。変わるたびに1行足し、いちばん新しい行がいまの summary。古い行は履歴。
CREATE TABLE issue_summaries (
    id         INTEGER PRIMARY KEY,
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    body       TEXT    NOT NULL,
    -- 書いたアカウントの名前（エージェント、または本人）。
    author     TEXT    NOT NULL,
    -- 'agent'（エージェントが書いた）/ 'edit'（手で直した）/ 'restore'（前の版に戻した）
    source     TEXT    NOT NULL CHECK (source IN ('agent', 'edit', 'restore')),
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

-- これまでの結論と履歴は、summary の版として引き継ぐ。
INSERT INTO issue_summaries (id, issue_id, body, author, source, created_at)
SELECT id, issue_id, body, author, CASE source WHEN 'thread' THEN 'agent' ELSE source END, created_at
  FROM issue_conclusions;

DROP TABLE issue_conclusions;
CREATE INDEX issue_summaries_issue ON issue_summaries (issue_id, id);

-- 結論の依頼は無くなった。残っている記録は、ふつうの依頼として扱う。
UPDATE agent_jobs SET kind = 'ask' WHERE kind = 'conclude';

-- summary を書く依頼。スレッドのコメントからではなく、issue のボタンから積まれる。
CREATE TABLE summary_jobs (
    id          INTEGER PRIMARY KEY,
    issue_id    INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    user_id     INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,   -- 書くアカウント
    state       TEXT    NOT NULL DEFAULT 'queued'
                CHECK (state IN ('queued', 'running', 'done', 'error')),
    error       TEXT,                                                       -- state が 'error' のときの原因
    created_at  INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at  INTEGER,
    finished_at INTEGER
);
CREATE INDEX summary_jobs_issue ON summary_jobs (issue_id, id);
CREATE INDEX summary_jobs_state ON summary_jobs (state, id);
