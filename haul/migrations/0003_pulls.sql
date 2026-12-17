-- Pull request。number はリポジトリ内の連番（!1, !2, ...）で、issue とは別の系列。
-- 同じリポジトリ内のブランチ間のみ（fork は無い）。
CREATE TABLE pulls (
    id            INTEGER PRIMARY KEY,
    repo_id       INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    number        INTEGER NOT NULL,
    title         TEXT    NOT NULL,
    body          TEXT    NOT NULL DEFAULT '',
    author        TEXT    NOT NULL,
    source_branch TEXT    NOT NULL,
    target_branch TEXT    NOT NULL,
    state         TEXT    NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'merged', 'closed')),
    -- open の間は差分をブランチから毎回求める。マージ／クローズ時にその時点の範囲を記録し、
    -- 以後ブランチが進んだり消えたりしても同じ内容を表示できるようにする。
    base_sha      TEXT,
    head_sha      TEXT,
    merge_sha     TEXT,                        -- マージで target に載ったコミット
    created_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    closed_at     INTEGER,
    UNIQUE (repo_id, number)
);

-- スレッドを PR にも付けられるようにする。issue_id と pull_id のどちらか一方が入る。
ALTER TABLE discussions ADD COLUMN pull_id INTEGER REFERENCES pulls (id) ON DELETE CASCADE;

-- diff の行に付けたスレッドの位置。行に付かないスレッドでは全部 NULL。
ALTER TABLE discussions ADD COLUMN path TEXT;
ALTER TABLE discussions ADD COLUMN side TEXT CHECK (side IN ('old', 'new'));   -- 変更前／変更後どちらの行番号か
ALTER TABLE discussions ADD COLUMN line INTEGER;
-- コメント時点の対象行と直前数行（各行の先頭は ' ' '+' '-'）。
-- 後からコードが変わっても、何に対するコメントだったかを表示できる。
ALTER TABLE discussions ADD COLUMN context TEXT;

CREATE INDEX discussions_pull ON discussions (pull_id);
