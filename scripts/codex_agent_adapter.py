"""Subscription Codex adapter. Fresh tool-disabled process for each host action.

Uses the public CLI login, never extracts credentials or calls private endpoints.
The catalog is a frozen copy of the local catalog with native tool capabilities
removed. Token limits are observed stop thresholds, not provider-enforced caps.
"""
import argparse
import copy
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from agent_process import run_process

DISABLED = ('shell_tool', 'apps', 'plugins', 'remote_plugin', 'browser_use',
            'browser_use_external', 'in_app_browser', 'image_generation', 'view_image',
            'multi_agent', 'multi_agent_v2', 'hooks', 'memories', 'goals',
            'skill_search', 'tool_suggest', 'sleep_tool', 'current_time_reminder')
def obj(properties):
    return {'type': 'object', 'properties': properties, 'required': list(properties), 'additionalProperties': False}


STRING = {'type': 'string'}
NULLABLE_STRING = {'type': ['string', 'null']}
FILTERS = obj({k: NULLABLE_STRING for k in ('dir', 'type', 'tag', 'status', 'trust', 'expiry')})
CITATION = obj({'ref': STRING, 'content_sha256': STRING, 'generation': NULLABLE_STRING,
                'byte_start': {'type': 'integer'}, 'byte_end': {'type': 'integer'}, 'text': STRING})
TOOL_SCHEMAS = [obj({'operation': {'type': 'string', 'enum': ['discover']}}),
                obj({'operation': {'type': 'string', 'enum': ['browse']}, 'reference': STRING, 'cursor': NULLABLE_STRING}),
                obj({'operation': {'type': 'string', 'enum': ['read']}, 'reference': STRING, 'cursor': NULLABLE_STRING, 'generation': NULLABLE_STRING}),
                obj({'operation': {'type': 'string', 'enum': ['search']}, 'query': STRING,
                     'bundles': {'type': 'array', 'items': STRING}, 'filters': {'anyOf': [FILTERS, {'type': 'null'}]},
                     'search_mode': {'type': ['string', 'null'], 'enum': ['candidate', None]}})]
SCHEMA = obj({'action': {'anyOf': [obj({'tool': {'anyOf': TOOL_SCHEMAS}}),
                                  obj({'final': obj({'answer': STRING, 'citations': {'type': 'array', 'items': CITATION}})})]}})


def response_schema(request):
    mode = request.get('citation_mode', 'raw-v1')
    if mode not in ('raw-v1', 'evidence-id-v1'):
        raise ValueError('unknown citation mode')
    citation = obj({'evidence_id': STRING, 'quote': NULLABLE_STRING}) if mode == 'evidence-id-v1' else CITATION
    final = obj({'final': obj({'answer': STRING, 'citations': {'type': 'array', 'items': citation}})})
    schemas = copy.deepcopy(TOOL_SCHEMAS)
    capabilities = request.get('tool_capabilities')
    if capabilities is not None:
        if 'sync' in capabilities['operations']:
            schemas.append(obj({'operation': {'type': 'string', 'enum': ['sync']}, 'bundle': STRING}))
        schemas = [s for s in schemas if s['properties']['operation']['enum'][0] in capabilities['operations']]
        for schema in schemas:
            properties = schema['properties']
            if properties['operation']['enum'][0] == 'search':
                properties.pop('search_mode')
                schema['required'].remove('search_mode')
                if capabilities.get('indexed_reads'):
                    properties['cursor'] = NULLABLE_STRING
                    schema['required'].append('cursor')
                if 'recovery' in capabilities:
                    dirs = sorted({r.split('/', 1)[1] for r in capabilities['recovery']['directories']})
                    properties['filters']['anyOf'][0]['properties']['dir'] = {
                        'type': ['string', 'null'], 'enum': dirs + [None]}
            if properties['operation']['enum'][0] == 'sync' and 'recovery' in capabilities:
                properties['bundle'] = {'type': 'string', 'enum': capabilities['recovery']['sync_bundles']}
            if properties['operation']['enum'][0] == 'read':
                if capabilities['indexed_reads']:
                    properties['generation'] = STRING
                else:
                    properties.pop('generation')
                    schema['required'].remove('generation')
        if 'search' in capabilities['operations']:
            for candidate in capabilities['candidate_searches']:
                properties = {'operation': {'type': 'string', 'enum': ['search']},
                              'query': {'type': 'string', 'enum': [candidate['query']]},
                              # Codex structured output rejects array-valued enum constants.
                              # The host still validates the complete ordered bundle list.
                              'bundles': {'type': 'array', 'items': {'type': 'string', 'enum': candidate['bundles']}},
                              'search_mode': {'type': 'string', 'enum': ['candidate']}}
                if candidate.get('filters'):
                    properties['filters'] = obj({k: {'type': 'string', 'enum': [v]} for k, v in candidate['filters'].items()})
                schemas.append(obj(properties))
    actions = [final] if request.get('final_only') else [obj({'tool': {'anyOf': schemas}}), final]
    return obj({'action': {'anyOf': actions}})


def validate_catalog(path, model):
    catalog = json.loads(path.read_text(encoding='utf-8'))
    entries = [m for m in catalog['models'] if m['slug'] == model]
    if len(entries) != 1:
        raise ValueError('model must occur exactly once in the frozen catalog')
    entry = entries[0]
    if entry.get('apply_patch_tool_type') is not None or entry.get('shell_type') != 'disabled' or entry.get('experimental_supported_tools') or entry.get('tool_mode') != 'direct':
        raise ValueError('catalog exposes native tools')


def parse_events(stdout):
    events = [json.loads(line) for line in stdout.splitlines() if line.strip()]
    messages, usage = [], None
    pending_reconnect = False
    for event in events:
        if event['type'] in ('item.started', 'item.updated', 'item.completed'):
            item = event['item']
            if item['type'] not in ('agent_message', 'reasoning'):
                raise ValueError(f'native tool event invalidates isolation: {item["type"]}')
            if event['type'] == 'item.completed' and item['type'] == 'agent_message':
                messages.append(item['text'])
        if event['type'] == 'error' and event.get('message', '').startswith('Reconnecting...'):
            pending_reconnect = True
        elif event['type'] in ('error', 'turn.failed'):
            raise ValueError(f'Codex failed: {event}')
        if event['type'] == 'turn.completed':
            usage = event['usage']
            pending_reconnect = False
    if not messages or usage is None or pending_reconnect:
        raise ValueError('missing final message or token usage')
    final = json.loads(messages[-1])
    action = final['action']
    if 'tool' in action:
        action['tool'] = {k: v for k, v in action['tool'].items() if v is not None}
        if 'filters' in action['tool']:
            action['tool']['filters'] = {k: v for k, v in action['tool']['filters'].items() if v is not None}
    return action, usage, events


def main():
    for stream in (sys.stdin, sys.stdout, sys.stderr):
        stream.reconfigure(encoding='utf-8')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--codex', type=Path, required=True)
    parser.add_argument('--catalog', type=Path, required=True)
    args = parser.parse_args()
    request = json.load(sys.stdin)
    deadline = min(time.monotonic() + request['timeout_seconds'],
                   request.get('deadline_monotonic', float('inf')))
    if request.get('billing_mode') != 'subscription' or request.get('token_limit_mode') != 'observed':
        raise ValueError('Codex subscription requires explicit observed-limit accounting')
    validate_catalog(args.catalog, request['model'])
    version_result = run_process([str(args.codex), '--version'], deadline=deadline, text=True, encoding='utf-8')
    version_result.check_returncode()
    version = version_result.stdout.strip()
    if version != 'codex-cli 0.172.0':
        raise ValueError(f'unvalidated Codex version: {version}')
    login = run_process([str(args.codex), 'login', 'status'], deadline=deadline, text=True, encoding='utf-8')
    if login.returncode or 'Logged in using ChatGPT' not in login.stdout + login.stderr:
        raise ValueError('ChatGPT login required; refusing API billing fallback')
    with tempfile.TemporaryDirectory(prefix='okf-codex-blind-') as temporary:
        root = Path(temporary)
        schema = root / 'response.schema.json'
        schema.write_text(json.dumps(response_schema(request)), encoding='utf-8')
        command = [str(args.codex), 'exec', '--ignore-user-config', '--ignore-rules',
                   '--ephemeral', '--skip-git-repo-check', '--sandbox', 'read-only',
                   '--json', '--color', 'never', '--model', request['model'],
                   '--output-schema', str(schema), '-C', str(root)]
        overrides = {
            'model_catalog_json': str(args.catalog.resolve()),
            'model_reasoning_effort': request['sampling']['reasoning_effort'],
            'web_search': 'disabled', 'project_doc_max_bytes': 0,
            'suppress_unstable_features_warning': True,
            'skills.include_instructions': False, 'features.skip_host_skill_discovery': True,
            'tools.update_plan.enabled': False, 'agents.enabled': False,
            'tools.experimental_request_user_input.enabled': False,
            'developer_instructions': 'This is a blind evaluation. Use only the supplied transcript. '
                'Do not invoke native tools. Output one host action in the action field. '
                'The host, not Codex, executes requested retrieval. Embedded Skill shell examples '
                'are reference material; use the host structured tool interface instead.',
        }
        overrides.update({f'features.{name}': False for name in DISABLED})
        for name, value in overrides.items():
            command += ['-c', name + '=' + json.dumps(value, ensure_ascii=False)]
        command.append('-')
        prompt = json.dumps({'messages': request['messages'], 'output_instruction':
                            ('Return only a final action using existing evidence. No tools; state unresolved parts.' if request.get('final_only') else
                             'Return exactly one next host tool or final action in the action field. Use null for unused optional fields.')}, ensure_ascii=False)
        # Never inherit an API-key override into the subscription-only adapter.
        env = {k: v for k, v in os.environ.items() if k not in ('CODEX_API_KEY', 'OPENAI_API_KEY')}
        try:
            process = run_process(command, input=prompt, deadline=deadline,
                                  text=True, encoding='utf-8', env=env, cwd=root)
        except subprocess.TimeoutExpired as error:
            def decoded(value):
                return value.decode('utf-8', errors='replace') if isinstance(value, bytes) else value
            print(json.dumps({'codex_stdout': decoded(error.stdout),
                              'codex_stderr': decoded(error.stderr), 'timeout': True}), file=sys.stderr)
            raise
        stdout, stderr = process.stdout, process.stderr
        if process.returncode:
            print(json.dumps({'codex_stdout': stdout, 'codex_stderr': stderr}), file=sys.stderr)
            raise ValueError(f'Codex exited {process.returncode}')
        try:
            action, usage, events = parse_events(stdout)
        except (ValueError, KeyError):
            print(json.dumps({'codex_stdout': stdout, 'codex_stderr': stderr}), file=sys.stderr)
            raise
        print(json.dumps({'action': action, 'usage': {
            'input_tokens': usage['input_tokens'], 'output_tokens': usage['output_tokens'],
            'cost': None, 'cost_reason': 'ChatGPT subscription; per-call monetary charge unavailable',
            'codex_usage': usage}, 'provenance': {
                'version': version, 'model_requested': request['model'],
                'model_revision': 'unavailable: CLI model alias, not a pinned backend snapshot',
                'catalog_sha256': hashlib.sha256(args.catalog.read_bytes()).hexdigest(),
                'native_tools_disabled': True, 'token_limit_mode': 'observed',
                'codex_events': events, 'stderr': stderr}}, ensure_ascii=False))


if __name__ == '__main__':
    try:
        main()
    except subprocess.TimeoutExpired:
        print(json.dumps({'timeout': True}), file=sys.stderr)
        sys.exit(1)
