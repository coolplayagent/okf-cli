"""Replay recorded budget decisions without invoking a model or changing old results."""
import argparse
import hashlib
import json
from pathlib import Path
from agent_runtime import finalization_budget, payload_bytes

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('plan', type=Path)
parser.add_argument('output', type=Path)
parser.add_argument('--policy', choices=('functionality-first-v1', 'evidence-first-v1', 'legacy-v1'), default='functionality-first-v1')
args = parser.parse_args()
read = lambda p: json.loads(p.read_text(encoding='utf-8'))
config = read(args.plan / 'config.json') | {'budget_policy': args.policy}
protocol = read(args.plan / 'protocol.json')
tasks = {t['id']: t for t in protocol['tasks']}
rows = []
for path in sorted((args.plan / 'runs').glob('*/result.json')):
    result = read(path)
    limits = protocol['limits'] | tasks[result['task']].get('limits', {})
    for i, frame in enumerate(result['model_trace']):
        old = frame.get('host_budget', {})
        if not i or not old.get('final_only') or set(old.get('reasons', [])) - {'time_reserve', 'token_reserve', 'cli_calls', 'disclosed_bytes'}:
            continue
        previous = result['model_trace'][i - 1]
        if previous['exit_code'] != 0:
            continue
        usage = json.loads(previous['stdout'])['usage']
        messages = read(path.parent / frame['request'])['messages'][:-1]
        prior_messages = read(path.parent / previous['request'])['messages'][:-1]
        step = limits['cli_calls'] - old['remaining_cli_calls']
        state = {'disclosed_bytes': limits['disclosed_bytes'] - old['remaining_disclosed_bytes'],
                 'trace': result['trace'][:step],
                 'last_request_usage': {'input_tokens': usage['input_tokens'],
                                        'message_bytes': payload_bytes(prior_messages),
                                        'elapsed_seconds': previous['elapsed_seconds']}}
        new = finalization_budget(config, limits, state, messages, old['remaining_seconds'], old['remaining_tokens'], step)
        rows.append({'run': result['id'], 'request': i, 'result_sha256': hashlib.sha256(path.read_bytes()).hexdigest(),
                     'old': old, 'new': new})
report = {'model_calls': 0, 'description': 'Counterfactual decision replay only; does not prove a subsequent model call would succeed.',
          'decisions_checked': len(rows), 'retrieval_opportunities_restored': sum(not r['new']['final_only'] for r in rows), 'rows': rows}
args.output.parent.mkdir(parents=True, exist_ok=True)
args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
print(json.dumps({k: v for k, v in report.items() if k != 'rows'}))
