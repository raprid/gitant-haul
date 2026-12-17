-- スコープごとのスレッド。スコープ1つにつき1つまで。
--
-- scope_name が入っていれば、その名前のスコープについてのスレッド（質問やまとめを書く）。
-- スコープの画面の、変更の下に出す。計画の相談のスレッドと同じく scope = 1 で、Conversation には出さない。
ALTER TABLE discussions ADD COLUMN scope_name TEXT;

CREATE UNIQUE INDEX discussions_scope_thread ON discussions (pull_id, scope_name) WHERE scope_name IS NOT NULL;
