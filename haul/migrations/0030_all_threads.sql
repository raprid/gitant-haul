-- issue の質問に、その issue のほかのスレッドも全部渡すか。コメントの入力欄のチェックボックスで決める
-- （前は、質問文の先頭に all-threads と書いて頼んだ）。
ALTER TABLE agent_jobs ADD COLUMN all_threads INTEGER NOT NULL DEFAULT 0;
