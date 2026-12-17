-- 行コメントが複数行を指すときの、範囲の最初の行。
--
-- NULL なら 1 行だけを指す（これまでどおり line がその行）。範囲の最後の行は side / line で、
-- スレッドはその行の下に出る。範囲のときの context は、選ばれた行そのもの（直前の行は含めない）。
ALTER TABLE discussions ADD COLUMN start_side TEXT;
ALTER TABLE discussions ADD COLUMN start_line INTEGER;
