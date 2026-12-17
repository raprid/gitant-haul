-- issue の目的。実装の調査（investigation）か、要件の定義（requirements）か。決めていなければ NULL
-- （この列ができる前の issue と、API から目的を付けずに作った issue）。
ALTER TABLE issues ADD COLUMN purpose TEXT CHECK (purpose IN ('investigation', 'requirements'));
