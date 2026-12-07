-- Third global content pipeline: `brief_polishing` polishes one whole daily
-- brief document. It runs through the same `content_work_items` worker as
-- Release polishing (`claim`, lease, backoff, audit) and publishes ordinary
-- result projections, so the only schema it needs is a widened value set on the
-- existing `pipeline` and `canonical_resource_type` CHECK constraints.
--
-- Forward-only and idempotent. Every old constraint is dropped by matching its
-- definition rather than a hard-coded name, because a fresh deployment gets the
-- narrow constraint from `0006_content_processing.sql` while an imported
-- production dump carries the same value set under PostgreSQL's auto-generated
-- name; both must go. The replacements are added `NOT VALID`, so the migration
-- neither rewrites nor validates either table — existing rows keep their values
-- and only new writes are checked.
--
-- The new names are the canonical `{table}_{column}_check` ones the old
-- constraints carried, so no duplicate constraint accumulates under a second
-- name and a later migration can address them again.

DO $$
DECLARE
    spec record;
    stale record;
BEGIN
    FOR spec IN
        SELECT *
        FROM (VALUES
            ('content_work_items',           'pipeline',               'translation', 'polishing'),
            ('content_work_items',           'canonical_resource_type', 'release',    'announcement'),
            ('content_result_projections',   'pipeline',               'translation', 'polishing'),
            ('content_result_projections',   'canonical_resource_type', 'release',    'announcement'),
            ('content_work_identities',      'pipeline',               'translation', 'polishing'),
            ('content_work_identities',      'canonical_resource_type', 'release',    'announcement'),
            ('content_legacy_observations',  'pipeline',               'translation', 'polishing')
        ) AS spec(table_name, column_name, probe_a, probe_b)
    LOOP
        CONTINUE WHEN to_regclass('public.' || spec.table_name) IS NULL;

        FOR stale IN
            SELECT con.conname
            FROM pg_catalog.pg_constraint con
            WHERE con.conrelid = to_regclass('public.' || spec.table_name)
              AND con.contype = 'c'
              AND pg_catalog.pg_get_constraintdef(con.oid)
                    LIKE '%''' || spec.probe_a || '''%'
              AND pg_catalog.pg_get_constraintdef(con.oid)
                    LIKE '%''' || spec.probe_b || '''%'
        LOOP
            EXECUTE pg_catalog.format(
                'ALTER TABLE public.%I DROP CONSTRAINT %I',
                spec.table_name,
                stale.conname
            );
        END LOOP;
    END LOOP;
END
$$;

-- Brief work: a polished whole-document payload.
ALTER TABLE public.content_work_items
    ADD CONSTRAINT content_work_items_pipeline_check
        CHECK (pipeline IN ('translation', 'polishing', 'brief_polishing')) NOT VALID;

ALTER TABLE public.content_work_items
    ADD CONSTRAINT content_work_items_canonical_resource_type_check
        CHECK (canonical_resource_type IN ('release', 'announcement', 'notification', 'brief')) NOT VALID;

ALTER TABLE public.content_result_projections
    ADD CONSTRAINT content_result_projections_pipeline_check
        CHECK (pipeline IN ('translation', 'polishing', 'brief_polishing')) NOT VALID;

ALTER TABLE public.content_result_projections
    ADD CONSTRAINT content_result_projections_canonical_resource_type_check
        CHECK (canonical_resource_type IN ('release', 'announcement', 'notification', 'brief')) NOT VALID;

ALTER TABLE public.content_work_identities
    ADD CONSTRAINT content_work_identities_pipeline_check
        CHECK (pipeline IN ('translation', 'polishing', 'brief_polishing')) NOT VALID;

ALTER TABLE public.content_work_identities
    ADD CONSTRAINT content_work_identities_canonical_resource_type_check
        CHECK (canonical_resource_type IN ('release', 'announcement', 'notification', 'brief')) NOT VALID;

-- The legacy-observation classifier still records only the pipelines it can
-- classify; `brief_polishing` is admitted through the same widened value set.
ALTER TABLE public.content_legacy_observations
    ADD CONSTRAINT content_legacy_observations_pipeline_check
        CHECK ((pipeline IS NULL) OR (pipeline IN ('translation', 'polishing', 'brief_polishing'))) NOT VALID;
