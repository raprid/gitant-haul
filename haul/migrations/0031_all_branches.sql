-- issue の質問で、その issue のブランチだけでなく、ほかのブランチも読ませるか。コメントの入力欄の
-- チェックボックスで決める。
ALTER TABLE agent_jobs ADD COLUMN all_branches INTEGER NOT NULL DEFAULT 0;
