"""Offline regression checks for Agent isolation, accounting, evidence and scoring."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import agent_evaluation as agent
import score_agent_evaluation as score


def fake_adapter():
    request = json.load(sys.stdin)
    assert 'required_claims' not in json.dumps(request)
    assert 'grading.json' not in json.dumps(request)
    previous = [m for m in request['messages'] if m['role'] == 'tool']
    if previous and 'rejected' in previous[-1]['content'] and len(previous) == 1 and not request.get('final_only'):
        action = {'tool': {'operation': 'search', 'query': 'token', 'bundles': ['book']}}
    elif (previous and 'rejected' in previous[-1]['content']) or (request.get('final_only') and (not previous or 'response' not in previous[-1]['content'])):
        action = {'final': {'answer': 'Insufficient disclosed evidence; requested facts remain unknown.', 'citations': []}}
    elif not previous or ('--budget-adapter' in sys.argv and (not request.get('final_only') or '--ignore-final' in sys.argv)):
        action = {'tool': {'operation': 'search', 'query': 'checkout', 'bundles': ['book']}}
    else:
        response = previous[-1]['content']['response']
        citations = []
        for item in response['data']['items']:
            snippet = item['snippet']
            citations.append({k: item[k] for k in ('ref', 'content_sha256', 'generation')} |
                             {k: snippet[k] for k in ('byte_start', 'byte_end', 'text')})
        action = {'final': {'answer': 'A valid token and reused idempotency_key are required.', 'citations': citations}}
        if request.get('citation_mode') == 'evidence-id-v1':
            action['final']['citations'] = [{'evidence_id': h['evidence_id'], 'quote': None}
                                            for h in previous[-1]['content']['evidence_handles']]
    usage = {'input_tokens': 100, 'output_tokens': 20, 'cost': 0.01}
    if '--budget-adapter' in sys.argv:
        usage.update(input_tokens=18000, output_tokens=100)
    if request.get('billing_mode') == 'subscription':
        usage.update(cost=None, cost_reason='offline simulated subscription')
    json.dump({'action': action, 'usage': usage}, sys.stdout)


class HostChecks(unittest.TestCase):
    def setUp(self):
        self.packet = {'limits': {'max_scan_per_call': 1000, 'candidate_rows_per_call': 10000},
                       'as_of': '2030-01-01T00:00:00Z',
                       'environments': {'single': {'bundles': ['book']}}}
        self.task = {'corpus': 'single'}

    def call(self, tool, arm='candidate-context'):
        return agent.command(tool, arm, self.packet, self.task, 4096)

    def test_no_shell_or_hidden_fields(self):
        for tool in ({'operation': 'sync'}, {'operation': 'read', 'reference': 'grading.json'},
                     {'operation': 'read', 'reference': '@book/../grading'},
                     {'operation': 'discover', 'home': '/secret'},
                     {'operation': 'search', 'query': '--home', 'bundles': ['book']},
                     {'operation': 'search', 'query': 'x', 'bundles': ['other']}):
            with self.assertRaises(ValueError):
                self.call(tool)

    def test_strategy_and_budget(self):
        tool = {'operation': 'search', 'query': 'checkout', 'bundles': ['book']}
        self.task['limits'] = {'max_scan_per_call': 1}
        args = self.call(tool)
        self.assertEqual(args[args.index('--max-scan') + 1], '1')
        self.assertIn('--candidate-budget', args)
        self.assertNotIn('--candidate-budget', self.call(tool, 'indexed-context'))
        self.assertNotIn('--content', self.call(tool, 'metadata-read'))
        with self.assertRaises(ValueError):
            self.call(tool, 'browse-read')

    def test_indexed_recovery_requires_matching_disclosed_scan_limit(self):
        tool = {'operation': 'search', 'query': 'needle', 'bundles': ['book'], 'search_mode': 'candidate'}
        event = {'tool': {k: v for k, v in tool.items() if k != 'search_mode'},
                 'disclosed': True, 'exit_code': 7,
                 'stdout': json.dumps({'diagnostics': [{'code': 'SCAN_LIMIT'}]})}
        def command(arm, trace):
            return agent.command(tool, arm, self.packet, self.task, 4096, trace)
        self.assertIn('--candidate-budget', command('indexed-recovery', [event]))
        for arm in ('indexed-context', 'candidate-context', 'metadata-read'):
            with self.assertRaises(ValueError):
                command(arm, [event])
        for trace in ([], [event | {'disclosed': False}], [event | {'exit_code': 0}],
                      [event | {'tool': event['tool'] | {'query': 'other'}}],
                      [event | {'stdout': json.dumps({'diagnostics': [{'code': 'INDEX_MISSING'}]})}]):
            with self.assertRaises(ValueError):
                command('indexed-recovery', trace)
        with self.assertRaises(ValueError):
            self.call(tool, 'browse-read')

    def test_indexed_read_cannot_go_live(self):
        with self.assertRaises(ValueError):
            self.call({'operation': 'read', 'reference': '@book/auth'})
        self.assertIn('--indexed', self.call({'operation': 'read', 'reference': '@book/auth', 'generation': 'abc'}))

    def test_inventory_fallback_is_a_separate_live_strategy(self):
        browse = {'operation': 'browse', 'reference': '@book'}
        self.assertIn('browse', self.call(browse, 'metadata-explore'))
        for arm in ('metadata-read', 'indexed-context', 'candidate-context'):
            with self.assertRaises(ValueError):
                self.call(browse, arm)
        search = self.call({'operation': 'search', 'query': 'queue', 'bundles': ['book']}, 'metadata-explore')
        self.assertIn('search', search)
        self.assertNotIn('--content', search)
        self.assertNotIn('--candidate-budget', search)
        self.assertNotIn('--indexed', self.call({'operation': 'read', 'reference': '@book/auth'}, 'metadata-explore'))

    def test_citation_requires_disclosure(self):
        self.assertEqual(agent.validate_final({'answer': 'x', 'citations': [{'ref': '@book/auth'}]}, []), [False])

    def test_read_evidence_accepts_markdown_filename_references(self):
        import hashlib
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / 'sources/book/auth.md'
            source.parent.mkdir(parents=True)
            raw = '---\ntype: Note\n---\n认证证据\n'
            source.write_bytes(raw.encode('utf-8'))
            digest = hashlib.sha256(raw.encode('utf-8')).hexdigest()
            grading = {'source_hashes': {'single': {'@book/auth': digest}}}
            for generation in (None, 'snapshot-generation'):
                response = {'data': {'document': {'path': 'auth.md', 'content_sha256': digest,
                            'byte_start': 0, 'byte_end': len(raw.encode('utf-8')),
                            'text': raw, 'generation': generation}}}
                expected = agent.evidence(response, 'single', grading, {'cwd': str(root)}, '@book/auth')
                self.assertEqual(agent.evidence(response, 'single', grading,
                                               {'cwd': str(root)}, '@book/auth.md'), expected)
                self.assertEqual(expected[0]['ref'], '@book/auth')
                for patch in ({'text': raw + 'invented'}, {'content_sha256': '0' * 64}):
                    broken = {'data': {'document': response['data']['document'] | patch}}
                    with self.assertRaises(ValueError):
                        agent.evidence(broken, 'single', grading, {'cwd': str(root)}, '@book/auth.md')

    def test_config_requires_cost_and_model(self):
        with self.assertRaises(ValueError):
            agent.validate_config({})

    def test_archive_requires_frozen_corpus_before_writing_output(self):
        import zipfile
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            plan = root / 'plan'
            project = plan / 'project'
            source = project / 'sources/book/note.md'
            source.parent.mkdir(parents=True)
            raw = b'---\ntype: Note\n---\nevidence\n'
            source.write_bytes(raw)
            agent.write(plan / 'prepared/tasks.json', {
                'tasks': [], 'environments': {'single': {'cwd': str(project)}}})
            agent.write(plan / 'prepared/grading.json', {
                'source_hashes': {'single': {'@book/note': agent.sha(source)}}})
            agent.write(plan / 'prepared/manifest.json', {})
            agent.write(plan / 'manifest.json', {'files': {
                f'prepared/{name}.json': agent.sha(plan / f'prepared/{name}.json')
                for name in ('tasks', 'grading', 'manifest')}})
            complete = root / 'complete.zip'
            agent.archive(argparse.Namespace(plan=plan, output=complete))
            with zipfile.ZipFile(complete) as archive:
                name = 'corpora/single/book/note.md'
                self.assertEqual(archive.read(name), raw)
                self.assertEqual(json.loads(archive.read('SHA256SUMS.json'))[name], agent.sha(source))
            source.rename(root / 'saved-note.md')
            output = root / 'audit.zip'
            with self.assertRaisesRegex(ValueError, 'source inventory'):
                agent.archive(argparse.Namespace(plan=plan, output=output))
            self.assertFalse(output.exists())
            (root / 'saved-note.md').rename(source)
            source.write_bytes(raw + b'changed')
            with self.assertRaisesRegex(ValueError, 'source changed'):
                agent.archive(argparse.Namespace(plan=plan, output=output))
            self.assertFalse(output.exists())
            source.write_bytes(raw)
            extra = source.with_name('extra.md')
            extra.write_bytes(raw)
            with self.assertRaisesRegex(ValueError, 'source changed'):
                agent.archive(argparse.Namespace(plan=plan, output=output))
            self.assertFalse(output.exists())

    def test_reject_nonfinite_budgets(self):
        for value in (float('nan'), float('inf'), -1, 0, True):
            with self.assertRaises(ValueError):
                agent.positive(value, 'cost')

    def test_filters_cannot_override_budget(self):
        for key in ('max-scan', 'candidate-budget', 'as-of', 'home'):
            with self.assertRaises(ValueError):
                self.call({'operation': 'search', 'query': 'x', 'bundles': ['book'], 'filters': {key: '1'}})


def integration(binary):
    with tempfile.TemporaryDirectory(prefix='okf-agent-run-') as temporary:
        root = Path(temporary)
        protocol = agent.read(agent.ROOT / 'fixtures/evaluation/agent-tasks.json')
        protocol['tasks'] = protocol['tasks'][:1]
        protocol['arms'] = ['indexed-context', 'candidate-context']
        agent.write(root / 'protocol.json', protocol)
        config = {'provider': 'offline-test', 'model': 'scripted-test-double',
                  'model_revision': 'test-v1', 'price_date': 'not applicable: synthetic costs',
                  'currency': 'TEST', 'total_cost_limit': 2, 'request_cost_limit': 0.02,
                  'run_token_limit': 1000, 'request_output_token_limit': 100, 'repeats': 3,
                  'sampling': {'temperature': 0}, 'skill_context': 'entry',
                  'adapter': [sys.executable, str(Path(__file__).resolve()), '--fake-adapter']}
        agent.write(root / 'config.json', config)
        directory = root / 'plan'
        args = argparse.Namespace(config=root / 'config.json', protocol=root / 'protocol.json',
                                  output=directory, binary=binary, skill=agent.ROOT / 'skills/okf-cli')
        agent.plan(args)
        frozen_binary = Path(agent.read(directory / 'prepared/tasks.json')['binary'])
        assert frozen_binary.parent == (directory / 'binary').resolve()
        assert agent.sha(frozen_binary) == agent.sha(binary)
        assert not (directory / 'ledger.json').exists(), 'plan must not invoke adapter'
        agent.run(argparse.Namespace(plan=directory))
        results = sorted((directory / 'runs').glob('*/result.json'))
        assert len(results) == 6
        for path in results:
            result = agent.read(path)
            assert result['status'] == 'answered', result
            assert result['citation_checks'] == [True, True], result
            assert result['tokens'] == 240
            assert result['disclosed_bytes'] > 0
            assert result['citation_mode'] == 'evidence-id-v1'
            assert 'evidence_id' in result['submitted_final']['citations'][0]
            assert result['usage_breakdown']['input_tokens'] == 200
            assert not result['model_trace'][-1]['host_budget']['final_only'], 'small observed token usage must not be replaced by raw byte counts'
            assert result['model_trace'][-1]['host_budget']['forecast_policy'] == 'functionality-first-v1'
            request = agent.read(path.parent / 'request-00.json')
            assert set(request['messages'][0]['content']['skill']) == {'SKILL.md'}
        config['skill_context'] = 'full'
        assert abs(agent.read(directory / 'ledger.json')['cost'] - 0.12) < 1e-9
        try:
            agent.run(argparse.Namespace(plan=directory))
            raise AssertionError('must reject paid-plan rerun')
        except FileExistsError:
            pass
        grading = root / 'grades.json'
        score.worksheet(directory, grading)
        report = root / 'report.json'
        score.report(directory, grading, report)
        assert not agent.read(report)['complete'], 'ungraded answers cannot pass'
        grades = agent.read(grading)
        for row in grades['rows']:
            row['reviewer'] = 'offline-test-only'
            row['citation_supported'] = [True for _ in row['citation_supported']]
            row['dimensions'] = {k: 'pass' for k in score.DIMENSIONS}
            for claim in row['required_claims']:
                claim['grade'] = 'correct'
            row['assertions'] = [{'text': 'Valid token required', 'supported': True},
                                 {'text': 'Reuse idempotency_key', 'supported': True}]
        agent.write(grading, grades)
        score.report(directory, grading, report)
        summary = agent.read(report)
        assert summary['complete'] and all(r['success'] for r in summary['runs'])
        assert summary['paired_comparisons'][0]['scored_pairs'] == 3
        assert summary['all_task_summary']['candidate-context']['usage_breakdown']['input_tokens'] == 600
        assert summary['all_task_summary']['candidate-context']['model_calls'] == 6
        assert summary['all_task_summary']['candidate-context']['request_payload_bytes']['history_bytes'] > 0
        # A failed/unknown call must not produce a numeric total or paired delta.
        original_result = results[0].read_bytes()
        unknown = agent.read(results[0])
        unknown['usage_complete'] = False
        agent.write(results[0], unknown)
        unknown_grade = next(row for row in grades['rows'] if row['id'] == unknown['id'])
        unknown_grade['result_sha256'] = agent.sha(results[0])
        agent.write(grading, grades)
        score.report(directory, grading, report)
        incomplete = agent.read(report)
        assert incomplete['all_task_summary'][unknown['arm']]['tokens'] is None
        assert incomplete['all_task_summary'][unknown['arm']]['known_tokens'] == 720
        assert incomplete['paired_comparisons'][0]['right_minus_left_mean_tokens'] is None
        assert next(r for r in incomplete['runs'] if r['id'] == unknown['id'])['tokens'] is None
        results[0].write_bytes(original_result)
        unknown_grade['result_sha256'] = agent.sha(results[0])
        agent.write(grading, grades)
        # Audit sidecars are checked against exact result bytes and disclosed ranges.
        from agent_citation_audit import audit
        audit_path = root / 'citation-audit.json'
        audit(directory, audit_path)
        score.report(directory, grading, report, audit_path)
        assert agent.read(report)['citation_policy'] == 'contained-bytes-v1'
        sidecar = agent.read(audit_path)
        sidecar['rows'][0]['checks'][0] = False
        agent.write(audit_path, sidecar)
        try:
            score.report(directory, grading, report, audit_path)
            raise AssertionError('tampered citation audit must be rejected')
        except ValueError:
            pass
        # Even maliciously optimistic human grades cannot turn an empty answer into success.
        changed = agent.read(results[0])
        changed['final']['answer'] = ''
        agent.write(results[0], changed)
        try:
            score.report(directory, grading, report)
            raise AssertionError('changed result must invalidate grading')
        except ValueError:
            pass

        # Exercise the new protocol's preparation and blind packet, not just v1.
        v2 = root / 'v2'
        agent.prepare(binary, v2, agent.ROOT / 'fixtures/evaluation/agent-tasks-v2.json')
        blind = agent.read(v2 / 'tasks.json')
        assert len(blind['tasks']) == 11
        assert 'corpora' not in blind
        assert 'required_claims' not in json.dumps(blind)
        assert sum(len(t.get('arms', blind['arms'])) for t in blind['tasks']) * 3 == 114
        assert all('???' not in t['prompt'] for t in blind['tasks'])

        # Execute both phases of the recovery against a real generation-pinned index.
        import os
        edge_task = next(t for t in blind['tasks'] if t['id'] == 'tight-late-evidence')
        edge = blind['environments']['edge']
        search = {'operation': 'search', 'query': 'late_marker', 'bundles': ['edge']}
        first = subprocess.run([str(binary), *agent.command(search, 'indexed-recovery', blind, edge_task, 4096)],
                               cwd=edge['cwd'], env=dict(os.environ, OKF_HOME=edge['OKF_HOME']),
                               capture_output=True, text=True, encoding='utf-8', check=False)
        assert first.returncode == 7 and 'SCAN_LIMIT' in first.stdout
        trace = [{'tool': search, 'stdout': first.stdout, 'exit_code': 7, 'disclosed': True}]
        second = subprocess.run([str(binary), *agent.command(search | {'search_mode': 'candidate'},
                                'indexed-recovery', blind, edge_task, 4096, trace)],
                                cwd=edge['cwd'], env=dict(os.environ, OKF_HOME=edge['OKF_HOME']),
                                capture_output=True, text=True, encoding='utf-8', check=True)
        assert 'replay_queue' in second.stdout
        assert json.loads(second.stdout)['budget']['indexed_documents_scanned'] == 1

        # A review adds one model call, not a CLI call, and runs only once.
        config['answer_review'] = True
        config['run_token_limit'] = 100000
        agent.write(root / 'config.json', config)
        args.output = root / 'review'
        agent.plan(args)
        agent.run(argparse.Namespace(plan=args.output))
        for path in (args.output / 'runs').glob('*/result.json'):
            result = agent.read(path)
            assert result['status'] == 'answered' and result['answer_review']['draft']
            assert len(result['trace']) == 1 and len(result['model_trace']) == 3
            assert result['tokens'] == 360
        config['answer_review'] = False
        config['run_token_limit'] = 1000

        config['adapter'][-1] = '--broken-adapter'
        agent.write(root / 'config.json', config)
        args.output = root / 'broken'
        agent.plan(args)
        agent.run(argparse.Namespace(plan=args.output))
        ledger = agent.read(args.output / 'ledger.json')
        assert ledger['halted'] and ledger['model_calls'] == 1
        assert ledger['reserved_or_unknown_cost'] == config['request_cost_limit']
        config['adapter'][-1] = '--fake-adapter'
        for row in grades['rows']:
            if row['id'] == changed['id']:
                row['result_sha256'] = agent.sha(results[0])
        agent.write(grading, grades)
        score.report(directory, grading, report)
        assert changed['id'] in agent.read(report)['failure_cases']

        # Real CLI read responses have no ref field: the host must retain the requested ref.
        prepared = directory / 'prepared'
        packet = agent.read(prepared / 'tasks.json')
        environment = packet['environments']['single']
        import os
        for reference in ('@book/auth', '@book/auth.md'):
            raw = subprocess.check_output([str(binary), '--format', 'json', 'read', reference],
                                         cwd=environment['cwd'], env=dict(os.environ, OKF_HOME=environment['OKF_HOME']))
            ev = agent.evidence(json.loads(raw), 'single', agent.read(prepared / 'grading.json'), environment, reference)
            assert len(ev) == 1 and ev[0]['generation'] is None and ev[0]['ref'] == '@book/auth'
            raw_indexed = subprocess.check_output([str(binary), '--format', 'json', 'read', reference, '--indexed'],
                                                  cwd=environment['cwd'], env=dict(os.environ, OKF_HOME=environment['OKF_HOME']))
            indexed_ev = agent.evidence(json.loads(raw_indexed), 'single', agent.read(prepared / 'grading.json'), environment, reference)
            assert indexed_ev and indexed_ev[0]['generation'] and indexed_ev[0]['ref'] == '@book/auth', indexed_ev
        broken = json.loads(raw)
        broken['data']['document']['text'] += 'invented'
        try:
            agent.evidence(broken, 'single', agent.read(prepared / 'grading.json'), environment, '@book/auth')
            raise AssertionError('forged bytes must fail')
        except ValueError:
            pass

        # Cost reservation stops later sessions before the adapter is called again.
        config['total_cost_limit'] = config['request_cost_limit']
        agent.write(root / 'config.json', config)
        args.output = root / 'limited'
        agent.plan(args)
        agent.run(argparse.Namespace(plan=args.output))
        assert agent.read(args.output / 'ledger.json')['model_calls'] == 1
        assert any(agent.read(p)['status'] == 'not_run_cost_limit' for p in (args.output / 'runs').glob('*/result.json'))

        # Oversized CLI output remains in the audit trace but is never model evidence.
        config['total_cost_limit'] = 2
        agent.write(root / 'config.json', config)
        protocol['limits']['disclosed_bytes'] = 1
        agent.write(root / 'protocol.json', protocol)
        args.output = root / 'disclosure'
        agent.plan(args)
        agent.run(argparse.Namespace(plan=args.output))
        attempted = [agent.read(p) for p in (args.output / 'runs').glob('*/result.json') if agent.read(p)['trace']]
        assert len(attempted) == 6 and all(r['status'] == 'answered' for r in attempted)
        assert all(not r['final']['citations'] for r in attempted)
        assert all(not r['model_trace'][-1]['host_budget']['final_only'] for r in attempted)
        assert all(len(r['trace']) == 2 for r in attempted), 'oversized responses must permit another retrieval attempt'
        assert not attempted[0]['trace'][0]['disclosed']
        assert attempted[0]['disclosed_bytes'] == 0 and not attempted[0]['disclosed_evidence']
        agent.archive(argparse.Namespace(plan=directory, output=root / 'audit.zip'))
        import zipfile
        with zipfile.ZipFile(root / 'audit.zip') as archive:
            checksums = json.loads(archive.read('SHA256SUMS.json'))
            import hashlib
            assert all(hashlib.sha256(archive.read(name)).hexdigest() == digest for name, digest in checksums.items())
            assert not any('content.sqlite' in name for name in archive.namelist())
        source = Path(environment['cwd']) / 'sources/book/auth.md'
        saved = root / 'saved-auth.md'
        source.rename(saved)
        incomplete_archive = root / 'missing-source.zip'
        try:
            with unittest.TestCase().assertRaisesRegex(ValueError, 'source inventory'):
                agent.archive(argparse.Namespace(plan=directory, output=incomplete_archive))
            assert not incomplete_archive.exists()
        finally:
            saved.rename(source)
        protocol['limits']['disclosed_bytes'] = 65536
        agent.write(root / 'protocol.json', protocol)
        # Fake output is 20 tokens: subscription output hints must not reject it.
        config.update(billing_mode='subscription', token_limit_mode='observed', request_output_token_limit=1,
                      total_cost_limit=None, request_cost_limit=None, total_token_limit=10000,
                      max_model_calls=30, execution_shards=3, continue_after_timeout=True)
        agent.write(root / 'config.json', config)
        args.output = root / 'sharded'
        agent.plan(args)
        try:
            agent.collect(argparse.Namespace(plan=args.output))
            raise AssertionError('cannot collect incomplete shards')
        except ValueError:
            pass
        processes = [subprocess.Popen([sys.executable, str(agent.ROOT / 'scripts/agent_evaluation.py'),
                                       'run', str(args.output), '--shard', str(i)],
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE) for i in range(3)]
        for process in processes:
            stdout, stderr = process.communicate(timeout=90)
            assert process.returncode == 0, (stdout, stderr)
        agent.collect(argparse.Namespace(plan=args.output))
        ledger = agent.read(args.output / 'ledger.json')
        assert ledger['model_calls'] == 12 and ledger['tokens'] == 1440
        assert ledger['cost'] is None and ledger['usage_complete']
        assert len(list((args.output / 'runs').glob('*/result.json'))) == 6
        try:
            agent.run(argparse.Namespace(plan=args.output, shard=0))
            raise AssertionError('must reject duplicate shard execution')
        except FileExistsError:
            pass
        config.update(execution_shards=1)
        config['adapter'][-1] = '--timeout-adapter'
        agent.write(root / 'config.json', config)
        args.output = root / 'timeouts'
        agent.plan(args)
        agent.run(argparse.Namespace(plan=args.output))
        ledger = agent.read(args.output / 'ledger.json')
        assert ledger['model_calls'] == ledger['unknown_usage_calls'] == 6
        assert not ledger['halted'] and not ledger['usage_complete']
        assert all(agent.read(p)['status'] == 'model_timeout' for p in (args.output / 'runs').glob('*/result.json'))
        config['adapter'][-1] = '--fake-adapter'
        config['run_token_limit'] = 100
        agent.write(root / 'config.json', config)
        args.output = root / 'observed-limit'
        agent.plan(args)
        agent.run(argparse.Namespace(plan=args.output))
        ledger = agent.read(args.output / 'ledger.json')
        assert ledger['tokens'] == 720 and ledger['usage_complete'] and not ledger['halted']
        assert all(agent.read(p)['status'] == 'run_budget_exhausted' for p in (args.output / 'runs').glob('*/result.json'))
        # A tool-hungry model must get a final-only opportunity before spending the reserve.
        config.update(run_token_limit=100000, request_output_token_limit=1000, budget_policy='evidence-first-v1',
                      total_token_limit=1000000, max_model_calls=100,
                      repeats=1, evaluation_kind='smoke', answer_review=True)
        config['adapter'][-1] = '--budget-adapter'
        protocol['arms'] = ['candidate-context']
        agent.write(root / 'protocol.json', protocol)
        agent.write(root / 'config.json', config)
        args.output = root / 'final-reserve'
        agent.plan(args)
        agent.run(argparse.Namespace(plan=args.output))
        result = agent.read(args.output / 'runs/run-0001/result.json')
        assert result['status'] == 'answered' and result['tokens'] <= 100000, result
        assert 'token_reserve' in result['model_trace'][-1]['host_budget']['reasons']
        assert all(result['citation_checks']) and len(result['trace']) >= 2
        assert not result['model_trace'][0]['host_budget']['final_only']
        assert 'answer_review' not in result, 'forced finalization must not spend an extra review call'
        config['adapter'].append('--ignore-final')
        agent.write(root / 'config.json', config)
        args.output = root / 'final-violation'
        agent.plan(args)
        agent.run(argparse.Namespace(plan=args.output))
        result = agent.read(args.output / 'runs/run-0001/result.json')
        assert result['status'] == 'finalization_violation'
        assert len(result['trace']) == len(result['model_trace']) - 1, 'final-only tool must not execute'
        config['adapter'] = config['adapter'][:-2] + ['--fake-adapter']
        config['citation_mode'] = 'raw-v1'
        agent.write(root / 'config.json', config)
        args.output = root / 'raw-compatibility'
        agent.plan(args)
        agent.run(argparse.Namespace(plan=args.output))
        result = agent.read(args.output / 'runs/run-0001/result.json')
        assert result['status'] == 'answered' and all(result['citation_checks'])
        assert 'ref' in result['submitted_final']['citations'][0]
    print('Agent evaluation integration passed: six sessions, paired grading, evidence and cost limits (no model calls)')


if __name__ == '__main__':
    if '--fake-adapter' in sys.argv or '--budget-adapter' in sys.argv:
        fake_adapter()
    elif '--broken-adapter' in sys.argv:
        print('{}')
    elif '--timeout-adapter' in sys.argv:
        print(json.dumps({'timeout': True}), file=sys.stderr)
        sys.exit(1)
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('binary', type=Path)
        args = parser.parse_args()
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(HostChecks)
        if not unittest.TextTestRunner().run(suite).wasSuccessful():
            sys.exit(1)
        integration(args.binary.resolve())
