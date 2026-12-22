-- 仅保留未关闭实例，删除后也不能复用旧代次。
CREATE TABLE leases (
    epoch INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL REFERENCES runs(id),
    question TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL DEFAULT 'starting' CHECK(state IN ('starting','running','stopping','unknown'))
) STRICT;
PRAGMA user_version=2;
