-- スコープごとの、レビューの進み具合。人が手で付ける。
--
-- 行が無ければ「未レビュー」。スコープは名前で結び付ける（スコープのスレッドと同じ）ので、
-- コミット列を作り直しても残る。計画でスコープの名前を変えると、引き継がれない。
CREATE TABLE scope_reviews (
    pull_id    INTEGER NOT NULL REFERENCES pulls (id) ON DELETE CASCADE,
    scope_name TEXT    NOT NULL,
    state      TEXT    NOT NULL CHECK (state IN ('reviewing', 'reviewed')),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (pull_id, scope_name)
);

-- 作ってあるスコープの名前（読む順、JSON の配列）。進み具合を数えるのに、作業場所の
-- リポジトリを読みに行かずに済むようにする。まだ作っていなければ NULL。
ALTER TABLE scope_plans ADD COLUMN built_scopes TEXT;
