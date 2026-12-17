-- 取り込み元（GitHub など）の URL。空なら取り込み元は無い。
-- ここから fetch して、ブランチとタグを追従させる。
ALTER TABLE repositories ADD COLUMN upstream_url TEXT NOT NULL DEFAULT '';
