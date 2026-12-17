-- Issue。number はリポジトリ内の連番（#1, #2, ...）。
CREATE TABLE issues (
    id         INTEGER PRIMARY KEY,
    repo_id    INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    number     INTEGER NOT NULL,
    title      TEXT    NOT NULL,
    body       TEXT    NOT NULL DEFAULT '',   -- Markdown
    author     TEXT    NOT NULL,
    state      TEXT    NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'closed')),
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    closed_at  INTEGER,
    UNIQUE (repo_id, number)
);

-- スレッド。トップレベルのコメント1件がスレッドを開始し、返信がぶら下がる（GitLab の discussion 相当）。
-- 現時点では issue にだけ付く。PR 用の列は PR の導入時に追加する。
CREATE TABLE discussions (
    id          INTEGER PRIMARY KEY,
    issue_id    INTEGER REFERENCES issues (id) ON DELETE CASCADE,
    resolved_at INTEGER,                       -- NULL なら未解決
    created_at  INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX discussions_issue ON discussions (issue_id);

-- スレッド内のコメント。最初の1件がスレッドの起点、以降が返信。
-- system = 1 は「クローズした」などの自動記録で、返信や解決の対象にならない。
CREATE TABLE notes (
    id            INTEGER PRIMARY KEY,
    discussion_id INTEGER NOT NULL REFERENCES discussions (id) ON DELETE CASCADE,
    author        TEXT    NOT NULL,
    body          TEXT    NOT NULL,            -- Markdown（system の場合は定型文）
    system        INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    edited_at     INTEGER
);

CREATE INDEX notes_discussion ON notes (discussion_id);
