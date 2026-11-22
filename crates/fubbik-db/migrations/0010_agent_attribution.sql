-- Which agent made a chunk write. `agent_label` is a free-text identity the
-- client sends in `X-Fubbik-Agent` (works outside a board); `agent_run_id` is
-- the coordination run from `X-Fubbik-Run`. Both are nullable and carry no FK:
-- runs are plan-scoped and may be deleted, the attribution should survive.
ALTER TABLE chunk_version
    ADD COLUMN agent_label text,
    ADD COLUMN agent_run_id text;

CREATE INDEX chunk_version_agent_label_idx ON chunk_version (agent_label)
    WHERE agent_label IS NOT NULL;
