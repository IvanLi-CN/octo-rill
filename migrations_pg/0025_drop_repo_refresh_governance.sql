-- Retire the repo refresh governance ledger and its budget setting.
--
-- ADR 0026 moved repository freshness onto the account-level sync and its
-- per-repository `repo_release_sync_state` ledger. The derived read model in
-- `postgres_repo_governance` never touches these tables, and no writer remains:
-- `repo_refresh_governance_*` only holds rows frozen at the PostgreSQL cutover.
-- They are legacy evidence, not live facts, so they are dropped rather than
-- kept as read-only shells.
--
-- `repo_refresh_system_budget_per_window` selected repositories per closed
-- governance cycle. The scheduler has no such consumer, so the column is
-- dropped instead of lingering as an editable setting with no effect.
--
-- Forward-only: dropping the tables discards the imported rows. A fresh
-- deployment reaches the same schema because the tables were created by
-- `0015_application_tables.sql` and this migration drops them.
DROP TABLE IF EXISTS public.repo_refresh_governance_snapshots CASCADE;
DROP TABLE IF EXISTS public.repo_refresh_governance_cycles CASCADE;
DROP TABLE IF EXISTS public.repo_refresh_governance_cycle_members CASCADE;
DROP TABLE IF EXISTS public.repo_refresh_governance_retention_state CASCADE;

ALTER TABLE public.admin_runtime_settings
    DROP COLUMN IF EXISTS repo_refresh_system_budget_per_window;
