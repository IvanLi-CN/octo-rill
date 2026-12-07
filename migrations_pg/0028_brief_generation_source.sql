-- The daily brief engine writes the real snapshot window, the release
-- memberships and one shared generation source. Two schema facts still
-- contradict that contract, and both are corrected forward-only here.

-- 1. `briefs.generation_source` had no CHECK, so the literals the read paths
--    used were unenforceable and a typo silently disabled the retry lane. The
--    vocabulary now lives in `src/briefs.rs::generation_source`. The constraint
--    is added NOT VALID so an imported row carrying an unknown value neither
--    aborts the migration nor blocks a repair batch from rewriting it with a
--    known source (`postgres_deterministic` is kept because the retired
--    placeholder executor still has rows in production).
ALTER TABLE public.briefs
    DROP CONSTRAINT IF EXISTS briefs_generation_source_check;
ALTER TABLE public.briefs
    ADD CONSTRAINT briefs_generation_source_check CHECK (
        generation_source IN (
            'legacy',
            'scheduled',
            'manual',
            'history_recompute',
            'history_recompute_failed',
            'content_refresh',
            'content_refresh_failed',
            'postgres_deterministic'
        )
    ) NOT VALID;

-- 2. `idx_briefs_user_date_unique` was added so the placeholder executor's
--    `ON CONFLICT (user_id, date)` could work at all; the window-snapshot
--    rebuild had replaced that arbiter with a window index. The daily brief is
--    one row per user and key date, refreshed in place, so the date arbiter is
--    the contract and the window arbiter is not: changing a brief time zone must
--    rewrite the same key date, never add a second row for it. Keeping both left
--    two contradicting uniqueness contracts in the same table.
DROP INDEX IF EXISTS public.idx_briefs_user_window_unique;
