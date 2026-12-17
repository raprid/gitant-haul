-- スコープの中の指摘への修正を承認したあと、計画の作り直しを自動で頼む。
--
-- then_build が 1 の scope の依頼は、新しい計画が届いたら、そのままスコープのコミット列も作り直す
-- （人が頼んだ scope の依頼は 0 で、これまでどおり「Rebuild the scopes」を押すまで作り直さない）。
ALTER TABLE agent_jobs ADD COLUMN then_build INTEGER NOT NULL DEFAULT 0;
