-- Model sessions. A session fixes the model for one continuous model
-- interaction: the content worker's attempt and the on-demand translation task
-- both run their whole completion sequence inside one session, so every
-- `llm_calls` row written there carries the session id and therefore the same
-- model.
--
-- A session row is only created once a slot was granted, which is why there is
-- no waiting status here: work waiting for a slot stays on its own row
-- (`job_tasks` or `content_work_items`) in `awaiting_session`.
--
-- The running-row count per model is the concurrency source of truth. Because
-- the count lives in the database and a grant takes a per-model advisory lock,
-- the limit does not multiply with the number of runtime instances.
CREATE TABLE IF NOT EXISTS public.llm_sessions (
    id TEXT PRIMARY KEY,
    model TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('running', 'succeeded', 'failed', 'cancelled')),
    task_id TEXT,
    work_item_id TEXT,
    attempt_no BIGINT,
    created_at TIMESTAMPTZ NOT NULL,
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL
);

-- Limit counting groups by model, and the claim gate asks whether any model
-- still has a free slot.
CREATE INDEX IF NOT EXISTS idx_llm_sessions_pg_model_status
    ON public.llm_sessions(model, status);
-- The stale sweep filters on status and created_at; nothing reads work_item_id.
CREATE INDEX IF NOT EXISTS idx_llm_sessions_pg_running_created_at
    ON public.llm_sessions(created_at) WHERE status = 'running';

-- Calls stay readable without a session: the column is nullable because every
-- row written before sessions existed has none, and callers outside the two
-- session paths keep writing null.
ALTER TABLE public.llm_calls ADD COLUMN IF NOT EXISTS session_id TEXT;
CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_session_id
    ON public.llm_calls(session_id);

-- `content_work_items.status` must accept the waiting state the worker writes;
-- the constraint comes from 0006 under PostgreSQL's generated name, so match it
-- by definition instead of assuming the name.
DO $$
DECLARE
    stale record;
BEGIN
    FOR stale IN
        SELECT con.conname
        FROM pg_catalog.pg_constraint con
        WHERE con.conrelid = to_regclass('public.content_work_items')
          AND con.contype = 'c'
          AND pg_catalog.pg_get_constraintdef(con.oid) LIKE '%''blocked_config''%'
    LOOP
        EXECUTE pg_catalog.format(
            'ALTER TABLE public.content_work_items DROP CONSTRAINT %I',
            stale.conname
        );
    END LOOP;
END
$$;

ALTER TABLE public.content_work_items
    ADD CONSTRAINT content_work_items_status_check
        CHECK (status IN ('queued', 'running', 'ready', 'failed', 'not_applicable',
                          'deferred_provider', 'blocked_config', 'cancelled',
                          'superseded', 'awaiting_session')) NOT VALID;
ALTER TABLE public.content_work_items
    VALIDATE CONSTRAINT content_work_items_status_check;
