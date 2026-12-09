-- The PostgreSQL schema was imported from the SQLite baseline without the
-- content-work indexes, so the worker's claim query seq-scanned all 75k rows
-- and the blocked-config sweep evaluated its admission subquery against the
-- whole 117k-row admission table once per blocked row.
--
-- The two partial indexes below match the exact static predicates used by the
-- claim and sweep queries; the admission index turns the sweep's per-row
-- `NOT EXISTS` lookup into an index-only probe. ANALYZE makes the planner pick
-- them on the first post-migration tick instead of waiting for autovacuum.
--
-- Forward-only and idempotent.

CREATE INDEX IF NOT EXISTS idx_content_work_items_status_priority
    ON public.content_work_items (status, priority DESC, created_at ASC);

CREATE INDEX IF NOT EXISTS idx_content_work_items_claim
    ON public.content_work_items (priority DESC, created_at ASC)
    WHERE status IN ('queued', 'awaiting_session')
      AND evidence_status IN ('not_required', 'ready')
      AND pipeline IN ('polishing', 'brief_polishing')
      AND NOT (canonical_resource_type = 'release' AND variant = 'smart');

CREATE INDEX IF NOT EXISTS idx_content_work_items_blocked_updated
    ON public.content_work_items (updated_at)
    WHERE status = 'blocked_config'
      AND pipeline IN ('polishing', 'brief_polishing')
      AND NOT (canonical_resource_type = 'release' AND variant = 'smart');

CREATE INDEX IF NOT EXISTS idx_content_attempt_provider_admissions_work_attempt
    ON public.content_attempt_provider_admissions (work_item_id, attempt_no);

ANALYZE public.content_work_items;
ANALYZE public.content_attempt_provider_admissions;
