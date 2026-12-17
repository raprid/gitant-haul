-- 投稿者として使えるアカウント。gitant を使う本人（設定ファイルの nickname / user_name）は
-- ここには入らない。AI エージェントなど、本人以外の書き手を区別するためのもの。
-- 認証は無い（gitant はこの PC の中だけで動く）。
CREATE TABLE users (
    id           INTEGER PRIMARY KEY,
    name         TEXT    NOT NULL UNIQUE,        -- 識別子（小文字の英数字と - _）
    display_name TEXT    NOT NULL,               -- 画面に出す名前
    kind         TEXT    NOT NULL DEFAULT 'ai' CHECK (kind IN ('ai', 'human')),
    created_at   INTEGER NOT NULL DEFAULT (unixepoch())
);
