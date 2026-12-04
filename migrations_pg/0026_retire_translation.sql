-- Stage-B retirement of the translation capability.
--
-- Stage A stopped new translation work and hid the payloads while keeping the
-- historical rows readable. This migration deletes every row that only the
-- retired translation pipeline produced. Polished reading ("smart") keeps its
-- rows, batches and LLM evidence: the `_smart` kinds belong to a different
-- pipeline and are not touched here.
--
-- Forward-only and idempotent: every statement is a predicate-scoped DELETE,
-- UPDATE or guarded DDL. Re-running the migration deletes nothing new and
-- leaves the search vectors rebuilt without `translated_text`.
--
-- Operational prerequisite: the one-off legacy export happens outside the
-- repository before this forward-only migration runs; it deletes history.

-- 1. Content pipeline: translation work items and everything that hangs off
--    them. Children first; `content_work_items` also references itself through
--    `supersedes_work_item_id`, so cross-pipeline references are cleared before
--    the translation rows go.
DELETE FROM public.content_attempt_llm_calls
WHERE attempt_event_id IN (
    SELECT event.id
    FROM public.content_attempt_events event
    JOIN public.content_work_items item ON item.id = event.work_item_id
    WHERE item.pipeline = 'translation'
);

DELETE FROM public.content_attempt_provider_admissions
WHERE work_item_id IN (
    SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
)
OR attempt_event_id IN (
    SELECT event.id
    FROM public.content_attempt_events event
    JOIN public.content_work_items item ON item.id = event.work_item_id
    WHERE item.pipeline = 'translation'
);

DELETE FROM public.content_attempt_events
WHERE work_item_id IN (
    SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
);

DELETE FROM public.content_current_result_projections
WHERE identity_id IN (
    SELECT id FROM public.content_work_identities WHERE pipeline = 'translation'
)
OR work_item_id IN (
    SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
)
OR active_work_item_id IN (
    SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
);

DELETE FROM public.content_work_identity_members
WHERE pipeline = 'translation'
   OR work_item_id IN (
       SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
   )
   OR identity_id IN (
       SELECT id FROM public.content_work_identities WHERE pipeline = 'translation'
   );

DELETE FROM public.content_work_admission_events
WHERE work_item_id IN (
    SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
);

DELETE FROM public.content_request_links
WHERE work_item_id IN (
    SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
);

-- Keep polishing current projections that merely sourced a retired projection;
-- the source reference is a live-state pointer, not a translation row.
UPDATE public.content_current_result_projections
SET source_projection_id = NULL
WHERE source_projection_id IN (
    SELECT id
    FROM public.content_result_projections
    WHERE pipeline = 'translation'
       OR work_item_id IN (
           SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
       )
);

DELETE FROM public.content_result_projections
WHERE pipeline = 'translation'
   OR work_item_id IN (
       SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
   );

-- Keep polishing projections that merely pointed at a retired work item.
UPDATE public.content_result_projections
SET active_work_item_id = NULL
WHERE pipeline <> 'translation'
  AND active_work_item_id IN (
      SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
  );

UPDATE public.content_work_admission_events
SET replaced_by_work_item_id = NULL
WHERE replaced_by_work_item_id IN (
    SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
);

UPDATE public.content_work_items
SET supersedes_work_item_id = NULL
WHERE pipeline <> 'translation'
  AND supersedes_work_item_id IN (
      SELECT id FROM public.content_work_items WHERE pipeline = 'translation'
  );

-- A batch is translation-only when it has members and every member is a
-- translation work item. Mixed batches and polishing batches stay.
DELETE FROM public.content_batches batch
WHERE EXISTS (
    SELECT 1 FROM public.content_batch_items member WHERE member.batch_id = batch.id
)
AND NOT EXISTS (
    SELECT 1
    FROM public.content_batch_items member
    JOIN public.content_work_items item ON item.id = member.work_item_id
    WHERE member.batch_id = batch.id
      AND item.pipeline <> 'translation'
);

DELETE FROM public.content_work_identities
WHERE pipeline = 'translation';

DELETE FROM public.content_work_items
WHERE pipeline = 'translation';

DELETE FROM public.content_legacy_observations
WHERE pipeline = 'translation';

-- 2. Legacy translation request pipeline. Only the five retired kinds go; the
--    `_smart` kinds run through the same tables for polished reading.
--    A call is doomed when it belongs to a retired batch or when a retired work
--    item recorded it on an attempt. Audit rows for those calls are removed
--    first so the evidence never dangles.
-- Shared content-pipeline translation calls are audited by source, not by
-- the legacy batch or attempt-link relations. Delete their evidence first.
DELETE FROM public.llm_call_events
WHERE call_id IN (
    SELECT id FROM public.llm_calls
    WHERE source LIKE 'content_processing.global.translation.%'
);

DELETE FROM public.llm_diagnostic_access_audit
WHERE call_id IN (
    SELECT id FROM public.llm_calls
    WHERE source LIKE 'content_processing.global.translation.%'
);

DELETE FROM public.llm_calls
WHERE source LIKE 'content_processing.global.translation.%';

DELETE FROM public.llm_call_events event
WHERE event.call_id IN (
    SELECT c.id
    FROM public.llm_calls c
    WHERE c.parent_translation_batch_id IN (
        SELECT batch.id
        FROM public.translation_batches batch
        WHERE EXISTS (
            SELECT 1 FROM public.translation_batch_items member WHERE member.batch_id = batch.id
        )
        AND NOT EXISTS (
            SELECT 1
            FROM public.translation_batch_items member
            WHERE member.batch_id = batch.id
              AND member.kind NOT IN (
                  'release_summary',
                  'release_detail',
                  'announcement_summary',
                  'announcement_detail',
                  'notification'
              )
        )
    )
    OR c.id IN (
        SELECT calls.llm_call_id
        FROM public.translation_attempt_llm_calls calls
        JOIN public.translation_work_items item ON item.id = calls.work_item_id
        WHERE item.kind IN (
            'release_summary',
            'release_detail',
            'announcement_summary',
            'announcement_detail',
            'notification'
        )
    )
);

DELETE FROM public.llm_diagnostic_access_audit audit
WHERE audit.call_id IN (
    SELECT c.id
    FROM public.llm_calls c
    WHERE c.parent_translation_batch_id IN (
        SELECT batch.id
        FROM public.translation_batches batch
        WHERE EXISTS (
            SELECT 1 FROM public.translation_batch_items member WHERE member.batch_id = batch.id
        )
        AND NOT EXISTS (
            SELECT 1
            FROM public.translation_batch_items member
            WHERE member.batch_id = batch.id
              AND member.kind NOT IN (
                  'release_summary',
                  'release_detail',
                  'announcement_summary',
                  'announcement_detail',
                  'notification'
              )
        )
    )
    OR c.id IN (
        SELECT calls.llm_call_id
        FROM public.translation_attempt_llm_calls calls
        JOIN public.translation_work_items item ON item.id = calls.work_item_id
        WHERE item.kind IN (
            'release_summary',
            'release_detail',
            'announcement_summary',
            'announcement_detail',
            'notification'
        )
    )
);

DELETE FROM public.llm_calls c
WHERE c.parent_translation_batch_id IN (
    SELECT batch.id
    FROM public.translation_batches batch
    WHERE EXISTS (
        SELECT 1 FROM public.translation_batch_items member WHERE member.batch_id = batch.id
    )
    AND NOT EXISTS (
        SELECT 1
        FROM public.translation_batch_items member
        WHERE member.batch_id = batch.id
          AND member.kind NOT IN (
              'release_summary',
              'release_detail',
              'announcement_summary',
              'announcement_detail',
              'notification'
          )
    )
)
OR c.id IN (
    SELECT calls.llm_call_id
    FROM public.translation_attempt_llm_calls calls
    JOIN public.translation_work_items item ON item.id = calls.work_item_id
    WHERE item.kind IN (
        'release_summary',
        'release_detail',
        'announcement_summary',
        'announcement_detail',
        'notification'
    )
);

DELETE FROM public.translation_attempt_llm_calls
WHERE work_item_id IN (
    SELECT id FROM public.translation_work_items
    WHERE kind IN (
        'release_summary',
        'release_detail',
        'announcement_summary',
        'announcement_detail',
        'notification'
    )
);

DELETE FROM public.translation_attempt_events
WHERE work_item_id IN (
    SELECT id FROM public.translation_work_items
    WHERE kind IN (
        'release_summary',
        'release_detail',
        'announcement_summary',
        'announcement_detail',
        'notification'
    )
);

-- Retired batches keep their polish siblings. `translation_batch_items` is
-- dropped by the ON DELETE CASCADE on `batch_id`.
DELETE FROM public.translation_batches batch
WHERE EXISTS (
    SELECT 1 FROM public.translation_batch_items member WHERE member.batch_id = batch.id
)
AND NOT EXISTS (
    SELECT 1
    FROM public.translation_batch_items member
    WHERE member.batch_id = batch.id
      AND member.kind NOT IN (
          'release_summary',
          'release_detail',
          'announcement_summary',
          'announcement_detail',
          'notification'
      )
);

DELETE FROM public.translation_requests
WHERE kind IN (
    'release_summary',
    'release_detail',
    'announcement_summary',
    'announcement_detail',
    'notification'
);

DELETE FROM public.translation_work_items
WHERE kind IN (
    'release_summary',
    'release_detail',
    'announcement_summary',
    'announcement_detail',
    'notification'
);

-- 3. Cached translations. `map_entity_type` stored translation rows under
--    `release`/`announcement` (summary kind) and `release_detail`/
--    `announcement_detail`; the `_summary` spellings are kept in the predicate
--    for imported snapshots that used the request kind verbatim. The `_smart`
--    entity types belong to polished reading.
DELETE FROM public.ai_translations
WHERE entity_type IN (
    'release',
    'release_summary',
    'release_detail',
    'announcement',
    'announcement_summary',
    'announcement_detail',
    'notification'
);

-- 4. Search projection. `translated_text` is translation-only; clear it and
--    rebuild the generated vectors so the old text no longer contributes to
--    matches. `smart_text` keeps working.
UPDATE public.search_documents
SET translated_text = NULL
WHERE translated_text IS NOT NULL;

UPDATE public.search_document_user_lanes
SET translated_text = NULL
WHERE translated_text IS NOT NULL;

DO $$
DECLARE
    has_public_config boolean;
BEGIN
    SELECT EXISTS (
        SELECT 1
        FROM pg_catalog.pg_ts_config config
        JOIN pg_catalog.pg_namespace namespace ON namespace.oid = config.cfgnamespace
        WHERE config.cfgname = 'octo_rill_simple' AND namespace.nspname = 'public'
    ) INTO has_public_config;

    IF has_public_config
       AND to_regclass('public.search_documents') IS NOT NULL
       AND EXISTS (
           SELECT 1 FROM pg_attribute
           WHERE attrelid = to_regclass('public.search_documents')
             AND attname = 'search_vector' AND attgenerated <> ''
       ) THEN
        ALTER TABLE public.search_documents DROP COLUMN search_vector;
        ALTER TABLE public.search_documents
            ADD COLUMN search_vector TSVECTOR GENERATED ALWAYS AS (
                to_tsvector('public.octo_rill_simple'::regconfig,
                    coalesce(title, '') || ' ' || coalesce(body, '') || ' ' ||
                    coalesce(repo_full_name, '') || ' ' || coalesce(smart_text, ''))
            ) STORED;
    END IF;

    IF has_public_config
       AND to_regclass('public.search_document_user_lanes') IS NOT NULL
       AND EXISTS (
           SELECT 1 FROM pg_attribute
           WHERE attrelid = to_regclass('public.search_document_user_lanes')
             AND attname = 'search_vector' AND attgenerated <> ''
       ) THEN
        ALTER TABLE public.search_document_user_lanes DROP COLUMN search_vector;
        ALTER TABLE public.search_document_user_lanes
            ADD COLUMN search_vector TSVECTOR GENERATED ALWAYS AS (
                to_tsvector('public.octo_rill_simple'::regconfig,
                    coalesce(smart_text, ''))
            ) STORED;
    END IF;
END
$$;

CREATE INDEX IF NOT EXISTS idx_search_documents_pg_vector
    ON public.search_documents USING gin (search_vector);
CREATE INDEX IF NOT EXISTS idx_search_lanes_pg_vector
    ON public.search_document_user_lanes USING gin (search_vector);

DO $$
BEGIN
    IF to_regclass('public.idx_search_documents_pg_vector') IS NOT NULL THEN
        EXECUTE 'REINDEX INDEX public.idx_search_documents_pg_vector';
    END IF;
    IF to_regclass('public.idx_search_lanes_pg_vector') IS NOT NULL THEN
        EXECUTE 'REINDEX INDEX public.idx_search_lanes_pg_vector';
    END IF;
END
$$;
