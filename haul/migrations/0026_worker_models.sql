-- ワーカーごとの、エージェントの既定のモデル（系統の名前: sonnet、luna など）。行が無ければ、
-- そのエージェントの元々の既定（Claude は opus、Codex は sol）。
CREATE TABLE worker_models (
    worker_id INTEGER NOT NULL REFERENCES workers (id) ON DELETE CASCADE,
    agent     TEXT    NOT NULL,
    family    TEXT    NOT NULL,
    PRIMARY KEY (worker_id, agent)
);
