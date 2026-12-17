-- エージェントへの依頼の種別。
--   ask: 調査。読んで答えるだけで、書き込みはさせない。メンションに何も付けなければこれ。
--   fix: 修正。pull request のスレッドで `@claude fix` と書いたとき。source ブランチに変更を積む。
ALTER TABLE agent_jobs ADD COLUMN kind TEXT NOT NULL DEFAULT 'ask' CHECK (kind IN ('ask', 'fix'));
