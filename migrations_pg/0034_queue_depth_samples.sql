-- Queue depth history for the job center.
--
-- `GET /api/admin/jobs/overview` computes consumer-group depth on demand, so
-- the job center could only ever show the present. This table keeps one row per
-- sampling instant and consumer group, written by the runtime itself (ADR
-- 0032). It is an observation log: losing rows only loses curve, never work.
--
-- `(bucket_start, consumer_group)` is the key, so two instances that sample the
-- same minute upsert one row instead of producing a duplicate point.
--
-- Not every group reports every segment: `awaiting_plan` only exists where a
-- factory eligibility query exists (the brief backlog), and `blocked` only
-- where a runtime state produces it. Those columns stay NULL when the source
-- does not report the segment, so a reader can tell "not instrumented" from
-- "zero" (REQ-OBS-005).
CREATE TABLE IF NOT EXISTS public.queue_depth_samples (
    bucket_start TIMESTAMPTZ NOT NULL,
    consumer_group TEXT NOT NULL,
    awaiting_plan BIGINT,
    queued BIGINT NOT NULL,
    running BIGINT NOT NULL,
    awaiting_session BIGINT,
    blocked BIGINT,
    failed_24h BIGINT,
    oldest_wait_seconds BIGINT,
    sampled_at TIMESTAMPTZ NOT NULL
);

ALTER TABLE public.queue_depth_samples
    DROP CONSTRAINT IF EXISTS queue_depth_samples_pkey;
ALTER TABLE public.queue_depth_samples
    ADD PRIMARY KEY (bucket_start, consumer_group);

-- No extra index: the primary key `(bucket_start, consumer_group)` already
-- serves the window read (walked either direction), the down-sampled 7d read,
-- and the `bucket_start < $1` retention delete as a prefix. A second btree on
-- the same leading column would only cost a write on every upsert.
