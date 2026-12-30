"""Exercise lexical retrieval across sync, edits, offline use and scan boundaries."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from jsonschema import Draft202012Validator
from agent_evaluation import command

root = Path(__file__).resolve().parents[1]
binary = Path(sys.argv[1]).resolve()
validator = Draft202012Validator(json.loads((root / 'schemas/response.schema.json').read_text(encoding='utf-8')))
calls = []
with tempfile.TemporaryDirectory(prefix='okf-lexical-workflow-') as temporary:
    work = Path(temporary)
    bundle = work / 'book'
    bundle.mkdir()
    env = dict(os.environ, OKF_HOME=str(work / 'home'))
    raw = '---\ntype: Playbook\ntitle: Credential recovery\n---\n刷新令牌失败时检查客户端凭据。\nCall refreshToken for expired credentials.\n'
    for i in range(256):
        (bundle / f'{i:03}.md').write_text('---\ntype: Note\n---\nBilling invoice archive.\n', encoding='utf-8')
    (bundle / 'services').mkdir()
    target = bundle / 'services/token.md'
    target.write_bytes(raw.encode())
    (bundle / 'plain.md').write_text('untypedmarker ordinary Markdown', encoding='utf-8')

    def run(*args, code=0):
        started = time.perf_counter()
        result = subprocess.run([str(binary), '--format', 'json', *args], cwd=work,
                                env=env, capture_output=True, timeout=60)
        response = json.loads(result.stdout)
        calls.append({'args': args, 'exit_code': result.returncode,
                      'elapsed_ms': (time.perf_counter() - started) * 1000, 'response': response})
        assert result.returncode == code, (args, result.stdout, result.stderr)
        assert not result.stderr, result.stderr
        validator.validate(response)
        return response

    def search(query, *args, code=0):
        return run('search', query, '--bundle', 'book', '--lexical', *args, code=code)

    run('bundle', 'add', 'book', '--path', str(bundle))
    missing = search('refresh_token', code=3)
    assert missing['data']['error']['code'] == 'INDEX_MISSING'
    generation = run('sync', 'book', '--max-scan', '1000')['data']['generation']
    partial = search('refresh_token', '--max-scan', '100', code=7)
    assert partial['page']['total'] is None
    assert not partial['data']['items']
    assert 'SCAN_LIMIT' in {d['code'] for d in partial['diagnostics']}
    complete = search('如何刷新令牌')
    item = complete['data']['items'][0]
    assert item['ref'] == '@book/services/token'
    assert item['generation'] == generation
    snippet = item['snippet']
    assert raw.encode()[snippet['byte_start']:snippet['byte_end']] == snippet['text'].encode()
    assert item['content_sha256'] == hashlib.sha256(raw.encode()).hexdigest()
    # Host retry policy must preserve the tokenizer's camel-case distinction.
    history = []
    packet = {'limits': {'max_scan_per_call': 1000}, 'as_of': '2030-01-01T00:00:00Z',
              'environments': {'test': {'bundles': ['book']}}}
    for query, expected in [('refreshtoken', []), ('refreshToken', ['@book/services/token'])]:
        call = {'operation': 'search', 'query': query, 'bundles': ['book']}
        argv = command(call, 'lexical-guided', packet, {'corpus': 'test'}, 65536, history)
        response = run(*argv[2:])
        assert [entry['ref'] for entry in response['data']['items']] == expected
        history.append({'tool': call, 'disclosed': True, 'exit_code': 0, 'stdout': json.dumps(response)})
    narrowed = search('refresh_token', '--dir', 'services')
    assert narrowed['data']['items'][0]['ref'] == item['ref']
    strict = run('search', '如何刷新令牌', '--bundle', 'book', '--full-text', '--max-scan', '1000')
    assert not strict['data']['items']
    assert not search('untypedmarker', '--max-scan', '1000')['data']['items']
    limited = search('refresh_token', '--max-scan', '1000', '--budget-bytes', '1', code=7)
    assert not limited['data']['items']
    assert 'RESULT_LIMIT' in {d['code'] for d in limited['diagnostics']}
    retry = next(n for n in limited['next'] if n.get('cursor') == limited['page']['next_cursor'])
    resumed = search('refresh_token', '--max-scan', str(retry['max_scan']), '--cursor', retry['cursor'])
    assert resumed['data']['items'][0]['ref'] == item['ref']
    # All ranked matches remain reachable, with no duplicate or missing references.
    first = search('invoice', '--limit', '100', '--budget-bytes', '65536', code=7)
    assert 'max_scan' not in next(n for n in first['next'] if n.get('cursor') == first['page']['next_cursor'])
    page = first
    references = []
    while True:
        references.extend(entry['ref'] for entry in page['data']['items'])
        if not page['page']['has_more']:
            break
        remaining = 256 - len(references)
        page = search('invoice', '--limit', '100', '--budget-bytes', '65536',
                      '--cursor', page['page']['next_cursor'], code=7 if remaining > 100 else 0)
    assert len(references) == len(set(references)) == 256
    assert page['page']['total'] == 256
    search('different', '--cursor', first['page']['next_cursor'], code=2)
    # Continuing ranked results and restarting an incomplete scan need different budgets.
    for query_args in [('context', '--query', 'invoice', '--lexical'), ('search', 'invoice', '--full-text')]:
        args = (*query_args, '--bundle', 'book', '--limit', '1')
        page = run(*args, '--max-scan', '100', code=7)
        continuation = next(n for n in page['next'] if n.get('cursor') == page['page']['next_cursor'])
        restart = next(n for n in page['next'] if n.get('restart'))
        assert restart['max_scan'] > continuation['max_scan']
        following = run(*args, '--max-scan', str(continuation['max_scan']), '--cursor', continuation['cursor'], code=7)
        assert following['data']['items'][0]['ref'] != page['data']['items'][0]['ref']
    old = run('read', item['ref'], '--indexed', '--generation', generation)
    assert old['data']['document']['text'] == raw
    updated = raw + 'New recovery marker: replacementmarker.\n'
    target.write_bytes(updated.encode())
    assert not search('replacementmarker', '--max-scan', '1000')['data']['items']
    assert run('read', item['ref'])['data']['document']['text'] == updated
    assert run('read', item['ref'], '--indexed', '--generation', generation)['data']['document']['text'] == raw
    next_generation = run('sync', 'book', '--max-scan', '1000')['data']['generation']
    assert next_generation != generation
    search('invoice', '--cursor', first['page']['next_cursor'], code=6)
    rejected = run('read', item['ref'], '--indexed', '--generation', generation, code=6)
    assert rejected['status'] == 'error'
    latest = search('replacementmarker', '--max-scan', '1000')['data']['items'][0]
    assert latest['generation'] == next_generation
    assert latest['content_sha256'] == hashlib.sha256(updated.encode()).hexdigest()
    bundle.rename(work / 'offline')
    offline = run('context', '--query', '如何刷新令牌', '--bundle', 'book', '--lexical', '--max-scan', '1000')
    assert offline['data']['items'][0]['generation'] == next_generation
    assert run('read', item['ref'], '--indexed', '--generation', next_generation)['data']['document']['text'] == updated
    assert not search('quantum entanglement', '--max-scan', '1000')['data']['items']
    excessive = search(' '.join(f'word{i}' for i in range(65)), code=2)
    assert excessive['status'] == 'error'

report = root / 'target/verification/lexical-workflow.json'
report.parent.mkdir(parents=True, exist_ok=True)
report.write_text(json.dumps({'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest(),
                              'concepts': 257, 'calls': calls}, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
print(f'Lexical workflow passed: {len(calls)} CLI calls, 257 concepts, sync/edit/offline/coverage/evidence')
