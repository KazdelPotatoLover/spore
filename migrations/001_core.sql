CREATE TABLE runs (
    id TEXT PRIMARY KEY NOT NULL,
    deadline_ms INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'running',
    budget INTEGER NOT NULL CHECK (budget>=0),
    reserved INTEGER NOT NULL DEFAULT 0 CHECK (reserved>=0),
    spent INTEGER NOT NULL DEFAULT 0 CHECK (spent>=0),
    CHECK (reserved<=budget-spent)
) STRICT;

CREATE TABLE tasks (
    run_id TEXT NOT NULL REFERENCES runs(id),
    id TEXT NOT NULL,
    parent_id TEXT,
    state TEXT NOT NULL DEFAULT 'ready',
    revision INTEGER NOT NULL DEFAULT 0,
    progress TEXT NOT NULL DEFAULT '' CHECK (length(CAST(progress AS BLOB))<=65536),
    PRIMARY KEY (run_id,id),
    FOREIGN KEY (run_id,parent_id) REFERENCES tasks(run_id,id),
    CHECK (id<>parent_id)
) STRICT;

CREATE TABLE operations (
    run_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    business_key TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'prepared' CHECK (state IN ('prepared','dispatched','unknown','confirmed','rejected')),
    reserved INTEGER NOT NULL CHECK (reserved>=0),
    receipt TEXT,
    PRIMARY KEY (run_id,kind,business_key),
    UNIQUE (run_id,kind,receipt),
    FOREIGN KEY (run_id,task_id) REFERENCES tasks(run_id,id)
) STRICT;
CREATE INDEX pending ON operations(run_id,state);
PRAGMA user_version=1;
