"""Exercise host budgeting through real CLI calls; no model calls."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from agent_evaluation import command
from agent_runtime import tool_capabilities

binary = Path(sys.argv[1]).resolve()
trace = []
packet = {'limits': {'max_scan_per_call': 1000}, 'as_of': '2030-01-01T00:00:00Z',
          'environments': {'test': {'bundles': ['book']}}}
with tempfile.TemporaryDirectory(prefix='okf-agent-budget-') as directory:
    work = Path(directory)
    source = work / 'source'
    source.mkdir()
    for i in range(5):
        (source / f'{i}.md').write_text(f'---\ntype: Note\ntitle: topic{i}\n---\n' + f'topic{i} evidence. ' * 500,
                                       encoding='utf-8')
    env = dict(os.environ, OKF_HOME=str(work / 'home'))
    def cli(args):
        result = subprocess.run([str(binary), *args], cwd=work, env=env, capture_output=True, timeout=60)
        assert not result.stderr, result.stderr
        return result
    assert cli(['bundle', 'add', 'book', '--path', str(source)]).returncode == 0
    remaining = 65536
    def invoke(call, code=0):
        global remaining
        args = command(call, 'lexical-guided', packet, {'corpus': 'test'}, remaining, trace)
        result = cli(args)
        assert result.returncode in ((0, 7) if code is None else (code,)), (args, result.stdout)
        response = json.loads(result.stdout)
        # Reserve and account for an evidence handle per returned snippet.
        handles = [{'evidence_id': f'e{i:04}', 'ref': item['ref'],
                    'byte_start': item['snippet']['byte_start'], 'byte_end': item['snippet']['byte_end']}
                   for i, item in enumerate(response.get('data', {}).get('items', [])) if 'snippet' in item]
        disclosed = len(result.stdout) + len(json.dumps({'evidence_handles': handles}, ensure_ascii=False).encode())
        assert disclosed <= remaining, (remaining, disclosed)
        remaining -= disclosed
        trace.append({'tool': call, 'arguments': args, 'disclosed': True,
                      'exit_code': result.returncode, 'stdout': result.stdout.decode('utf-8')})
        return response
    query = {'operation': 'search', 'query': 'topic0', 'bundles': ['book']}
    invoke(query, 3)
    assert tool_capabilities('lexical-guided', trace)['recovery']['consecutive_empty_searches'] == 0
    invoke({'operation': 'sync', 'bundle': 'book'})
    for i in range(5):
        result = invoke(query | {'query': f'topic{i}'})
        assert result['data']['items'][0]['ref'] == f'@book/{i}'
    assert tool_capabilities('lexical-guided', trace)['recovery']['consecutive_empty_searches'] == 0
    broad = invoke(query | {'query': 'evidence'}, code=None)
    assert broad['data']['items']
    for i in range(3):
        assert not invoke(query | {'query': f'absentmarker{i}'})['data']['items']
    assert 'search' in tool_capabilities('lexical-guided', trace)['operations']
    assert not invoke(query | {'query': 'fourthabsentmarker'})['data']['items']
    assert 'read' in tool_capabilities('lexical-guided', trace)['operations']

print(f'Agent budget workflow passed: {len(trace)} CLI calls, five productive searches, missing-index recovery, continued search after empty results; {65536 - remaining} disclosed bytes')
