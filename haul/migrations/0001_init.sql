-- グループ。parent_id が NULL ならトップレベル、それ以外はサブグループ（階層は無制限）。
CREATE TABLE groups (
    id          INTEGER PRIMARY KEY,
    parent_id   INTEGER REFERENCES groups (id) ON DELETE RESTRICT,
    slug        TEXT    NOT NULL,              -- URL の1セグメント
    full_path   TEXT    NOT NULL UNIQUE,       -- 例: acme/tools
    name        TEXT    NOT NULL,              -- 表示名
    description TEXT    NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX groups_parent ON groups (parent_id);

-- リポジトリ。必ずいずれかのグループに属し、
-- 実体は <data_dir>/repos/<full_path>.git の bare リポジトリ。
-- グループとリポジトリは同じパス空間を共有する（重複チェックはアプリ側で行う）。
CREATE TABLE repositories (
    id             INTEGER PRIMARY KEY,
    group_id       INTEGER NOT NULL REFERENCES groups (id) ON DELETE RESTRICT,
    slug           TEXT    NOT NULL,
    full_path      TEXT    NOT NULL UNIQUE,    -- 例: acme/tools/cli
    description    TEXT    NOT NULL DEFAULT '',
    default_branch TEXT    NOT NULL DEFAULT 'main',
    created_at     INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX repositories_group ON repositories (group_id);
