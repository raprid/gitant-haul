-- リポジトリを動かすのに要るもの（ツールやパッケージ）を、ワーカーのコンテナに入れるスクリプト。
--
-- setup_script は、利用者が許可したスクリプト。新しいコンテナでは、そのリポジトリの最初の依頼の前に流し直す。
-- setup_proposal は、エージェントが提案して、まだ許可されていないもの（JSON: script, note, agent）。
ALTER TABLE repositories ADD COLUMN setup_script TEXT;
ALTER TABLE repositories ADD COLUMN setup_proposal TEXT;

-- スクリプトの提案（kind = 'propose'）と実行（kind = 'run'）の依頼。
CREATE TABLE setup_jobs (
    id           INTEGER PRIMARY KEY,
    repo_id      INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    kind         TEXT    NOT NULL CHECK (kind IN ('propose', 'run')),
    user_id      INTEGER REFERENCES users (id) ON DELETE SET NULL,    -- 提案を書くアカウント
    script       TEXT,                                                -- 実行するスクリプト（run のとき）
    state        TEXT    NOT NULL DEFAULT 'queued'
                 CHECK (state IN ('queued', 'running', 'done', 'error')),
    error        TEXT,
    exit_code    INTEGER,
    output       TEXT,                                                -- 実行したときの出力の末尾
    worker_id    INTEGER REFERENCES workers (id) ON DELETE SET NULL,
    heartbeat_at INTEGER,
    token_hash   TEXT,
    created_at   INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at   INTEGER,
    finished_at  INTEGER
);
CREATE INDEX setup_jobs_repo ON setup_jobs (repo_id, id);
CREATE INDEX setup_jobs_state ON setup_jobs (state, id);
