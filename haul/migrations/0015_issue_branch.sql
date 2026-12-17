-- Issue に対応するブランチ。エージェントへの質問は、このブランチの作業ツリーで調べる。
-- NULL ならリポジトリの既定ブランチ。取り込み元のブランチは `origin/<名前>`。
ALTER TABLE issues ADD COLUMN branch TEXT;
