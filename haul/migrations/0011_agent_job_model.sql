-- 依頼で指定されたモデル（`@claude fable …` の `fable`）。指定が無ければ NULL で、
-- そのエージェントの既定のモデルを使う。
ALTER TABLE agent_jobs ADD COLUMN model TEXT;
