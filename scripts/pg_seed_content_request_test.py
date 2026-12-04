#!/usr/bin/env python3
"""Seed an isolated PostgreSQL database and verify the smart-only content request API.

Covers rejection of unsupported kinds (single and batch) and a `release_smart`
request that runs through the polishing executor and persists a terminal request result.
"""
import argparse
import base64
import json
import os
import pathlib
import subprocess

import tempfile
import threading
import time
import urllib.error
import urllib.request
from pg_seed_common import psql
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit, urlunsplit

STUB_CALLS = []
STUB_LOCK = threading.Lock()


class StubProvider(BaseHTTPRequestHandler):
    """Minimal OpenAI-compatible chat completions stub."""

    def do_POST(self):
        length = int(self.headers.get('content-length') or 0)
        try:
            payload = json.loads(self.rfile.read(length) or b'{}')
        except json.JSONDecodeError:
            payload = {}
        messages = payload.get('messages') or []
        user_text = messages[-1].get('content', '') if messages else ''
        with STUB_LOCK:
            STUB_CALLS.append(user_text)
            call_no = len(STUB_CALLS)

        if 'trigger-401' in user_text:
            self._write(401, {'error': {'code': 'invalid_api_key'}})
            return
        if 'trigger-empty' in user_text:
            content = ''
        elif '"source_blocks"' in user_text or 'polish the source' in user_text:
            content = json.dumps({'title_zh': '润色标题', 'summary_md': '- 润色摘要'})
        elif '输出中文标题' in user_text:
            content = '发布标题'
        elif 'Inbox 通知' in user_text:
            content = json.dumps({'title_zh': '通知标题', 'summary_md': '- 建议动作'})
        else:
            content = '- 新增功能\n- 修复缺陷'
        self._write(200, {
            'id': f'stub-{call_no}',
            'model': 'stub-model',
            'choices': [{'message': {'role': 'assistant', 'content': content}, 'finish_reason': 'stop'}],
            'usage': {'prompt_tokens': 10, 'completion_tokens': 5, 'total_tokens': 15},
        })

    def _write(self, status, payload):
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header('content-type', 'application/json')
        self.send_header('content-length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *_args):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--admin-url', required=True)
    parser.add_argument('--binary-dir', type=pathlib.Path, default=pathlib.Path('target/debug'))
    parser.add_argument('--port', type=int, default=3022)
    args = parser.parse_args()

    name = 'octo_rill_translate_seed_' + str(os.getpid())
    url = urlunsplit(urlsplit(args.admin_url)._replace(path='/' + name))

    def sql(query, database=args.admin_url):
        return psql(database, query)

    def quote(text):
        return "'" + text.replace("'", "''") + "'"

    sql('CREATE DATABASE ' + name)
    app = (args.binary_dir / 'octo-rill').resolve()
    helper = (args.binary_dir / 'octo-rill-validation-session').resolve()

    stub = ThreadingHTTPServer(('127.0.0.1', 0), StubProvider)
    stub_port = stub.server_address[1]
    threading.Thread(target=stub.serve_forever, daemon=True).start()

    base_env = dict(
        os.environ,
        DATABASE_URL=url,
        OCTORILL_ENCRYPTION_KEY_BASE64=base64.b64encode(bytes(32)).decode(),
        GITHUB_CLIENT_ID='validation',
        GITHUB_CLIENT_SECRET='validation',
        GITHUB_OAUTH_REDIRECT_URL=f'http://127.0.0.1:{args.port}/auth/github/callback',
        OCTORILL_BIND_ADDR=f'127.0.0.1:{args.port}',
        OCTORILL_PG_WORKER_ENABLED='0', OCTORILL_PG_SCHEDULER_ENABLED='0',
        OCTORILL_PG_BOOTSTRAP_ONLY='1',
    )
    servers = []

    def start_server(ai_enabled, log_dir):
        env = dict(base_env)
        env.pop('OCTORILL_PG_BOOTSTRAP_ONLY')
        if ai_enabled:
            env['AI_BASE_URL'] = f'http://127.0.0.1:{stub_port}/v1/'
            env['AI_API_KEY'] = 'stub-key'
            env['AI_MODEL'] = 'stub-model'
        else:
            for key in ('AI_BASE_URL', 'AI_API_KEY', 'AI_MODEL'):
                env.pop(key, None)
        log = open(f"/tmp/octo-rill-translate-{'ai' if ai_enabled else 'noai'}.log", 'w+')
        process = subprocess.Popen([app], env=env, stdout=log, stderr=subprocess.STDOUT)
        servers.append((process, log))
        for _ in range(150):
            try:
                with urllib.request.urlopen(f'http://127.0.0.1:{args.port}/health', timeout=1):
                    return process
            except Exception:
                if process.poll() is not None:
                    log.seek(0)
                    raise RuntimeError('server startup failed: ' + log.read()[-4000:])
                time.sleep(.1)
        raise RuntimeError('validation server did not become ready')

    def stop_server():
        process, log = servers.pop()
        try:
            if process.poll() is None:
                process.send_signal(2)
                process.wait(timeout=20)
        finally:
            log.close()

    def start_worker_server():
        """Run a second instance on a spare port that drains the task queue."""
        port = args.port + 1
        env = dict(base_env)
        env.pop('OCTORILL_PG_BOOTSTRAP_ONLY')
        env['OCTORILL_BIND_ADDR'] = f'127.0.0.1:{port}'
        env['OCTORILL_PG_WORKER_ENABLED'] = '1'
        env['OCTORILL_PG_SCHEDULER_ENABLED'] = '0'
        env['AI_BASE_URL'] = f'http://127.0.0.1:{stub_port}/v1/'
        env['AI_API_KEY'] = 'stub-key'
        env['AI_MODEL'] = 'stub-model'
        log = open('/tmp/octo-rill-translate-worker.log', 'w+')
        process = subprocess.Popen([app], env=env, stdout=log, stderr=subprocess.STDOUT)
        servers.append((process, log))
        for _ in range(150):
            try:
                with urllib.request.urlopen(f'http://127.0.0.1:{port}/health', timeout=1):
                    return process
            except Exception:
                if process.poll() is not None:
                    log.seek(0)
                    raise RuntimeError('worker startup failed: ' + log.read()[-4000:])
                time.sleep(.1)
        raise RuntimeError('validation worker did not become ready')

    def wait_for_task(task_id, timeout=60):
        deadline = time.time() + timeout
        while time.time() < deadline:
            status = sql(f"SELECT status FROM public.job_tasks WHERE id='{task_id}'", url)
            if status in ('succeeded', 'failed', 'cancelled'):
                return status
            time.sleep(.2)
        raise AssertionError('task did not finish: ' + task_id)

    try:
        subprocess.run([app], env=base_env, check=True, stdout=subprocess.DEVNULL)

        sql(
            "INSERT INTO public.users(id,github_user_id,login,created_at,updated_at,is_admin) "
            "VALUES('seed-user',101,'seed','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z',0),"
            "('seed-admin',102,'admin','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z',1)",
            url,
        )
        # `route_models` fail-closes when the routing row is absent, so the AI
        # phase needs the persisted model list. An empty list is intentional:
        # `AI_MODEL` then supplies the single configured model.
        sql(
            "INSERT INTO public.admin_runtime_settings(id, llm_max_concurrency,"
            " translation_general_worker_concurrency, translation_dedicated_worker_concurrency,"
            " llm_models_json, created_at, updated_at)"
            " VALUES (1, 1, 1, 1, '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')"
            " ON CONFLICT (id) DO UPDATE SET llm_models_json = '[]'",
            url,
        )
        sql(
            ""
            "DROP VIEW IF EXISTS public.user_release_visible_repos CASCADE; CREATE TABLE public.user_release_visible_repos(user_id text, repo_id bigint, full_name text, is_private bigint);"
            "INSERT INTO public.user_release_visible_repos VALUES('seed-user',1,'seed/repo',0);"
            "DROP TABLE IF EXISTS public.repo_releases CASCADE; CREATE TABLE public.repo_releases(release_id bigint PRIMARY KEY, repo_id bigint, tag_name text, name text,"
            " body text, html_url text, updated_at text, detected_at text, created_at text, published_at text,"
            " is_prerelease bigint, is_draft bigint);"
            "INSERT INTO public.repo_releases VALUES"
            "(1,1,'v1.0.0','Release One','# Changes\n\n- Added thing\n- Fixed bug','https://github.com/seed/repo/releases/tag/v1.0.0','2026-01-01T00:00:00Z',NULL,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z',0,0),"
            "(2,1,'v1.1.0','Release Two','- Second release body','https://github.com/seed/repo/releases/tag/v1.1.0','2026-01-02T00:00:00Z',NULL,'2026-01-02T00:00:00Z','2026-01-02T00:00:00Z',0,0),"
            "(3,1,'v1.2.0','trigger-401','- rejected body','https://github.com/seed/repo/releases/tag/v1.2.0','2026-01-03T00:00:00Z',NULL,'2026-01-03T00:00:00Z','2026-01-03T00:00:00Z',0,0),"
            "(4,1,'v1.3.0','trigger-empty','- empty body','https://github.com/seed/repo/releases/tag/v1.3.0','2026-01-04T00:00:00Z',NULL,'2026-01-04T00:00:00Z','2026-01-04T00:00:00Z',0,0),"
            "(5,1,'v1.5.0','Live Title Marker','LIVE-BODY-MARKER\n\n- live detail','https://github.com/seed/repo/releases/tag/v1.5.0','2026-01-05T00:00:00Z',NULL,'2026-01-05T00:00:00Z','2026-01-05T00:00:00Z',0,0),"
            "(6,1,'v1.6.0','Fallback Live Title','LIVE-FALLBACK-MARKER\n\n- fallback detail','https://github.com/seed/repo/releases/tag/v1.6.0','2026-01-06T00:00:00Z',NULL,'2026-01-06T00:00:00Z','2026-01-06T00:00:00Z',0,0)",
            url,
        )
        sql(
            "DROP TABLE IF EXISTS public.notifications CASCADE; CREATE TABLE public.notifications(id text PRIMARY KEY, user_id text, thread_id text, repo_full_name text,"
            " subject_title text, reason text, subject_type text, updated_at text, unread bigint, html_url text);"
            "INSERT INTO public.notifications VALUES"
            "('n1','seed-user','t1','seed/repo','New pull request','review_requested','PullRequest','2026-01-01T00:00:00Z',1,'https://github.com/seed/repo/pull/1')",
            url,
        )
        sql(
            "DROP TABLE IF EXISTS public.llm_calls CASCADE; CREATE TABLE public.llm_calls(id text PRIMARY KEY,status text,source text,model text,requested_by text,"
            "parent_task_id text,parent_task_type text,max_tokens bigint,attempt_count bigint,scheduler_wait_ms bigint,"
            "first_token_wait_ms bigint,duration_ms bigint,prompt_text text,input_messages_json text,output_messages_json text,"
            "response_text text,error_text text,input_tokens bigint,output_tokens bigint,finish_reason text,"
            "provider_request_id text,provider_http_status bigint,cached_input_tokens bigint,total_tokens bigint,"
            "failure_class text,final_model text,fallback_count bigint,retry_scheduled_at text,recovery_attempt_count bigint,"
            "created_at text,started_at text,finished_at text,updated_at text,runtime_owner_id text,lease_heartbeat_at text);"
            "DROP TABLE IF EXISTS public.llm_call_events CASCADE; CREATE TABLE public.llm_call_events(id text PRIMARY KEY,call_id text,event_type text,status text,"
            "source text,requested_by text,parent_task_id text,payload_json text,created_at text,failure_class text,"
            "model text,attempt bigint,retry_after_ms bigint,from_model text,to_model text,fallback_count bigint);",
            url,
        )

        with tempfile.TemporaryDirectory(prefix='octo-rill-translate-') as tmp:
            tmp = pathlib.Path(tmp)
            cookies = {}
            for user in ('seed-user', 'seed-admin'):
                file = tmp / user
                subprocess.run(
                    [helper, '--postgres-url', url, '--user-id', user, '--cookie-file', file,
                     '--isolated-validation-copy'],
                    check=True,
                    stdout=subprocess.DEVNULL,
                )
                cookies[user] = file.read_text().strip()

            base = f'http://127.0.0.1:{args.port}'

            def post(path, body, user='seed-user', raw=None):
                data = (raw if raw is not None else json.dumps(body)).encode()
                headers = {'content-type': 'application/json'}
                if user:
                    headers['Cookie'] = cookies[user]
                request = urllib.request.Request(base + path, data=data, headers=headers, method='POST')
                try:
                    with urllib.request.urlopen(request, timeout=30) as response:
                        text = response.read().decode()
                        return response.status, response.headers.get('content-type', ''), text
                except urllib.error.HTTPError as error:
                    return error.code, error.headers.get('content-type', ''), error.read().decode()

            def post_json(path, body, user='seed-user'):
                status, _, text = post(path, body, user)
                return status, json.loads(text)

            def patch_json(path, body, user='seed-admin'):
                data = json.dumps(body).encode()
                request = urllib.request.Request(
                    base + path,
                    data=data,
                    headers={'content-type': 'application/json', 'Cookie': cookies[user]},
                    method='PATCH',
                )
                try:
                    with urllib.request.urlopen(request, timeout=30) as response:
                        return response.status, json.load(response)
                except urllib.error.HTTPError as error:
                    return error.code, json.load(error)

            def get_json(path, user='seed-admin'):
                request = urllib.request.Request(base + path, headers={'Cookie': cookies[user]})
                try:
                    with urllib.request.urlopen(request, timeout=10) as response:
                        return response.status, json.load(response)
                except urllib.error.HTTPError as error:
                    return error.code, json.load(error)

            start_server(True, tmp)

            for retired in (
                '/api/translate/release',
                '/api/translate/release/detail',
                '/api/translate/release/requests',
                '/api/translate/notification',
                '/api/translate/notification/detail',
                '/api/translate/notification/requests',
                '/translate/release',
                '/translate/notification',
            ):
                status, _, _ = post(retired, {}, user='seed-user')
                assert status == 404, (retired, status)

            code, body = post_json('/api/translate/requests', {
                'mode': 'async',
                'item': {
                    'producer_ref': 'test.retired',
                    'kind': 'release_detail',
                    'variant': 'detail_card',
                    'entity_id': '1',
                    'target_lang': 'zh-CN',
                    'max_wait_ms': 500,
                    'source_blocks': [{'slot': 'title', 'text': 'Release One'}],
                    'target_slots': ['title_zh'],
                },
            })
            assert code == 400 and body.get('code') == 'unsupported_content_kind', (code, body)

            code, body = post_json('/api/translate/requests', {
                'mode': 'async',
                'item': {
                    'producer_ref': 'test.unknown',
                    'kind': 'release_unknown',
                    'variant': 'feed_card',
                    'entity_id': '1',
                    'target_lang': 'zh-CN',
                    'max_wait_ms': 500,
                    'source_blocks': [{'slot': 'title', 'text': 'Release One'}],
                    'target_slots': ['title_zh'],
                },
            })
            assert code == 400 and body.get('code') == 'unsupported_content_kind', (code, body)

            code, body = post_json('/api/translate/requests', {
                'mode': 'async',
                'items': [
                    {
                        'producer_ref': 'test.retired',
                        'kind': 'release_detail',
                        'variant': 'feed_card',
                        'entity_id': '1',
                        'target_lang': 'zh-CN',
                        'max_wait_ms': 500,
                        'source_blocks': [{'slot': 'title', 'text': 'Release One'}],
                        'target_slots': ['title_zh'],
                    },
                    {
                        'producer_ref': 'test.smart',
                        'kind': 'release_smart',
                        'variant': 'feed_card',
                        'entity_id': '1',
                        'target_lang': 'zh-CN',
                        'max_wait_ms': 500,
                        'source_blocks': [{'slot': 'title', 'text': 'Release One'}],
                        'target_slots': ['title_zh'],
                    },
                ],
            })
            assert code == 400 and body.get('code') == 'unsupported_content_kind', (code, body)

            code, body = post_json('/api/translate/requests', {
                'mode': 'async',
                'item': {
                    'producer_ref': 'test.smart',
                    'kind': 'release_smart',
                    'variant': 'feed_card',
                    'entity_id': '1',
                    'target_lang': 'zh-CN',
                    'max_wait_ms': 500,
                    'source_blocks': [
                        {'slot': 'title', 'text': 'Release One'},
                        {'slot': 'body_markdown', 'text': '# Changes\n\n- Added thing'},
                    ],
                    'target_slots': ['title_zh', 'summary_md'],
                },
            })
            assert code == 202, (code, body)
            request_id = body['request_id']
            task_id = body['task_id']

            start_worker_server()
            assert wait_for_task(task_id) == 'succeeded', task_id
            code, result = get_json(f'/api/translate/requests/{request_id}', user='seed-user')
            assert code == 200, (code, result)
            assert result['status'] == 'completed', result
            assert result['result']['title_zh'] == '润色标题', result
            assert '润色摘要' in result['result']['summary_md'], result
            request_row = sql(
                f"SELECT kind || ':' || status FROM public.translation_requests WHERE id='{request_id}'",
                url,
            )
            assert request_row == 'release_smart:completed', request_row

            print(json.dumps({
                'unknown_kind_400': 'pass',
                'batch_retired_kind_400': 'pass',
                'smart_polish_task': 'pass',
            }))
    finally:
        while servers:
            stop_server()
        stub.shutdown()
        if os.environ.get('OCTORILL_KEEP_SEED_DB'):
            print('kept database:', name, flush=True)
        else:
            sql('DROP DATABASE ' + name + ' WITH (FORCE)')


if __name__ == '__main__':
    main()
