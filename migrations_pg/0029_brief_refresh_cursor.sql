-- Progress for the daily-brief content refresh sweep.
--
-- "Needs refresh" is the V2 canonical contract, which is checked in Rust, so the
-- candidate predicate cannot shrink as rows are examined. Without a cursor the
-- sweep would keep reading its oldest page and never reach the rest of the
-- table; with one it walks the table once per pass and restarts when a pass
-- ends, the same shape as `polish_backfill_cursor`.
--
-- The key is stored as text on purpose: the cursor value and the comparison both
-- go through text, so the sweep works on a migrated schema and on an imported one
-- whose brief timestamps are text.
CREATE TABLE IF NOT EXISTS public.brief_refresh_cursor (
    id bigint PRIMARY KEY CHECK (id = 1),
    last_created_at text,
    last_brief_id text NOT NULL DEFAULT '',
    last_run_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP
);

INSERT INTO public.brief_refresh_cursor (id, last_created_at, last_brief_id, last_run_at, updated_at)
VALUES (1, NULL, '', NULL, CURRENT_TIMESTAMP)
ON CONFLICT (id) DO NOTHING;
