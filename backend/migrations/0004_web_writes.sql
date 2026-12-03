-- Soft delete for posts so a deleted draft can be restored with the same id and
-- so no post_versions row is ever mutated (they are immutable by trigger).
ALTER TABLE posts ADD COLUMN IF NOT EXISTS deleted_at timestamptz;

CREATE INDEX IF NOT EXISTS posts_tenant_live_idx
  ON posts(tenant_id, state, updated_at DESC)
  WHERE deleted_at IS NULL;
