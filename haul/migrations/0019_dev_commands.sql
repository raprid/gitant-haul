-- issue から review を作る依頼の名前を、`pr create` / `pr fix` / `pr exec` から `dev …` に変えた。
UPDATE agent_jobs SET kind = 'dev create' WHERE kind = 'pr create';
UPDATE agent_jobs SET kind = 'dev fix' WHERE kind = 'pr fix';
UPDATE agent_jobs SET kind = 'dev exec' WHERE kind = 'pr exec';
