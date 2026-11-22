-- Opt-in binding of a feature (knowledge overlay) to one (space, git branch).
-- `feature_space` is many-to-many scoping, so the binding is its own pair of
-- nullable columns: both set = branch overlay, both null = ordinary feature.
-- Deleting the space clears the space reference (the branch name stays, so the
-- feature simply stops matching any request).
ALTER TABLE feature
    ADD COLUMN branch text,
    ADD COLUMN bound_space_id text REFERENCES space (id) ON DELETE SET NULL;

-- One open (inactive/active) overlay per user, space and branch.
CREATE UNIQUE INDEX feature_branch_binding_idx
    ON feature (user_id, bound_space_id, branch)
    WHERE branch IS NOT NULL AND status IN ('inactive', 'active');

-- Write counter for overlay deltas: bumped on every branch-overlay write so
-- `expectedVersion` can detect concurrent overlay edits.
ALTER TABLE chunk_feature_delta ADD COLUMN version integer NOT NULL DEFAULT 1;
