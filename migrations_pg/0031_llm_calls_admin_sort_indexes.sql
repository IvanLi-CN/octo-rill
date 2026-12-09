-- Admin LLM-call list: restore the sort indexes the SQLite schema had.
--
-- `llm_calls.created_at` stayed `text` when the PostgreSQL schema was created
-- from the SQLite baseline. The admin list orders by instant, so the text must
-- be canonical UTC RFC3339 before a plain btree index can provide that order.
-- New writes already use `Utc::now().to_rfc3339()` (`+00:00`); this migration
-- only normalizes legacy rows that used SQLite's `CURRENT_TIMESTAMP` shape or
-- a non-UTC offset. The cast is pinned to UTC so a naive legacy value is not
-- reinterpreted in the server session timezone.
--
-- Forward-only and idempotent: the UPDATE only touches rows that do not match
-- the canonical shape, and every index uses IF NOT EXISTS. The pre-check fails
-- closed with a clear message instead of leaving unorderable rows behind.

SET LOCAL TimeZone = 'UTC';

DO $$
DECLARE
    invalid_count bigint;
BEGIN
    SELECT count(*) INTO invalid_count
    FROM public.llm_calls
    WHERE NOT pg_input_is_valid(created_at, 'timestamptz');
    IF invalid_count > 0 THEN
        RAISE EXCEPTION
            'llm_calls.created_at has % value(s) that are not timestamptz text; fix them before applying 0031',
            invalid_count;
    END IF;
END $$;

UPDATE public.llm_calls
SET created_at = pg_catalog.to_char(
        created_at::timestamptz AT TIME ZONE 'UTC',
        'YYYY-MM-DD"T"HH24:MI:SS.US'
    ) || '+00:00'
WHERE created_at !~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,9})?[+]00:00$';

DO $$
DECLARE
    noncanonical_count bigint;
BEGIN
    SELECT count(*) INTO noncanonical_count
    FROM public.llm_calls
    WHERE created_at !~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,9})?[+]00:00$';
    IF noncanonical_count > 0 THEN
        RAISE EXCEPTION
            'llm_calls.created_at normalization left % non-canonical value(s)',
            noncanonical_count;
    END IF;
END $$;

COMMENT ON COLUMN public.llm_calls.created_at IS
    'Canonical UTC RFC3339 text (+00:00). Lexicographic order equals instant order; see migrations_pg/0031.';

-- `created_desc` sort: the list's ORDER BY created_at DESC, id DESC.
CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_created_at_id
    ON public.llm_calls (created_at DESC, id DESC);

-- `status_grouped` sort: running, then queued, then terminal, newest first.
CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_admin_sort
    ON public.llm_calls (
        (CASE status WHEN 'running' THEN 0 WHEN 'queued' THEN 1 ELSE 2 END),
        created_at DESC,
        id DESC
    );

-- Filtered list/count paths. The leading equality column narrows the scan and
-- the remaining columns keep the sort index-ordered.
CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_status_created_at_id
    ON public.llm_calls (status, created_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_source_created_at_id
    ON public.llm_calls (source, created_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_requested_by_created_at_id
    ON public.llm_calls (requested_by, created_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_parent_task_id_created_at_id
    ON public.llm_calls (parent_task_id, created_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_source_admin_sort
    ON public.llm_calls (
        source,
        (CASE status WHEN 'running' THEN 0 WHEN 'queued' THEN 1 ELSE 2 END),
        created_at DESC,
        id DESC
    );

CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_requested_by_admin_sort
    ON public.llm_calls (
        requested_by,
        (CASE status WHEN 'running' THEN 0 WHEN 'queued' THEN 1 ELSE 2 END),
        created_at DESC,
        id DESC
    );
