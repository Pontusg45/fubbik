-- A plan may span several projects: it can reference a workspace (a group of
-- spaces), and each task may say which space (project) it touches. Both are
-- optional; deleting the workspace/space just clears the reference.
ALTER TABLE plan
    ADD COLUMN workspace_id text REFERENCES workspace (id) ON DELETE SET NULL;
ALTER TABLE plan_task
    ADD COLUMN space_id text REFERENCES space (id) ON DELETE SET NULL;

CREATE INDEX plan_workspace_id_idx ON plan (workspace_id) WHERE workspace_id IS NOT NULL;
CREATE INDEX plan_task_space_id_idx ON plan_task (space_id) WHERE space_id IS NOT NULL;
