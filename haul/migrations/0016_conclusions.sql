-- Issue の結論。スレッドで `@<agent> conclude` と頼むと、そのスレッドの結論が書かれ、
-- それを踏まえた issue 全体の結論がここに1行足される。手で直したときも1行足す。
-- いちばん新しい行が、いまの結論。古い行は履歴として残す。
CREATE TABLE issue_conclusions (
    id            INTEGER PRIMARY KEY,
    issue_id      INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    body          TEXT    NOT NULL,
    -- 書いたアカウントの名前（エージェント、または本人）。
    author        TEXT    NOT NULL,
    -- 'thread'（スレッドの結論から）/ 'edit'（手で直した）/ 'restore'（前の版に戻した）
    source        TEXT    NOT NULL CHECK (source IN ('thread', 'edit', 'restore')),
    -- 'thread' のとき、元になったスレッド。スレッドが消えたら NULL。
    discussion_id INTEGER REFERENCES discussions (id) ON DELETE SET NULL,
    created_at    INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX issue_conclusions_issue ON issue_conclusions (issue_id, id);
