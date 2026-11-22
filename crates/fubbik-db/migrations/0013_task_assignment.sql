-- Orchestrator: which agent profile a task is meant for, which run currently
-- owns it, and the path globs it touches (for overlap detection).
ALTER TABLE plan_task
    ADD COLUMN agent_profile text,
    ADD COLUMN assigned_run_id text REFERENCES agent_run(id) ON DELETE SET NULL,
    ADD COLUMN paths text[] NOT NULL DEFAULT '{}';

CREATE INDEX plan_task_assigned_run_idx ON plan_task (assigned_run_id)
    WHERE assigned_run_id IS NOT NULL;
