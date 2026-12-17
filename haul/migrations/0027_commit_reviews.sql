-- review のコミットごとの、レビューの進み具合。載っていないコミットは未レビュー。
-- コミットは SHA で覚えるので、rebase などで作り直されたコミットは、未レビューから始まる。
CREATE TABLE commit_reviews (
    pull_id    INTEGER NOT NULL REFERENCES pulls (id) ON DELETE CASCADE,
    sha        TEXT    NOT NULL,
    state      TEXT    NOT NULL CHECK (state IN ('reviewing', 'reviewed')),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (pull_id, sha)
);

-- あるコミットについてのスレッド（コミット 1 つにつき 1 つ）。そのコミットの画面に出す。
ALTER TABLE discussions ADD COLUMN commit_sha TEXT;
CREATE UNIQUE INDEX discussions_commit_thread ON discussions (pull_id, commit_sha) WHERE commit_sha IS NOT NULL;

-- スコープ（review の変更を、計画に沿って分けて読む仕組み）をやめる。コミットごとの進み具合が、その代わり。
-- スレッドとコメントは消さない: スコープについてのスレッドも、分け方の相談のスレッドも、行に付けた
-- コメントも、ふつうのスレッドとして Conversation に残る。
DROP INDEX discussions_scope_thread;
ALTER TABLE discussions DROP COLUMN scope_name;
ALTER TABLE discussions DROP COLUMN scope;
DROP TABLE scope_reviews;
DROP TABLE scope_plans;
ALTER TABLE agent_jobs DROP COLUMN then_build;
