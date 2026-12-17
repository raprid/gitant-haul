-- ワーカー（gitant-worker）を、サーバーに登録して使う。ワーカーは DB を開かず、HTTP で仕事を取りに来る。
--
-- トークンは、ハッシュだけを持つ。status は、ワーカーが報告した CLI（Claude Code・Codex・GitHub CLI）の
-- 状態の JSON。
CREATE TABLE workers (
    id           INTEGER PRIMARY KEY,
    name         TEXT    NOT NULL UNIQUE,
    token_hash   TEXT    NOT NULL UNIQUE,
    is_default   INTEGER NOT NULL DEFAULT 0,
    version      TEXT,
    hostname     TEXT,
    os           TEXT,
    jobs_limit   INTEGER NOT NULL DEFAULT 1,
    status       TEXT,
    started_at   INTEGER,                       -- 最後に起動を知らせてきた時刻
    last_seen_at INTEGER,                       -- 最後に何か言ってきた時刻
    created_at   INTEGER NOT NULL DEFAULT (unixepoch())
);
-- 既定のワーカーは、1つだけ。
CREATE UNIQUE INDEX workers_default ON workers (is_default) WHERE is_default = 1;

-- リポジトリとグループの依頼を任せるワーカー。空なら、上のグループ、既定のワーカーの順に引き継ぐ。
ALTER TABLE repositories ADD COLUMN worker_id INTEGER REFERENCES workers (id) ON DELETE RESTRICT;
ALTER TABLE groups ADD COLUMN worker_id INTEGER REFERENCES workers (id) ON DELETE RESTRICT;

-- 依頼を渡したワーカー、最後の生存報告、その依頼の間だけ使えるトークン（のハッシュ）。
ALTER TABLE agent_jobs ADD COLUMN worker_id INTEGER REFERENCES workers (id) ON DELETE SET NULL;
ALTER TABLE agent_jobs ADD COLUMN heartbeat_at INTEGER;
ALTER TABLE agent_jobs ADD COLUMN token_hash TEXT;
-- 提案（fix）の中身を持つコミット。サーバーの `refs/gitant/jobs/<id>` に push されている。
ALTER TABLE agent_jobs ADD COLUMN proposal_commit TEXT;
-- この依頼が push してよい ref（提案の ref、承認する review のブランチ、実装で切る新しいブランチ）。
ALTER TABLE agent_jobs ADD COLUMN push_ref TEXT;

ALTER TABLE summary_jobs ADD COLUMN worker_id INTEGER REFERENCES workers (id) ON DELETE SET NULL;
ALTER TABLE summary_jobs ADD COLUMN heartbeat_at INTEGER;
ALTER TABLE summary_jobs ADD COLUMN token_hash TEXT;
