"""Compare strict substring and BM25 retrieval with identical corpus and budgets.

Accepts --dataset with documents {path: raw} and tasks [{id, query, evidence: [path]}].
The shipped fixture is synthetic. This measures retrieval, not generated answers.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import subprocess
import tempfile
import time

from jsonschema import Draft202012Validator

ROOT = Path(__file__).resolve().parents[1]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def evaluate(binary, dataset):
    validator = Draft202012Validator(json.loads((ROOT / 'schemas/response.schema.json').read_text(encoding='utf-8')))
    rows, calls = [], []
    with tempfile.TemporaryDirectory(prefix='okf-lexical-') as temporary:
        work = Path(temporary)
        bundle = work / 'book'
        bundle.mkdir()
        env = dict(os.environ, OKF_HOME=str(work / 'home'))
        for name, raw in dataset['documents'].items():
            path = PurePosixPath(name)
            require(not path.is_absolute() and '..' not in path.parts and ':' not in name and '\\' not in name, 'unsafe fixture path')
            target = bundle / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(raw.encode('utf-8'))

        def run(*args):
            started = time.perf_counter()
            process = subprocess.run([str(binary), '--format', 'json', *args], cwd=work, env=env,
                                     capture_output=True, timeout=60)
            elapsed = (time.perf_counter() - started) * 1000
            require(process.returncode in (0, 7), (args, process.stdout, process.stderr))
            response = json.loads(process.stdout)
            validator.validate(response)
            calls.append({'args': args, 'exit_code': process.returncode, 'elapsed_ms': elapsed, 'response': response})
            return response, elapsed

        info, _ = run('build-info')
        run('bundle', 'add', 'book', '--path', str(bundle))
        run('sync', 'book', '--max-scan', '10000')
        # Both strategies must succeed against the same offline snapshot.
        bundle.rename(work / 'offline')
        for task in dataset['tasks']:
            expected = set(task['evidence'])
            require(expected <= dataset['documents'].keys(), 'unknown expected path')
            for strategy, flags in [('strict', ['--full-text']), ('bm25', ['--lexical'])]:
                response, elapsed = run('search', task['query'], '--bundle', 'book', *flags,
                                        '--limit', '5', '--max-scan', '1000', '--budget-bytes', '16384')
                require(response['page']['total'] is not None, 'benchmark corpus exceeds scan budget')
                items = response['data']['items']
                paths = [item['snippet']['path'] for item in items]
                for item in items:
                    snippet = item['snippet']
                    raw = dataset['documents'][snippet['path']].encode('utf-8')
                    require(raw[snippet['byte_start']:snippet['byte_end']] == snippet['text'].encode('utf-8'), 'excerpt mismatch')
                    require(hashlib.sha256(raw).hexdigest() == item['content_sha256'], 'hash mismatch')
                    require(item['generation'] == response['data']['generation'], 'generation mismatch')
                rows.append({'task': task['id'], 'strategy': strategy, 'paths': paths,
                             'recall_at_5': len(expected.intersection(paths)) / len(expected) if expected else None,
                             'reciprocal_rank': next((1 / (i + 1) for i, p in enumerate(paths) if p in expected), 0) if expected else None,
                             'negative_empty': not paths if not expected else None,
                             'elapsed_ms': elapsed})
        summary = {}
        for strategy in ('strict', 'bm25'):
            positive = [r for r in rows if r['strategy'] == strategy and r['recall_at_5'] is not None]
            negative = [r for r in rows if r['strategy'] == strategy and r['negative_empty'] is not None]
            summary[strategy] = {
                'positive_queries': len(positive), 'negative_queries': len(negative),
                'recall_at_5': sum(r['recall_at_5'] for r in positive) / max(1, len(positive)),
                'mrr_at_5': sum(r['reciprocal_rank'] for r in positive) / max(1, len(positive)),
                'negative_empty_rate': sum(r['negative_empty'] for r in negative) / max(1, len(negative)),
            }
    return {'description': dataset.get('description'), 'build_info': info['data'],
            'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest(),
            'summary': summary, 'rows': rows, 'calls': calls}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--dataset', type=Path, default=ROOT / 'fixtures/evaluation/lexical.json')
    parser.add_argument('--require-no-regression', action='store_true', help='Require per-query recall and negative empty results at least as good as strict retrieval')
    args = parser.parse_args()
    report = evaluate(args.binary.resolve(), json.loads(args.dataset.read_text(encoding='utf-8')))
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
    print(json.dumps(report['summary']))
    if args.require_no_regression:
        for strict, lexical in zip(report['rows'][::2], report['rows'][1::2]):
            require(strict['task'] == lexical['task'], 'comparison order mismatch')
            if strict['recall_at_5'] is not None:
                require(lexical['recall_at_5'] >= strict['recall_at_5'], f"recall regression: {strict['task']}")
            elif strict['negative_empty']:
                require(lexical['negative_empty'], f"negative regression: {strict['task']}")
    if args.dataset.resolve() == (ROOT / 'fixtures/evaluation/lexical.json').resolve():
        require(report['summary']['bm25']['recall_at_5'] == 1, 'lexical evidence regression')
        require(report['summary']['bm25']['negative_empty_rate'] == 1, 'lexical negative regression')
        require(report['summary']['bm25']['recall_at_5'] > report['summary']['strict']['recall_at_5'], 'no improvement over strict baseline')
