-- Mirror the SQLite release sort index (migrations/0049) in PostgreSQL.
-- Public release reads filter one repo and order by the effective release
-- timestamp; without this index PostgreSQL seq-scans repo_releases.
CREATE INDEX IF NOT EXISTS idx_repo_releases_repo_sort_ts
  ON public.repo_releases (
    repo_id,
    (COALESCE(published_at, created_at, updated_at)),
    release_id
  );
