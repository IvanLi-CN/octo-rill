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
CREATE INDEX IF NOT EXISTS idx_llm_sessions_pg_work_item
    ON public.llm_sessions(work_item_id, created_at);

-- Calls stay readable without a session: the column is nullable because every
-- row written before sessions existed has none, and callers outside the two
-- session paths keep writing null.
ALTER TABLE public.llm_calls ADD COLUMN IF NOT EXISTS session_id TEXT;
CREATE INDEX IF NOT EXISTS idx_llm_calls_pg_session_id
    ON public.llm_calls(session_id);
