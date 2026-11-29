-- v2：拆分独立 git_folders 表，消除原 git_projects 中的 folder 混表占位。

CREATE TABLE IF NOT EXISTS git_folders (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    sort_order    INTEGER NOT NULL DEFAULT 0,
    data_json     TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

INSERT OR IGNORE INTO git_folders (id, name, sort_order, data_json, updated_at_ms)
SELECT
    substr(id, 8),
    name,
    rowid,
    data_json,
    updated_at_ms
FROM git_projects
WHERE id LIKE 'folder:%';

DELETE FROM git_projects WHERE id LIKE 'folder:%';

UPDATE git_projects
SET id = substr(id, 9)
WHERE id LIKE 'project:%'
  AND NOT EXISTS (
      SELECT 1 FROM git_projects AS p2 WHERE p2.id = substr(git_projects.id, 9)
  );
