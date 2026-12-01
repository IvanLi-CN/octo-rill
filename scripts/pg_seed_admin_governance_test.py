#!/usr/bin/env python3
"""Validate the PostgreSQL repo governance read model on a synthetic database.

Bootstraps the real schema in a disposable database, then seeds one refresh
pool that mixes starred, following and opted-in owned sources alongside
disabled, paused and opted-out users. Repository freshness comes only from
`repo_release_sync_state` rows spanning every aging bucket, with one pool repo
left without a ledger row. The assertions cover the ledger-derived contracts in
`docs/specs/repo-refresh-governance/SPEC.md` (REQ-RRG-001 .. REQ-RRG-006):
pool membership, priority order, aging buckets, pressure, coverage and the
missing-first detail list. The retired closed-cycle governance tables are
neither created, seeded nor read.
"""
import argparse
import base64
import datetime as dt
import hashlib
import json
import os
import pathlib
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from urllib.parse import urlsplit, urlunsplit

from pg_seed_common import psql

ALPHABET = '23456789abcdefghjkmnpqrstuvwxyz'
# Non-default target period proves the overview reads the configured value and
# that pressure plus coverage use it.
INTERVAL_MINUTES = 30
# Ages in minutes for the ledger-backed pool rows. Repo 205 has no ledger row.
AGE_FIXTURES = {
    201: (5, 'fresh', 'succeeded'),
    202: (120, 'warm', 'succeeded'),
    203: (600, 'aging', 'failed'),
    204: (2000, 'stale', 'succeeded'),
    205: (None, 'missing', None),
}
# Governance priority: watcher_user_count DESC, watcher_repo_total_sum ASC,
# cached_stargazer_count DESC NULLS LAST, then repo_full_name ASC.
GRID_ORDER = [205, 103, 106, 102, 203, 201, 204, 202, 101]
# Detail list: missing first, then age_minutes DESC, then priority_rank ASC.
DETAIL_ORDER = [205, 103, 106, 102, 101, 204, 203, 202, 201]
QUERY_ORDER = [205, 204, 203, 202, 201]
SUMMARY_KEYS = {'dedup_repo_count', 'pressure_windows', 'last_account_sync_at'}
ACCOUNT_SYNC_KEYS = {'interval_minutes', 'active_users', 'running', 'coverage_ratio'}
CELL_KEYS = {'repo_id', 'age_bucket', 'age_minutes', 'last_attempt_status'}
ITEM_KEYS = {
    'repo_id', 'repo_full_name', 'watcher_user_count', 'watcher_repo_total_sum',
    'cached_stargazer_count', 'priority_rank', 'age_minutes', 'age_bucket',
    'last_success_at', 'last_attempt_at', 'last_attempt_status', 'last_attempt_error',
}
# Keys from the retired budget/cycle model that must not leak into either read.
RETIRED_KEYS = {
    'cycle', 'budget', 'target_window', 'target_interval_minutes',
    'target_window_options', 'urgency', 'urgency_score', 'urgency_bucket',
    'band_label', 'system_attempt_status', 'system_last_attempt_status',
    'system_last_success_at',
}


def local_id(seed):
    digest = hashlib.sha256(seed.encode()).digest()
    return ''.join(ALPHABET[digest[i] % len(ALPHABET)] for i in range(16))


def utc_now():
    return dt.datetime.now(dt.timezone.utc).replace(microsecond=0)


def iso(moment):
    return moment.isoformat().replace('+00:00', 'Z')


def shell(value):
    return "'" + str(value).replace("'", "''") + "'"


def retired_key_paths(value, path='$'):
    found = []
    if isinstance(value, dict):
        for key, child in value.items():
            if key in RETIRED_KEYS:
                found.append(f'{path}.{key}')
            found.extend(retired_key_paths(child, f'{path}.{key}'))
    elif isinstance(value, list):
        for index, child in enumerate(value):
            found.extend(retired_key_paths(child, f'{path}[{index}]'))
    return found


def parse_timestamp(value):
    if not isinstance(value, str) or not value.strip():
        return None
    text = value.strip().replace(' ', 'T')
    if text.endswith('Z'):
        text = text[:-1] + '+00:00'
    try:
        parsed = dt.datetime.fromisoformat(text)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--admin-url', required=True)
    parser.add_argument('--binary-dir', type=pathlib.Path, default=pathlib.Path('target/debug'))
    parser.add_argument('--port', type=int, default=3199)
    args = parser.parse_args()

    name = 'octo_rill_gov_seed_' + str(os.getpid())
    url = urlunsplit(urlsplit(args.admin_url)._replace(path='/' + name))

    def sql(query, db=url):
        return psql(db, query).strip()

    binary = (args.binary_dir / 'octo-rill').resolve()
    helper = (args.binary_dir / 'octo-rill-validation-session').resolve()
    env = dict(
        os.environ,
        DATABASE_URL=url,
        OCTORILL_ENCRYPTION_KEY_BASE64=base64.b64encode(bytes(32)).decode(),
        GITHUB_CLIENT_ID='validation',
        GITHUB_CLIENT_SECRET='validation',
        GITHUB_OAUTH_REDIRECT_URL=f'http://127.0.0.1:{args.port}/auth/github/callback',
        OCTORILL_BIND_ADDR=f'127.0.0.1:{args.port}',
        OCTORILL_PG_WORKER_ENABLED='0', OCTORILL_PG_SCHEDULER_ENABLED='0',
        APP_DEFAULT_TIME_ZONE='UTC',
    )

    process = None
    log = None
    failures = []

    def check(label, actual, expected):
        status = 'ok' if actual == expected else 'FAIL'
        print(f'{status:4} {label}: {actual!r} expected {expected!r}')
        if actual != expected:
            failures.append(label)

    def close(label, actual, expected, tolerance=1e-9):
        ok = isinstance(actual, (int, float)) and abs(actual - expected) <= tolerance
        print(f'{"ok" if ok else "FAIL":4} {label}: {actual!r} expected ~{expected!r}')
        if not ok:
            failures.append(label)

    now = utc_now()
    admin = local_id('gov-admin')
    alpha = local_id('gov-alpha')
    beta = local_id('gov-beta')
    disabled = local_id('gov-disabled')
    paused = local_id('gov-paused')

    sql('CREATE DATABASE ' + name, args.admin_url)
    try:
        subprocess.run(
            [binary], env=dict(env, OCTORILL_PG_BOOTSTRAP_ONLY='1'),
            check=True, stdout=subprocess.DEVNULL,
        )

        def user(seed, github_id, login, *, is_admin=0, is_disabled=0,
                 include_own=0, paused_at='NULL'):
            return (
                f'({shell(local_id(seed))},{github_id},{shell(login)},'
                f"'2026-01-01T00:00:00Z',{shell(iso(now))},{is_admin},{is_disabled},"
                f'{shell(iso(now))},{include_own},{paused_at})'
            )

        sql(
            'INSERT INTO public.users(id,github_user_id,login,created_at,updated_at,'
            'is_admin,is_disabled,last_active_at,include_own_releases,paused_at) VALUES '
            + ','.join((
                user('gov-admin', 9101, 'admin', is_admin=1),
                # Same user carries a starred and an owned source for repo 101.
                user('gov-alpha', 9102, 'alpha', include_own=1),
                user('gov-beta', 9103, 'beta'),
                user('gov-disabled', 9104, 'disabled', is_disabled=1),
                user('gov-paused', 9105, 'paused', paused_at=shell(iso(now))),
            )) + ';'
        )

        def star(seed, repo_id, full_name, owner_id, stargazer='NULL'):
            owner, repo = full_name.split('/')
            return (
                f'({shell(local_id(seed))},{shell(owner_id)},{repo_id},'
                f'{shell(full_name)},{shell(owner)},{shell(repo)},'
                f'{shell("https://github.com/" + full_name)},{shell(iso(now))},{stargazer})'
            )

        sql(
            'INSERT INTO public.starred_repos(id,user_id,repo_id,full_name,owner_login,'
            'name,html_url,updated_at,repo_stargazer_count) VALUES '
            + ','.join((
                star('star-101', 101, 'alpha/shared', alpha, 50),
                star('star-103', 103, 'beta/starred', beta, 10),
                star('star-104', 104, 'disabled/hidden', disabled),
                star('star-105', 105, 'paused/hidden', paused),
                star('star-201', 201, 'seed/bucket-fresh', beta),
                star('star-202', 202, 'seed/bucket-warm', beta),
                star('star-203', 203, 'seed/bucket-aging', beta),
                star('star-204', 204, 'seed/bucket-stale', beta),
                star('star-205', 205, 'seed/bucket-missing', beta),
                # A second enabled watcher makes repo 205 the unique maximum of
                # `watcher_user_count`, which is the primary priority key.
                star('star-205-alpha', 205, 'seed/bucket-missing', alpha),
                # A disabled user's source must not count toward a pool repo.
                star('star-201-disabled', 201, 'seed/bucket-fresh', disabled),
            )) + ';'
        )

        # A followed repo with no star and no owned baseline.
        sql(
            'INSERT INTO public.user_repo_associations(id,user_id,repo_id,repo_full_name,'
            'repo_full_name_lower,owner_login,repo_name,html_url,first_source,'
            'first_associated_at,last_seen_at,is_following,created_at,updated_at) VALUES '
            f'({shell(local_id("assoc-102"))},{shell(beta)},102,{shell("beta/followed")},'
            f'{shell("beta/followed")},\'beta\',\'followed\','
            f'{shell("https://github.com/beta/followed")},\'github_star\','
            f'{shell(iso(now))},{shell(iso(now))},1,{shell(iso(now))},{shell(iso(now))});'
        )

        def owned(seed, repo_id, full_name, owner_id, stargazer='NULL'):
            return (
                f'({shell(local_id(seed))},{shell(owner_id)},{repo_id},'
                f'{shell(full_name)},{shell(iso(now))},{shell(iso(now))},{stargazer})'
            )

        # 101 adds the second source for alpha; 106 is the opted-in owned
        # baseline; 107 belongs to a user with include_own_releases=0.
        sql(
            'INSERT INTO public.owned_repo_star_baselines(id,user_id,repo_id,'
            'repo_full_name,initialized_at,updated_at,repo_stargazer_count) VALUES '
            + ','.join((
                owned('owned-101', 101, 'alpha/shared', alpha, 50),
                owned('owned-106', 106, 'alpha/owned-only', alpha, 7),
                owned('owned-107', 107, 'beta/owned-off', beta),
                # `beta.include_own_releases = 0`, so this source stays out; a
                # regression here changes repo 201's relation count.
                owned('owned-201', 201, 'seed/bucket-fresh', beta),
            )) + ';'
        )

        # Age the ledger rows from the same instant the request will read.
        def ledger(repo_id, success_minutes, attempt_minutes, error='NULL'):
            return (
                f'({repo_id},'
                f'{shell(iso(now - dt.timedelta(minutes=success_minutes)))},'
                f'{shell(iso(now - dt.timedelta(minutes=attempt_minutes)))},'
                f'{error},{shell(iso(now))})'
            )

        sql(
            'INSERT INTO public.repo_release_sync_state(repo_id,last_success_at,'
            'last_attempt_at,last_error_text,updated_at) VALUES '
            + ','.join((
                ledger(201, 5, 5),
                ledger(202, 120, 120),
                ledger(203, 600, 30, shell('http_500: boom')),
                ledger(204, 2000, 2000),
            )) + ';'
        )

        sql(
            'INSERT INTO public.admin_runtime_settings(id,llm_max_concurrency,'
            'translation_general_worker_concurrency,translation_dedicated_worker_concurrency,'
            'sync_auto_fetch_interval_minutes,created_at,updated_at) VALUES '
            f'(1,1,1,1,{INTERVAL_MINUTES},{shell(iso(now))},{shell(iso(now))}) '
            'ON CONFLICT (id) DO UPDATE SET sync_auto_fetch_interval_minutes = '
            f'{INTERVAL_MINUTES}, updated_at = {shell(iso(now))};'
        )

        def task(seed, status, source, finished_minutes):
            finished = (
                'NULL' if finished_minutes is None
                else shell(iso(now - dt.timedelta(minutes=finished_minutes)))
            )
            return (
                f'({shell(local_id(seed))},\'sync.releases\',{shell(status)},'
                f'{shell(source)},{shell("{}")},0,{shell(iso(now))},{shell(iso(now))},{finished})'
            )

        # Only the scheduler-owned success feeds `last_account_sync_at`; the
        # later failed scheduler task and later user success must not win. The
        # running task feeds `account_sync.running`.
        sql(
            'INSERT INTO public.job_tasks(id,task_type,status,source,payload_json,'
            'cancel_requested,created_at,updated_at,finished_at) VALUES '
            + ','.join((
                task('task-sync-ok', 'succeeded', 'scheduler', 15),
                task('task-sync-failed', 'failed', 'scheduler', 5),
                task('task-sync-user', 'succeeded', 'user', 2),
                task('task-sync-running', 'running', 'scheduler', None),
            )) + ';'
        )

        with tempfile.TemporaryDirectory(prefix='octo-rill-gov-seed-') as tmp:
            tmp = pathlib.Path(tmp)
            cookie_file = tmp / 'admin.cookie'
            subprocess.run(
                [helper, '--postgres-url', url, '--user-id', admin,
                 '--cookie-file', cookie_file, '--isolated-validation-copy'],
                check=True, stdout=subprocess.DEVNULL,
            )
            cookie = cookie_file.read_text().strip()
            log = (tmp / 'server.log').open('w+')
            process = subprocess.Popen([binary], env=env, stdout=log, stderr=subprocess.STDOUT)
            base = f'http://127.0.0.1:{args.port}'
            for _ in range(100):
                try:
                    urllib.request.urlopen(base + '/health', timeout=1).close()
                    break
                except Exception:
                    if process.poll() is not None:
                        log.seek(0)
                        raise RuntimeError(log.read()[-5000:])
                    time.sleep(.1)
            else:
                raise RuntimeError('validation server did not become ready')

            def get(path):
                request = urllib.request.Request(base + path, headers={'Cookie': cookie})
                try:
                    with urllib.request.urlopen(request, timeout=10) as response:
                        return response.status, json.load(response)
                except urllib.error.HTTPError as error:
                    return error.code, json.load(error)

            status, overview = get('/api/admin/repos/overview')
            check('overview.status', status, 200)
            summary = overview.get('summary') or {}
            account_sync = overview.get('account_sync') or {}
            cells = overview.get('grid_cells') or []
            check('overview.top_level_keys', set(overview), {'summary', 'account_sync', 'grid_cells'})
            check('overview.summary_keys', set(summary), SUMMARY_KEYS)
            check('overview.account_sync_keys', set(account_sync), ACCOUNT_SYNC_KEYS)
            check('overview.retired_keys', retired_key_paths(overview), [])

            # Refresh pool: four source rows plus five aging rows. Disabled,
            # paused and opted-out owned rows stay out.
            check('summary.dedup_repo_count', summary.get('dedup_repo_count'), 9)
            check('account_sync.interval_minutes', account_sync.get('interval_minutes'),
                  INTERVAL_MINUTES)
            check('account_sync.active_users', account_sync.get('active_users'), 2)
            check('account_sync.running', account_sync.get('running'), 1)

            seeded_sync = now - dt.timedelta(minutes=15)
            parsed_sync = parse_timestamp(summary.get('last_account_sync_at'))
            check('summary.last_account_sync_at.present', parsed_sync is not None, True)
            close('summary.last_account_sync_at.value',
                  abs((parsed_sync - seeded_sync).total_seconds()) if parsed_sync else None,
                  0.0, tolerance=120.0)

            # Pressure excludes missing rows and caps each ratio at 4.0.
            ages = [AGE_FIXTURES[repo_id][0] for repo_id in (201, 202, 203, 204)]
            expected_pressure = sum(
                min(4.0, age / INTERVAL_MINUTES) for age in ages
            ) / len(ages)
            close('summary.pressure_windows', summary.get('pressure_windows'),
                  expected_pressure, tolerance=0.01)
            # Coverage counts ages within 2 x interval over the whole pool:
            # only the 5-minute row (9 pool repos) qualifies at interval 30.
            close('account_sync.coverage_ratio', account_sync.get('coverage_ratio'),
                  1 / 9, tolerance=1e-9)

            check('grid_cells.count', len(cells), 9)
            check('grid_cells.order', [cell.get('repo_id') for cell in cells], GRID_ORDER)
            check('grid_cells.keys', [set(cell) for cell in cells], [CELL_KEYS] * len(cells))
            by_repo = {cell.get('repo_id'): cell for cell in cells}
            for repo_id, (age, bucket, attempt) in AGE_FIXTURES.items():
                cell = by_repo.get(repo_id) or {}
                check(f'grid_cells.{repo_id}.age_bucket', cell.get('age_bucket'), bucket)
                check(f'grid_cells.{repo_id}.last_attempt_status',
                      cell.get('last_attempt_status'), attempt)
                if age is None:
                    check(f'grid_cells.{repo_id}.age_minutes', cell.get('age_minutes'), None)
                else:
                    close(f'grid_cells.{repo_id}.age_minutes',
                          cell.get('age_minutes'), age, tolerance=1.0)
            check('grid_cells.excluded_users',
                  [repo_id for repo_id in (104, 105, 107) if repo_id in by_repo], [])

            status, listing = get('/api/admin/repos?page=1&page_size=200')
            check('list.status', status, 200)
            items = listing.get('items') or []
            check('list.keys', set(listing), {'items', 'page', 'page_size', 'total'})
            check('list.retired_keys', retired_key_paths(listing), [])
            check('list.total', listing.get('total'), 9)
            check('list.page', listing.get('page'), 1)
            check('list.page_size', listing.get('page_size'), 200)
            check('list.order', [item.get('repo_id') for item in items], DETAIL_ORDER)
            check('list.item_keys', [set(item) for item in items], [ITEM_KEYS] * len(items))

            items_by_repo = {item.get('repo_id'): item for item in items}
            shared = items_by_repo.get(101) or {}
            check('list.101.watcher_user_count', shared.get('watcher_user_count'), 1)
            check('list.101.watcher_repo_total_sum', shared.get('watcher_repo_total_sum'), 2)
            check('list.101.cached_stargazer_count', shared.get('cached_stargazer_count'), 50)
            followed = items_by_repo.get(102) or {}
            check('list.102.watcher_user_count', followed.get('watcher_user_count'), 1)
            check('list.102.watcher_repo_total_sum',
                  followed.get('watcher_repo_total_sum'), 1)
            owned = items_by_repo.get(106) or {}
            check('list.106.watcher_user_count', owned.get('watcher_user_count'), 1)
            check('list.106.watcher_repo_total_sum', owned.get('watcher_repo_total_sum'), 1)
            check('list.106.cached_stargazer_count', owned.get('cached_stargazer_count'), 7)
            expanded = items_by_repo.get(205) or {}
            check('list.205.watcher_user_count', expanded.get('watcher_user_count'), 2)
            check('list.205.watcher_repo_total_sum', expanded.get('watcher_repo_total_sum'), 2)
            filtered = items_by_repo.get(201) or {}
            check('list.201.watcher_repo_total_sum',
                  filtered.get('watcher_repo_total_sum'), 1)
            check('list.101.present', 101 in items_by_repo, True)
            check('list.excluded_users',
                  [repo_id for repo_id in (104, 105, 107) if repo_id in items_by_repo], [])

            # Detail rows share the grid's derived freshness facts.
            for repo_id, cell in by_repo.items():
                item = items_by_repo.get(repo_id) or {}
                check(f'list.{repo_id}.age_bucket_matches_overview',
                      item.get('age_bucket'), cell.get('age_bucket'))
            check('list.priority_ranks',
                  sorted(item.get('priority_rank') for item in items), list(range(1, 10)))
            ranked = sorted(items, key=lambda item: item.get('priority_rank'))
            check('list.grid_order_follows_priority_rank',
                  [cell.get('repo_id') for cell in cells],
                  [item.get('repo_id') for item in ranked])

            status, missing = get('/api/admin/repos?aging=missing&page_size=200')
            check('list.missing.status', status, 200)
            check('list.missing.total', missing.get('total'), 5)
            check('list.missing.order',
                  [item.get('repo_id') for item in missing.get('items') or []],
                  [205, 103, 106, 102, 101])
            check('list.missing.buckets',
                  {item.get('age_bucket') for item in missing.get('items') or []}, {'missing'})

            status, stale = get('/api/admin/repos?aging=stale&page_size=200')
            check('list.stale.status', status, 200)
            check('list.stale.total', stale.get('total'), 1)
            check('list.stale.order',
                  [item.get('repo_id') for item in stale.get('items') or []], [204])
            check('list.stale.bucket',
                  (stale.get('items') or [{}])[0].get('age_bucket'), 'stale')

            status, searched = get('/api/admin/repos?query=SEED&page_size=200')
            check('list.query.status', status, 200)
            check('list.query.total', searched.get('total'), 5)
            check('list.query.order',
                  [item.get('repo_id') for item in searched.get('items') or []], QUERY_ORDER)

            paged = []
            for page in range(1, 6):
                status, body = get(f'/api/admin/repos?page={page}&page_size=2')
                check(f'list.page{page}.status', status, 200)
                check(f'list.page{page}.total', body.get('total'), 9)
                paged.extend(item.get('repo_id') for item in body.get('items') or [])
            check('list.pages.concat', paged, DETAIL_ORDER)
            status, last_page = get('/api/admin/repos?page=6&page_size=2')
            check('list.page6.status', status, 200)
            check('list.page6.total', last_page.get('total'), 9)
            check('list.page6.items', last_page.get('items'), [])
            status, late = get('/api/admin/repos?page=3&page_size=2')
            check('list.page3.items',
                  [item.get('repo_id') for item in late.get('items') or []], [101, 204])
            check('list.page3.total', late.get('total'), 9)

            status, defaults = get('/api/admin/repos')
            check('list.defaults.status', status, 200)
            check('list.defaults.page', defaults.get('page'), 1)
            check('list.defaults.page_size', defaults.get('page_size'), 100)
            status, clamped = get('/api/admin/repos?page=0&page_size=1000')
            check('list.clamped.status', status, 200)
            check('list.clamped.page', clamped.get('page'), 1)
            check('list.clamped.page_size', clamped.get('page_size'), 500)
            check('list.clamped.total', clamped.get('total'), 9)
    finally:
        if process is not None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        if log is not None:
            log.close()
        sql(f'DROP DATABASE IF EXISTS {name} WITH (FORCE)', args.admin_url)

    if failures:
        raise SystemExit(f'{len(failures)} assertion(s) failed: {", ".join(failures)}')
    print('admin governance suite passed')


if __name__ == '__main__':
    main()
