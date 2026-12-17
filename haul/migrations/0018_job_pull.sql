-- `pr exec` の依頼が開いた review。同じ PR プロンプトから、開いている review をもう1つ作らないために覚えておく。
ALTER TABLE agent_jobs ADD COLUMN pull_id INTEGER REFERENCES pulls (id) ON DELETE SET NULL;
