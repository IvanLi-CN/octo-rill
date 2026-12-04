#!/usr/bin/env python3
"""Prove migration 0026 retires translation rows and keeps polished reading.

Builds a throwaway PostgreSQL database from `migrations_pg` with `psql`, seeds
one translation row and one `_smart`/polishing row in every mixed table, applies
`0026_retire_translation.sql` twice, and asserts:

* every translation-only count is zero (work items, requests, attempts, batches,
  cached translations, content-pipeline rows, legacy LLM calls);
* `_smart`/polishing rows and their batches, calls and search text survive;
* `translated_text` is cleared and the generated `search_vector` columns no
  longer reference it;
* the second run succeeds and changes nothing.

The database is disposable and built only from the repository migrations; no
production data is read. Usage:

    DATABASE_URL=postgres://octo:octo@127.0.0.1:5432/postgres \
        python3 scripts/pg_translation_retirement_test.py

`DATABASE_URL` must point at an admin database (any database the role can
create and drop databases from), not at an application database.
"""
import argparse
import base64
import os
import pathlib
import shutil
import subprocess
import sys
from urllib.parse import urlsplit, urlunsplit

from pg_seed_common import psql

ROOT = pathlib.Path(__file__).resolve().parent.parent
MIGRATIONS = ROOT / 'migrations_pg'
RETIREMENT = MIGRATIONS / '0026_retire_translation.sql'

RETIRED_KINDS = (
    'release_summary',
    'release_detail',
    'announcement_summary',
    'announcement_detail',
    'notification',
)


def psql_file(db: str, path: pathlib.Path) -> None:
    # The migrator applies the baseline with `octo_rill` first on `search_path`;
    # 0004 resolves the text search configuration that way before 0023 moves it
    # to `public`.
    pgoptions = os.environ.get('PGOPTIONS', '')
    env = dict(os.environ, PGOPTIONS=(pgoptions + ' -c search_path=octo_rill,public').strip())
    result = subprocess.run(
        ['psql', db, '-X', '-q', '-v', 'ON_ERROR_STOP=1', '-f', str(path)],
        capture_output=True,
        text=True,
        env=env,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f'psql failed for {db} on {path}:\n{result.stderr.strip()}'
        )


def count(db: str, query: str) -> int:
    value = psql(db, query)
    return int(value or 0)


def scalar(db: str, query: str) -> str:
    return psql(db, query)


def scratch_url(admin: str, name: str) -> str:
    parts = urlsplit(admin)
    if parts.netloc:
        return urlunsplit((parts.scheme, parts.netloc, '/' + name, parts.query, ''))
    # Unix-socket DSN such as postgresql:///postgres?host=/var/run/postgresql.
    query = f'?{parts.query}' if parts.query else ''
    return f'{parts.scheme}:///{name}{query}'


def seed(db: str) -> None:
    retired = ', '.join(f"'{kind}'" for kind in RETIRED_KINDS)
    psql(
        db,
        f"""
INSERT INTO public.users (id, login, created_at, updated_at)
VALUES ('user-1', 'retirement-seed', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.content_work_items (
    id, canonical_resource_type, canonical_resource_id, pipeline, variant,
    target_lang, source_hash, protocol_version, model_profile,
    source_snapshot_json, configuration_fingerprint, status, created_at, updated_at
) VALUES
    ('cwi-translation', 'release', 'r1', 'translation', 'feed_body', 'zh-CN',
     'content-hash-translation', 'v1', 'model', '{{}}', 'fp', 'ready',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('cwi-polish', 'release', 'r1', 'polishing', 'feed_card', 'zh-CN',
     'content-hash-polish', 'v1', 'model', '{{}}', 'fp', 'ready',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
UPDATE public.content_work_items
SET supersedes_work_item_id = 'cwi-translation'
WHERE id = 'cwi-polish';

INSERT INTO public.content_result_projections (
    id, canonical_resource_type, canonical_resource_id, pipeline, variant,
    target_lang, protocol_version, model_profile, source_hash, work_item_id,
    payload_json, published_at, updated_at
) VALUES
    ('crp-translation', 'release', 'r1', 'translation', 'feed_body', 'zh-CN',
     'v1', 'model', 'content-hash-translation', 'cwi-translation', '{{}}',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('crp-polish', 'release', 'r1', 'polishing', 'feed_card', 'zh-CN',
     'v1', 'model', 'content-hash-polish', 'cwi-polish', '{{}}',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
UPDATE public.content_result_projections
SET active_work_item_id = 'cwi-translation'
WHERE id = 'crp-polish';

INSERT INTO public.content_work_identities (
    id, canonical_resource_type, canonical_resource_id, pipeline, variant,
    target_lang, source_hash, protocol_version, created_at, updated_at
) VALUES
    ('cwiid-translation', 'release', 'r1', 'translation', 'feed_body', 'zh-CN',
     'content-hash-translation', 'v1', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z'),
    ('cwiid-polish', 'release', 'r1', 'polishing', 'feed_card', 'zh-CN',
     'content-hash-polish', 'v1', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z');

INSERT INTO public.content_work_identity_members (
    work_item_id, identity_id, canonical_resource_type, canonical_resource_id,
    pipeline, variant, target_lang, source_hash, protocol_version, linked_at
) VALUES
    ('cwi-translation', 'cwiid-translation', 'release', 'r1', 'translation',
     'feed_body', 'zh-CN', 'content-hash-translation', 'v1',
     '2026-01-01T00:00:00Z'),
    ('cwi-polish', 'cwiid-polish', 'release', 'r1', 'polishing', 'feed_card',
     'zh-CN', 'content-hash-polish', 'v1', '2026-01-01T00:00:00Z');

INSERT INTO public.content_current_result_projections (
    identity_id, work_item_id, active_work_item_id, source_projection_id,
    payload_json, published_at, updated_at
) VALUES
    ('cwiid-translation', 'cwi-translation', 'cwi-translation',
     'crp-translation', '{{}}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('cwiid-polish', 'cwi-polish', 'cwi-polish', 'crp-translation', '{{}}',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.content_batches (
    id, partition_key, target_lang, protocol_version, model_profile,
    trigger_reason, worker_kind, request_count, item_count,
    estimated_input_tokens, status, created_at, updated_at
) VALUES
    ('cb-translation', 'retired', 'zh-CN', 'v1', 'model', 'scheduled',
     'general', 1, 1, 10, 'completed', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z'),
    ('cb-polish', 'smart', 'zh-CN', 'v1', 'model', 'scheduled', 'general', 1,
     1, 10, 'completed', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('cb-mixed', 'mixed', 'zh-CN', 'v1', 'model', 'scheduled', 'general', 2,
     2, 20, 'completed', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.content_batch_items (
    id, batch_id, work_item_id, item_index, request_count, token_estimate,
    result_status, created_at, updated_at
) VALUES
    ('cbi-translation', 'cb-translation', 'cwi-translation', 0, 1, 10,
     'ready', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('cbi-polish', 'cb-polish', 'cwi-polish', 0, 1, 10, 'ready',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('cbi-mixed-translation', 'cb-mixed', 'cwi-translation', 0, 1, 10,
     'ready', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('cbi-mixed-polish', 'cb-mixed', 'cwi-polish', 1, 1, 10, 'ready',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.content_attempt_events (
    id, work_item_id, attempt_no, trigger, event_type, result_status, created_at
) VALUES
    ('cae-translation', 'cwi-translation', 1, 'initial', 'attempt_completed',
     'ready', '2026-01-01T00:00:00Z'),
    ('cae-polish', 'cwi-polish', 1, 'initial', 'attempt_completed',
     'ready', '2026-01-01T00:00:00Z');

INSERT INTO public.content_attempt_llm_calls (
    id, attempt_event_id, provider_call_id, model, status, created_at
) VALUES
    ('calc-translation', 'cae-translation', 'provider-translation', 'model',
     'succeeded', '2026-01-01T00:00:00Z'),
    ('calc-polish', 'cae-polish', 'provider-polish', 'model', 'succeeded',
     '2026-01-01T00:00:00Z');

INSERT INTO public.content_attempt_provider_admissions (
    id, attempt_event_id, work_item_id, attempt_no, call_ordinal,
    relation_role, source_hash, admitted_at
) VALUES
    ('capa-translation', 'cae-translation', 'cwi-translation', 1, 0,
     'primary', 'content-hash-translation', '2026-01-01T00:00:00Z'),
    ('capa-polish', 'cae-polish', 'cwi-polish', 1, 0, 'primary',
     'content-hash-polish', '2026-01-01T00:00:00Z');

INSERT INTO public.content_request_links (
    id, request_id, work_item_id, requester_type, requester_id,
    authorization_snapshot_json, producer_ref, request_source, delivery_mode,
    created_at, updated_at
) VALUES
    ('crl-translation', 'req-translation', 'cwi-translation', 'user', 'user-1',
     '{{}}', 'retired', 'feed', 'async', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z'),
    ('crl-polish', 'req-polish', 'cwi-polish', 'user', 'user-1', '{{}}', 'smart',
     'feed', 'async', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.content_work_admission_events (
    id, work_item_id, event_type, replaced_by_work_item_id, source_hash, created_at
) VALUES
    ('cwae-translation', 'cwi-translation', 'admission_accepted', NULL,
     'content-hash-translation', '2026-01-01T00:00:00Z'),
    ('cwae-polish', 'cwi-polish', 'admission_accepted', 'cwi-translation',
     'content-hash-polish', '2026-01-01T00:00:00Z');

INSERT INTO public.content_legacy_observations (
    id, legacy_table, legacy_primary_key, legacy_source_hash, pipeline,
    classification, observation_basis_json, observed_at
) VALUES
    ('clo-translation', 'ai_translations', 'legacy-translation',
     'content-hash-translation', 'translation', 'legacy_cached', '{{}}',
     '2026-01-01T00:00:00Z'),
    ('clo-polish', 'ai_translations', 'legacy-polish', 'content-hash-polish',
     'polishing', 'legacy_cached', '{{}}', '2026-01-01T00:00:00Z');

INSERT INTO public.translation_work_items (
    id, dedupe_key, scope_user_id, kind, variant, entity_id, target_lang,
    protocol_version, model_profile, source_hash, source_blocks_json,
    target_slots_json, token_estimate, deadline_at, status, result_status,
    title_zh, created_at, updated_at
) VALUES
    ('twi-retired', 'dedupe-retired', 'user-1', 'release_detail', 'feed_body',
     'r1', 'zh-CN', 'v1', 'model', 'legacy-hash-retired', '[]', '[]', 10,
     '2026-01-01T01:00:00Z', 'completed', 'ready', '翻译标题',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('twi-smart', 'dedupe-smart', 'user-1', 'release_smart', 'feed_card',
     'r1', 'zh-CN', 'v1', 'model', 'smart-hash', '[]', '[]', 10,
     '2026-01-01T01:00:00Z', 'completed', 'ready', '润色标题',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.translation_requests (
    id, mode, source, request_origin, requested_by, scope_user_id, producer_ref,
    kind, variant, entity_id, target_lang, max_wait_ms, source_hash,
    source_blocks_json, target_slots_json, work_item_id, status, created_at, updated_at
) VALUES
    ('tr-retired', 'async', 'feed', 'user', 'user-1', 'user-1', 'retired',
     'release_detail', 'feed_body', 'r1', 'zh-CN', 1000, 'legacy-hash-retired',
     '[]', '[]', 'twi-retired', 'completed', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z'),
    ('tr-smart', 'async', 'feed', 'user', 'user-1', 'user-1', 'smart',
     'release_smart', 'feed_card', 'r1', 'zh-CN', 1000, 'smart-hash',
     '[]', '[]', 'twi-smart', 'completed', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z');

INSERT INTO public.translation_batches (
    id, partition_key, protocol_version, model_profile, target_lang,
    trigger_reason, worker_slot, request_count, item_count,
    estimated_input_tokens, status, created_at, updated_at
) VALUES
    ('tb-retired', 'retired', 'v1', 'model', 'zh-CN', 'scheduled', 1, 1, 1, 10,
     'completed', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('tb-smart', 'smart', 'v1', 'model', 'zh-CN', 'scheduled', 1, 1, 1, 10,
     'completed', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.translation_batch_items (
    id, batch_id, work_item_id, item_index, kind, variant, entity_id,
    producer_count, token_estimate, created_at, updated_at
) VALUES
    ('tbi-retired', 'tb-retired', 'twi-retired', 0, 'release_detail',
     'feed_body', 'r1', 1, 10, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('tbi-smart', 'tb-smart', 'twi-smart', 0, 'release_smart',
     'feed_card', 'r1', 1, 10, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.translation_attempt_events (
    id, work_item_id, scope_user_id, kind, variant, entity_id, target_lang,
    attempt_no, trigger, event_type, result_status, created_at
) VALUES
    ('tae-retired', 'twi-retired', 'user-1', 'release_detail', 'feed_body',
     'r1', 'zh-CN', 1, 'initial', 'attempt_completed', 'ready',
     '2026-01-01T00:00:00Z'),
    ('tae-smart', 'twi-smart', 'user-1', 'release_smart', 'feed_card',
     'r1', 'zh-CN', 1, 'initial', 'attempt_completed', 'ready',
     '2026-01-01T00:00:00Z');

INSERT INTO public.translation_attempt_llm_calls (
    id, work_item_id, attempt_no, llm_call_id, stage, ordinal, relation_role, created_at
) VALUES
    ('talc-retired', 'twi-retired', 1, 'call-retired', 'translate', 0,
     'primary', '2026-01-01T00:00:00Z'),
    ('talc-smart', 'twi-smart', 1, 'call-smart', 'polish', 0,
     'primary', '2026-01-01T00:00:00Z');

INSERT INTO public.llm_calls (
    id, status, source, model, max_tokens, prompt_text, created_at, updated_at,
    parent_translation_batch_id
) VALUES
    ('call-retired', 'succeeded', 'translation', 'model', 100,
     'legacy translation prompt', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z', 'tb-retired'),
    ('call-batch-only', 'succeeded', 'translation', 'model', 100,
     'legacy batch prompt', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z', 'tb-retired'),
    ('call-smart', 'succeeded', 'polish', 'model', 100,
     'polish smart prompt', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z', 'tb-smart'),
    ('call-unrelated', 'succeeded', 'brief', 'model', 100,
     'unrelated brief prompt', '2026-01-01T00:00:00Z',
     '2026-01-01T00:00:00Z', NULL),
    ('call-global-translation', 'succeeded',
     'content_processing.global.translation.stage.content_output.role.primary',
     'model', 100, 'shared pipeline translation prompt',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL);

INSERT INTO public.llm_call_events (id, call_id, event_type, status, source, created_at)
VALUES
    ('lce-retired', 'call-retired', 'queued', 'queued', 'translation',
     '2026-01-01T00:00:00Z'),
    ('lce-unrelated', 'call-unrelated', 'queued', 'queued', 'brief',
     '2026-01-01T00:00:00Z');
INSERT INTO public.llm_diagnostic_access_audit (id, call_id, actor_user_id, action, created_at)
VALUES ('lda-global-translation', 'call-global-translation', 'user-1', 'reveal',
        '2026-01-01T00:00:00Z');

INSERT INTO public.ai_translations (
    id, user_id, entity_type, entity_id, lang, source_hash, title, summary,
    created_at, updated_at
) VALUES
    ('ait-retired', 'user-1', 'release_detail', 'r1', 'zh-CN',
     'legacy-hash-retired', '翻译标题', '翻译摘要',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('ait-release', 'user-1', 'release', 'r1', 'zh-CN',
     'legacy-hash-release', '发布标题', '发布摘要',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('ait-announcement', 'user-1', 'announcement', 'r1', 'zh-CN',
     'legacy-hash-announcement', '公告标题', '公告摘要',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('ait-smart', 'user-1', 'release_smart', 'r1', 'zh-CN', 'smart-hash',
     '润色标题', '润色摘要', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.search_documents (
    id, user_id, resource_type, resource_id, title, body, translated_text,
    smart_text, created_at, updated_at
) VALUES
    ('doc-retired', 'user-1', 'release', 'r-retired', 'legacy title',
     'legacy body', 'translated legacy phrase', NULL,
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('doc-smart', 'user-1', 'release', 'r-smart', 'smart title', 'smart body',
     NULL, 'polished reading text',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
    ('doc-both', 'user-1', 'release', 'r-both', 'mixed title', 'mixed body',
     'translated mixed phrase', 'polished mixed text',
     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');

INSERT INTO public.search_document_user_lanes (
    document_id, user_id, translated_text, smart_text, updated_at
) VALUES
    ('doc-retired', 'user-1', 'lane translated phrase', NULL,
     '2026-01-01T00:00:00Z'),
    ('doc-smart', 'user-1', NULL, 'lane polished text',
     '2026-01-01T00:00:00Z');
""",
    )


def snapshot(db: str) -> dict[str, int]:
    """Counting queries that must not change on the second migration run."""
    return {
        'content_polish': count(
            db, "SELECT count(*) FROM public.content_work_items WHERE pipeline = 'polishing'"
        ),
        'content_all': count(db, 'SELECT count(*) FROM public.content_work_items'),
        'content_projections': count(db, 'SELECT count(*) FROM public.content_result_projections'),
        'content_batches': count(db, 'SELECT count(*) FROM public.content_batches'),
        'content_batch_items': count(db, 'SELECT count(*) FROM public.content_batch_items'),
        'content_attempts': count(db, 'SELECT count(*) FROM public.content_attempt_events'),
        'content_attempt_calls': count(
            db, 'SELECT count(*) FROM public.content_attempt_llm_calls'
        ),
        'content_admissions': count(
            db, 'SELECT count(*) FROM public.content_attempt_provider_admissions'
        ),
        'content_identities': count(db, 'SELECT count(*) FROM public.content_work_identities'),
        'content_identity_members': count(
            db, 'SELECT count(*) FROM public.content_work_identity_members'
        ),
        'content_current_projections': count(
            db, 'SELECT count(*) FROM public.content_current_result_projections'
        ),
        'content_request_links': count(db, 'SELECT count(*) FROM public.content_request_links'),
        'content_admission_events': count(
            db, 'SELECT count(*) FROM public.content_work_admission_events'
        ),
        'content_legacy_observations': count(
            db, 'SELECT count(*) FROM public.content_legacy_observations'
        ),
        'translation_smart': count(
            db, "SELECT count(*) FROM public.translation_work_items WHERE kind = 'release_smart'"
        ),
        'translation_all': count(db, 'SELECT count(*) FROM public.translation_work_items'),
        'translation_requests': count(db, 'SELECT count(*) FROM public.translation_requests'),
        'translation_batches': count(db, 'SELECT count(*) FROM public.translation_batches'),
        'translation_batch_items': count(db, 'SELECT count(*) FROM public.translation_batch_items'),
        'translation_attempts': count(db, 'SELECT count(*) FROM public.translation_attempt_events'),
        'translation_attempt_calls': count(
            db, 'SELECT count(*) FROM public.translation_attempt_llm_calls'
        ),
        'ai_translations': count(db, 'SELECT count(*) FROM public.ai_translations'),
        'llm_calls': count(db, 'SELECT count(*) FROM public.llm_calls'),
        'llm_call_events': count(db, 'SELECT count(*) FROM public.llm_call_events'),
        'search_translated': count(
            db, 'SELECT count(*) FROM public.search_documents WHERE translated_text IS NOT NULL'
        ),
        'search_smart': count(
            db, "SELECT count(*) FROM public.search_documents WHERE smart_text IS NOT NULL"
        ),
        'lane_translated': count(
            db,
            'SELECT count(*) FROM public.search_document_user_lanes '
            'WHERE translated_text IS NOT NULL',
        ),
        'lane_smart': count(
            db,
            'SELECT count(*) FROM public.search_document_user_lanes WHERE smart_text IS NOT NULL',
        ),
    }


def assert_retired(db: str) -> None:
    assert count(db, 'SELECT count(*) FROM public.content_work_items') == 1
    assert (
        count(db, "SELECT count(*) FROM public.content_work_items WHERE pipeline = 'translation'")
        == 0
    )
    assert (
        count(
            db,
            "SELECT count(*) FROM public.content_result_projections WHERE pipeline = 'translation'",
        )
        == 0
    )
    assert count(db, 'SELECT count(*) FROM public.content_batches') == 2
    assert count(db, "SELECT count(*) FROM public.content_batches WHERE id = 'cb-polish'") == 1
    assert count(db, 'SELECT count(*) FROM public.content_batch_items') == 2
    assert count(db, 'SELECT count(*) FROM public.content_attempt_events') == 1
    assert count(db, 'SELECT count(*) FROM public.content_attempt_llm_calls') == 1
    assert count(db, 'SELECT count(*) FROM public.content_attempt_provider_admissions') == 1
    assert count(db, 'SELECT count(*) FROM public.content_work_identities') == 1
    assert count(db, 'SELECT count(*) FROM public.content_work_identity_members') == 1
    assert count(db, 'SELECT count(*) FROM public.content_current_result_projections') == 1
    assert (
        count(
            db,
            'SELECT count(*) FROM public.content_current_result_projections '
            'WHERE source_projection_id IS NOT NULL',
        )
        == 0
    )
    assert count(db, 'SELECT count(*) FROM public.content_request_links') == 1
    assert count(db, 'SELECT count(*) FROM public.content_work_admission_events') == 1
    assert (
        count(
            db,
            'SELECT count(*) FROM public.content_work_admission_events '
            'WHERE replaced_by_work_item_id IS NOT NULL',
        )
        == 0
    )
    assert count(db, 'SELECT count(*) FROM public.content_legacy_observations') == 1
    assert (
        count(
            db,
            'SELECT count(*) FROM public.translation_work_items '
            f"WHERE kind IN ({', '.join(repr(kind) for kind in RETIRED_KINDS)})",
        )
        == 0
    )
    assert count(db, 'SELECT count(*) FROM public.translation_work_items') == 1
    assert (
        count(
            db,
            'SELECT count(*) FROM public.translation_work_items WHERE kind = \'release_smart\'',
        )
        == 1
    )
    assert (
        count(
            db,
            'SELECT count(*) FROM public.translation_requests '
            f"WHERE kind IN ({', '.join(repr(kind) for kind in RETIRED_KINDS)})",
        )
        == 0
    )
    assert count(db, 'SELECT count(*) FROM public.translation_requests') == 1
    assert count(db, 'SELECT count(*) FROM public.translation_attempt_events') == 1
    assert count(db, "SELECT count(*) FROM public.translation_attempt_events WHERE work_item_id = 'twi-smart'") == 1
    assert count(db, 'SELECT count(*) FROM public.translation_attempt_llm_calls') == 1
    assert count(db, 'SELECT count(*) FROM public.translation_batches') == 1
    assert count(db, "SELECT count(*) FROM public.translation_batches WHERE id = 'tb-smart'") == 1
    assert count(db, 'SELECT count(*) FROM public.translation_batch_items') == 1
    assert count(db, 'SELECT count(*) FROM public.ai_translations') == 1
    assert count(db, "SELECT count(*) FROM public.ai_translations WHERE entity_type = 'release_smart'") == 1
    assert count(db, "SELECT count(*) FROM public.ai_translations WHERE entity_type = 'release'") == 0
    assert count(db, "SELECT count(*) FROM public.ai_translations WHERE entity_type = 'announcement'") == 0

    assert count(db, "SELECT count(*) FROM public.llm_calls WHERE id = 'call-retired'") == 0
    assert count(db, "SELECT count(*) FROM public.llm_calls WHERE id = 'call-batch-only'") == 0
    assert count(db, "SELECT count(*) FROM public.llm_calls WHERE id = 'call-smart'") == 1
    assert count(db, "SELECT count(*) FROM public.llm_calls WHERE id = 'call-unrelated'") == 1
    assert count(db, "SELECT count(*) FROM public.llm_call_events WHERE call_id = 'call-retired'") == 0
    assert count(db, "SELECT count(*) FROM public.llm_call_events WHERE call_id = 'call-unrelated'") == 1
    assert count(db, "SELECT count(*) FROM public.llm_calls WHERE source LIKE 'content_processing.global.translation.%'") == 0
    assert count(db, "SELECT count(*) FROM public.llm_call_events WHERE call_id = 'call-global-translation'") == 0
    assert count(db, "SELECT count(*) FROM public.llm_diagnostic_access_audit WHERE call_id = 'call-global-translation'") == 0
    assert count(db, "SELECT count(*) FROM public.content_batches WHERE id = 'cb-mixed'") == 1
    assert count(db, "SELECT count(*) FROM public.content_batch_items WHERE batch_id = 'cb-mixed'") == 1
    assert count(db, "SELECT count(*) FROM public.content_work_items WHERE supersedes_work_item_id IS NOT NULL") == 0
    assert count(db, "SELECT count(*) FROM public.content_result_projections WHERE active_work_item_id IS NOT NULL") == 0

    assert (
        count(
            db,
            'SELECT count(*) FROM public.search_documents WHERE translated_text IS NOT NULL',
        )
        == 0
    )
    assert (
        count(
            db,
            'SELECT count(*) FROM public.search_document_user_lanes '
            'WHERE translated_text IS NOT NULL',
        )
        == 0
    )
    assert (
        scalar(db, "SELECT smart_text FROM public.search_documents WHERE id = 'doc-smart'")
        == 'polished reading text'
    )
    assert (
        scalar(db, "SELECT smart_text FROM public.search_documents WHERE id = 'doc-both'")
        == 'polished mixed text'
    )
    assert (
        scalar(
            db,
            "SELECT smart_text FROM public.search_document_user_lanes WHERE document_id = 'doc-smart'",
        )
        == 'lane polished text'
    )

    assert (
        count(
            db,
            "SELECT count(*) FROM pg_catalog.pg_class "
            "WHERE oid = to_regclass('public.search_documents')",
        )
        == 1
    )
    assert (
        count(
            db,
            "SELECT count(*) FROM pg_catalog.pg_class "
            "WHERE oid = to_regclass('public.idx_search_documents_pg_vector')",
        )
        == 1
    )
    assert (
        count(
            db,
            "SELECT count(*) FROM pg_catalog.pg_class "
            "WHERE oid = to_regclass('public.idx_search_lanes_pg_vector')",
        )
        == 1
    )

    for table in ('search_documents', 'search_document_user_lanes'):
        expression = scalar(
            db,
            'SELECT pg_get_expr(def.adbin, def.adrelid) '
            'FROM pg_catalog.pg_attrdef def '
            'JOIN pg_catalog.pg_attribute attribute '
            'ON attribute.attrelid = def.adrelid AND attribute.attnum = def.adnum '
            f"WHERE def.adrelid = to_regclass('public.{table}') "
            "AND attribute.attname = 'search_vector'",
        )
        assert 'smart_text' in expression, (table, expression)
        assert 'translated_text' not in expression, (table, expression)


def application_env(db: str) -> dict[str, str]:
    env = dict(
        os.environ,
        DATABASE_URL=db,
        OCTORILL_PG_BOOTSTRAP_ONLY='1',
        OCTORILL_ENCRYPTION_KEY_BASE64=base64.b64encode(bytes(32)).decode(),
        GITHUB_CLIENT_ID='validation',
        GITHUB_CLIENT_SECRET='validation',
        GITHUB_OAUTH_REDIRECT_URL='http://127.0.0.1:0/auth/github/callback',
        APP_DEFAULT_TIME_ZONE='UTC',
    )
    env.pop('OCTORILL_RETIRE_TRANSLATION_DATA', None)
    return env


def assert_retirement_gate_blocks_import(db: str, binary_dir: pathlib.Path) -> None:
    """The imported schema has rows but no SQLx history; startup must fail closed."""
    app = (binary_dir / 'octo-rill').resolve()
    if not app.is_file():
        raise SystemExit(f'application binary not found: {app}')
    env = application_env(db)
    result = subprocess.run(
        [str(app)],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )
    output = result.stdout + result.stderr
    if result.returncode == 0:
        raise AssertionError('retirement gate accepted an imported database')
    assert 'translation retirement migration 0026' in output, output[-4000:]


def assert_authorized_migration_records_version(
    admin_url: str, binary_dir: pathlib.Path
) -> None:
    """An explicitly authorized fresh database runs 0026 through SQLx."""
    app = (binary_dir / 'octo-rill').resolve()
    if not app.is_file():
        raise SystemExit(f'application binary not found: {app}')
    name = f'octo_rill_translation_authorized_{os.getpid()}'
    db = scratch_url(admin_url, name)
    psql(admin_url, f'CREATE DATABASE {name}')
    try:
        env = application_env(db)
        env['OCTORILL_RETIRE_TRANSLATION_DATA'] = '1'
        result = subprocess.run(
            [str(app)],
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        output = result.stdout + result.stderr
        assert result.returncode == 0, output[-4000:]
        applied = count(
            db,
            'SELECT COUNT(*) FROM public._sqlx_migrations WHERE version = 26 AND success',
        )
        assert applied == 1, applied
    finally:
        try:
            psql(admin_url, f'DROP DATABASE IF EXISTS {name} WITH (FORCE)')
        except Exception as error:  # noqa: BLE001
            print(f'warning: could not drop {name}: {error}', file=sys.stderr)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        '--database-url',
        default=os.environ.get('DATABASE_URL'),
        help='admin PostgreSQL URL (defaults to DATABASE_URL)',
    )
    parser.add_argument(
        '--keep-database',
        action='store_true',
        help='leave the scratch database behind for inspection',
    )
    parser.add_argument(
        '--binary-dir',
        type=pathlib.Path,
        default=ROOT / 'target/debug',
        help='directory containing the octo-rill binary',
    )
    args = parser.parse_args()

    if shutil.which('psql') is None:
        raise SystemExit(
            'psql is not installed; install the PostgreSQL client or run this '
            'fixture inside a PostgreSQL-capable environment'
        )
    if not args.database_url:
        raise SystemExit(
            'DATABASE_URL must point at a PostgreSQL admin database, for example:\n'
            '  DATABASE_URL=postgres://octo:octo@127.0.0.1:5432/postgres \\\n'
            '      python3 scripts/pg_translation_retirement_test.py'
        )

    name = f'octo_rill_translation_retirement_{os.getpid()}'
    db = scratch_url(args.database_url, name)

    try:
        psql(args.database_url, f'CREATE DATABASE {name}')
    except Exception as error:  # noqa: BLE001 - surface a single clear failure
        raise SystemExit(
            f'cannot create the scratch database at {args.database_url}: {error}\n'
            'DATABASE_URL must point at a reachable PostgreSQL admin database.'
        ) from error

    try:
        for migration in sorted(MIGRATIONS.glob('*.sql')):
            # This fixture is the 0026 rehearsal: run the published history
            # first, then apply the retirement migration twice by hand.
            if int(migration.name[:4]) > 25:
                continue
            psql_file(db, migration)

        seed(db)
        assert_retirement_gate_blocks_import(db, args.binary_dir)
        psql_file(db, RETIREMENT)
        after_first = snapshot(db)
        assert_retired(db)

        # Rerun: must succeed and delete zero additional rows.
        psql_file(db, RETIREMENT)
        after_second = snapshot(db)
        assert after_second == after_first, (after_first, after_second)
        assert_retired(db)
        assert_authorized_migration_records_version(args.database_url, args.binary_dir)

        print('translation retirement migration 0026: ok')
        print('  - translation rows deleted, smart/polish rows preserved')
        print('  - second run succeeded with no further changes')
        return 0
    finally:
        if not args.keep_database:
            try:
                psql(args.database_url, f'DROP DATABASE IF EXISTS {name} WITH (FORCE)')
            except Exception as error:  # noqa: BLE001
                print(f'warning: could not drop {name}: {error}', file=sys.stderr)


if __name__ == '__main__':
    raise SystemExit(main())
