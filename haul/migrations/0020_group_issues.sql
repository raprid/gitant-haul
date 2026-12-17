-- gitant:foreign_keys=off
-- Issue をグループにも立てられるようにする。issue の持ち主は、リポジトリ（repo_id）かグループ（group_id）の
-- どちらか一方。番号は、持ち主ごとに 1 から振る。
--
-- repo_id の NOT NULL を外すには表を作り直すしかない。外部キーを切った状態で流すこと（上の印を見て、
-- 流す側が切る）。切らずに DROP すると、スレッドなど issue にぶら下がるものが一緒に消える。
CREATE TABLE issues_new (
    id         INTEGER PRIMARY KEY,
    repo_id    INTEGER REFERENCES repositories (id) ON DELETE CASCADE,
    group_id   INTEGER REFERENCES groups (id) ON DELETE CASCADE,
    number     INTEGER NOT NULL,
    title      TEXT    NOT NULL,
    body       TEXT    NOT NULL DEFAULT '',   -- Markdown
    author     TEXT    NOT NULL,
    state      TEXT    NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'closed')),
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    closed_at  INTEGER,
    -- リポジトリの issue に対応するブランチ。グループの issue では使わない（issue_targets に持つ）。
    branch     TEXT,
    CHECK ((repo_id IS NULL) <> (group_id IS NULL)),
    UNIQUE (repo_id, number),
    UNIQUE (group_id, number)
);
INSERT INTO issues_new (id, repo_id, number, title, body, author, state, created_at, updated_at, closed_at, branch)
SELECT id, repo_id, number, title, body, author, state, created_at, updated_at, closed_at, branch FROM issues;
DROP TABLE issues;
ALTER TABLE issues_new RENAME TO issues;

-- グループの issue が対象にするリポジトリ（グループの配下のもの）と、そこで見るブランチ。
-- 行が無いリポジトリは対象外。branch が NULL なら、そのリポジトリの既定ブランチ。
CREATE TABLE issue_targets (
    issue_id INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    repo_id  INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    branch   TEXT,
    PRIMARY KEY (issue_id, repo_id)
);
CREATE INDEX issue_targets_repo ON issue_targets (repo_id);
