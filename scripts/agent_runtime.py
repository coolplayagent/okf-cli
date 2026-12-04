"""Executable integrity, retrieval progress, evidence references and budget reserves."""
import json
import hashlib
from pathlib import Path
import re
import shutil


class BinaryChanged(ValueError):
    """The executable no longer matches the prepared experiment."""


def verify_binary(binary, expected):
    try:
        actual = hashlib.sha256(Path(binary).read_bytes()).hexdigest()
    except OSError as error:
        raise BinaryChanged('evaluation binary unavailable; stop and prepare a new plan') from error
    if actual != expected:
        raise BinaryChanged('evaluation binary changed; stop and prepare a new plan')


def snapshot_binary(source, directory):
    source = Path(source).resolve()
    expected = hashlib.sha256(source.read_bytes()).hexdigest()
    directory.mkdir(exist_ok=False)
    target = directory / source.name
    shutil.copy2(source, target)
    verify_binary(target, expected)
    verify_binary(source, expected)
    return target, expected


def skill_context(skill, mode):
    if mode == 'full':
        return skill
    if mode == 'entry':
        return {'SKILL.md': skill['SKILL.md']}
    raise ValueError('unknown skill_context; expected full or entry')


def retrieval_progress(trace, arm=None):
    """Report observable retrieval progress, never infer task facts or relevance."""
    seen = set()
    read_refs = set()
    stalled = 0
    searches = 0
    scan_limited = False
    inventory_seen = False
    for event in trace:
        if not event.get('disclosed') or event.get('exit_code') not in (0, 7):
            continue
        tool = event['tool']
        data = json.loads(event['stdout']).get('data', {})
        refs = {item['ref'] for item in data.get('items', []) if isinstance(item, dict) and item.get('ref')}
        if tool['operation'] in ('search', 'browse'):
            if tool['operation'] == 'search':
                searches += 1
                inventory_seen |= tool.get('query', '').strip() == '*'
                scan_limited = any(d.get('code') == 'SCAN_LIMIT' for d in json.loads(event['stdout']).get('diagnostics', []))
            if refs - seen:
                stalled = 0
            elif tool['operation'] == 'search':
                stalled += 1
        elif tool['operation'] == 'read' and tool['reference'] not in read_refs and data.get('document'):
            read_refs.add(tool['reference'])
            stalled = 0
        seen.update(refs)
    inventory_hint = arm == 'metadata-explore' and stalled >= 1
    metadata_hint = arm == 'metadata-read' and stalled >= 1 and not inventory_seen
    advice = None
    if inventory_hint:
        advice = ('Browse the registered bundle root to discover document metadata before trying more body-only synonyms. '
                  'Read relevant candidates; preserve inventory and body coverage separately.')
    elif metadata_hint:
        advice = ('Metadata matching cannot find body-only terms. Search query "*" in the relevant registered bundles '
                  'to obtain metadata candidates, then read promising unread documents. Do this before spending '
                  'more calls on synonyms. Respect RESULT_LIMIT and SCAN_LIMIT; inventory cards are not body evidence.')
    elif scan_limited and arm == 'indexed-context':
        advice = ('Path scanning reached SCAN_LIMIT. This strategy cannot switch to candidate search. '
                  'Repeating the same scan cannot extend coverage. Use a relevant disclosed source if available; '
                  'otherwise finish with the unresolved requirement and unscanned scope explicit.')
    elif stalled >= 2:
        advice = ('Full-text searches are not adding new references. Check query wording, selected scope and disclosed '
                  'scan limits.' if arm in ('indexed-context', 'candidate-context', 'indexed-recovery') else
                  'Searches are not adding new references. Check selected scope and relevant disclosed candidates.')
        advice += (' Do not search synonyms indefinitely. If no concrete relevant unread source or permitted recovery '
                   'remains, answer supported parts and state unresolved parts and coverage limits; stopping does '
                   'not prove absence. Do not re-search a fact already directly supported by cited text.')
    if arm == 'indexed-recovery' and scan_limited:
        advice = ('The last search reached SCAN_LIMIT. Use only a matching candidate search listed in '
                  'tool_capabilities.candidate_searches, or state the remaining coverage gap.')
    return {'known_candidate_count': len(seen), 'read_reference_count': len(read_refs),
            'unread_candidate_count': len(seen - read_refs), 'search_count': searches,
            'searches_without_new_references': stalled,
            'advice': advice}


def scan_recovery_available(call, trace):
    """Allow a declared fallback only after a disclosed scan limit for this search."""
    keys = ('query', 'bundles', 'filters')
    for event in reversed(trace):
        previous = event.get('tool', {})
        if previous.get('operation') != 'search' or not event.get('disclosed'):
            continue
        if any(previous.get(k, {} if k == 'filters' else None) != call.get(k, {} if k == 'filters' else None) for k in keys):
            continue
        response = json.loads(event.get('stdout') or '{}')
        return event.get('exit_code') == 7 and any(d.get('code') == 'SCAN_LIMIT' for d in response.get('diagnostics', []))
    return False


def recovery_state(trace):
    """Derive navigation and recovery only from disclosed tool responses."""
    directories, roots, missing = set(), set(), set()
    searches, signatures, epochs = 0, set(), {}
    empty_searches, seen_refs = 0, set()
    reason = None
    for event in trace:
        if not event.get('disclosed'):
            continue
        call = event['tool']
        response = json.loads(event['stdout'])
        data = response.get('data', {})
        refs = {item['ref'] for item in data.get('items', []) if item.get('ref')}
        if refs - seen_refs:
            empty_searches = 0
        seen_refs.update(refs)
        for bundle in response.get('bundles', []):
            if bundle.get('alias'):
                roots.add('@' + bundle['alias'])
        for item in data.get('items', []):
            if item.get('name') and item.get('kind') in ('fs', 'local', 'git'):
                roots.add('@' + item['name'])
            ref = item.get('ref', '')
            if ref.startswith('@') and '/' in ref:
                parts = ref.rstrip('/').split('/')
                stop = len(parts) + 1 if item.get('kind') == 'directory' else len(parts)
                directories.update('/'.join(parts[:i]) for i in range(2, stop))
        if call['operation'] == 'sync' and event.get('exit_code') == 0:
            name = call['bundle']
            epochs[name] = epochs.get(name, 0) + 1
            missing.discard(name)
        if call['operation'] == 'search':
            searches += 1
            signatures.add(search_signature(call, epochs))
            codes = {d.get('code') for d in response.get('diagnostics', [])}
            codes.add(data.get('error', {}).get('code'))
            if 'INDEX_MISSING' in codes:
                # Single-bundle errors are unambiguous; never guess which bundle failed.
                if len(call['bundles']) == 1:
                    missing.add(call['bundles'][0])
                reason = 'index_missing'
            elif 'SCAN_LIMIT' in codes:
                reason = 'incomplete_scan'
            elif not data.get('items'):
                reason = 'no_matches_in_selected_scope'
                if event.get('exit_code') == 0 and response.get('page', {}).get('total', 0) is not None:
                    empty_searches += 1
            else:
                reason = 'candidates_available'
    return {'searches': searches, 'consecutive_empty_searches': empty_searches,
            'directories': sorted(directories), 'roots': sorted(roots),
            'sync_bundles': sorted(missing), 'reason': reason,
            'signatures': signatures, 'epochs': epochs}


def search_signature(call, epochs):
    # Case carries identifier boundaries in lexical tokenization: refreshToken
    # and refreshtoken are different searches, even though matching folds case.
    return json.dumps({'query': ' '.join(call['query'].split()),
                       'cursor': call.get('cursor'),
                       'bundles': sorted(set(call['bundles'])), 'filters': call.get('filters', {}),
                       'epochs': {b: epochs.get(b, 0) for b in sorted(set(call['bundles']))}}, sort_keys=True)


def enforce_recovery(call, trace):
    state = recovery_state(trace)
    if call['operation'] == 'search':
        if search_signature(call, state['epochs']) in state['signatures']:
            raise ValueError('unchanged search already executed; sync must succeed before retrying it')
        directory = call.get('filters', {}).get('dir')
        if directory and any('@' + b + '/' + directory.rstrip('/') not in state['directories'] for b in call['bundles']):
            raise ValueError('directory must be discovered in every selected bundle before filtering')
    elif call['operation'] == 'sync' and call.get('bundle') not in state['sync_bundles']:
        raise ValueError('sync requires a disclosed missing index for this bundle')
    elif call['operation'] == 'browse' and call.get('reference', '').rstrip('/') not in state['roots'] + state['directories']:
        raise ValueError('browse requires a disclosed bundle root or directory')


def tool_capabilities(arm, trace):
    """Expose only strategy-authorized tools and disclosed recovery opportunities."""
    operations = ['discover', 'read']
    if arm in ('lexical-sync', 'lexical-guided'):
        operations.append('sync')
    if arm in ('browse-read', 'metadata-explore', 'lexical-guided'):
        operations.append('browse')
    if arm != 'browse-read':
        operations.append('search')
    candidates = []
    if arm == 'indexed-recovery':
        for event in trace:
            call = event.get('tool', {})
            if call.get('operation') != 'search' or not scan_recovery_available(call, trace):
                continue
            candidate = {k: call[k] for k in ('query', 'bundles', 'filters') if k in call}
            if candidate not in candidates:
                candidates.append(candidate)
    result = {'operations': operations, 'indexed_reads': arm in ('indexed-context', 'candidate-context', 'indexed-recovery', 'lexical-sync', 'lexical-guided'),
              'candidate_searches': candidates}
    if arm == 'lexical-guided':
        state = recovery_state(trace)
        if not state['sync_bundles']:
            operations.remove('sync')
        result['recovery'] = {k: v for k, v in state.items() if k not in ('signatures', 'epochs')}
        result['recovery']['next'] = (
            [{'operation': 'sync', 'bundle': b} for b in state['sync_bundles']]
            if state['sync_bundles'] else
            [{'operation': 'browse', 'reference': r} for r in state['roots']]
            if state['reason'] == 'incomplete_scan' else [])
        result['recovery']['advice'] = {
            'index_missing': 'Explicitly sync the listed bundle, then retry within the remaining task budgets.',
            'incomplete_scan': 'Browse a disclosed root to find a narrower directory, or report incomplete coverage. Do not guess directories or raise budgets.',
            'no_matches_in_selected_scope': 'Consider reformulating from disclosed titles or browsing. Empty-query counts are advisory, not a stop condition. Zero lexical matches are not proof of semantic absence.',
            'candidates_available': 'Read relevant disclosed evidence if necessary; stop when it supports the requested facts.',
        }.get(state['reason'], 'Discover registered bundles before retrieval.')
    return result


def payload_bytes(messages):
    return len(json.dumps(messages, ensure_ascii=False).encode('utf-8'))


def handles(disclosed, start=0):
    return [dict(evidence_id=f'e{i + 1:04}', **{k: e[k] for k in ('ref', 'byte_start', 'byte_end')})
            for i, e in enumerate(disclosed) if i >= start]


def resolve_final(final, disclosed):
    """Resolve only disclosed IDs; optional exact unique quotes need no model offsets."""
    if not isinstance(final, dict) or set(final) != {'answer', 'citations'} or not isinstance(final['answer'], str) or not isinstance(final['citations'], list):
        raise ValueError('final requires answer and citations')
    # Provenance belongs in structured host-owned citations, not hand-copied prose.
    if re.search(r'(?<![0-9a-fA-F])[0-9a-fA-F]{32,}(?![0-9a-fA-F])', final['answer']):
        raise ValueError('use evidence IDs instead of hashes or generations in answer prose')
    registry = {h['evidence_id']: e for h, e in zip(handles(disclosed), disclosed)}
    citations = []
    labels = {}
    for selection in final['citations']:
        if not isinstance(selection, dict) or set(selection) - {'evidence_id', 'quote'} or 'evidence_id' not in selection:
            raise ValueError('citation requires evidence_id and optional quote only')
        key = selection['evidence_id']
        if not isinstance(key, str) or key not in registry:
            raise ValueError('citation refers to undisclosed evidence')
        if key in labels:
            raise ValueError('select each evidence ID at most once')
        labels[key] = str(len(citations) + 1)
        citation = dict(registry[key])
        quote = selection.get('quote')
        if quote is not None:
            if not isinstance(quote, str) or not quote:
                raise ValueError('quote must be nonempty text or null')
            source = citation['text'].encode('utf-8')
            raw = quote.encode('utf-8')
            offset = source.find(raw)
            if offset < 0 or source.find(raw, offset + 1) >= 0:
                raise ValueError('quote must match exactly once inside selected evidence')
            citation.update(byte_start=citation['byte_start'] + offset,
                            byte_end=citation['byte_start'] + offset + len(raw), text=quote)
        citations.append(citation)
    if any(key not in labels for key in re.findall(r'\[(e[0-9]+)\]', final['answer'])):
        raise ValueError('answer references an unselected evidence ID')
    answer = re.sub(r'\[(e[0-9]+)\]', lambda match: '[' + labels[match[1]] + ']', final['answer'])
    return {'answer': answer, 'citations': citations}


def finalization_budget(config, limits, result, messages, remaining_time, remaining_tokens, step):
    """Conservative observed forecast; not a provider-side token or time guarantee."""
    previous = result.get('last_request_usage')
    estimate = None
    reasons = []
    policy = config.get('budget_policy', 'functionality-first-v1')
    reserve_seconds = config.get('final_reserve_seconds', 10)
    if step >= limits['cli_calls']:
        reasons.append('cli_calls')
    if result['disclosed_bytes'] >= limits['disclosed_bytes']:
        reasons.append('disclosed_bytes')
    if previous:
        growth = max(0, payload_bytes(messages) - previous['message_bytes'])
        # Reserve one retrieval decision plus one final answer. Estimate added
        # history using observed density rather than equating UTF-8 bytes to tokens.
        ratio = min(1.0, previous['input_tokens'] / max(1, previous['message_bytes']))
        growth_tokens = growth if policy == 'legacy-v1' else int(growth * ratio + 0.999)
        estimate = previous['input_tokens'] + growth_tokens + config['request_output_token_limit']
        token_reserve = 2 * estimate
        if remaining_tokens <= token_reserve:
            reasons.append('token_reserve')
        if policy == 'legacy-v1':
            reserve_seconds = 2 * previous['elapsed_seconds'] + reserve_seconds
        else:
            # A queueing outlier must not consume the rest of the task as reserve.
            reserve_seconds = max(reserve_seconds, min(previous['elapsed_seconds'],
                                  limits.get('elapsed_seconds', 120) * 0.2))
            if not any(t.get('arguments') and t.get('tool', {}).get('operation') in ('search', 'browse', 'read')
                       for t in result.get('trace', [])):
                # Discovery alone cannot answer a factual task. Keep an initial
                # evidence attempt possible without spending the final minimum.
                reserve_seconds = config.get('final_reserve_seconds', 10)
        if remaining_time <= reserve_seconds:
            reasons.append('time_reserve')
    elif remaining_time <= config.get('final_reserve_seconds', 10):
        reasons.append('time_reserve')
    advisories = []
    if policy == 'functionality-first-v1':
        advisories = [reason for reason in reasons if reason in ('time_reserve', 'token_reserve')]
        reasons = [reason for reason in reasons if reason not in advisories]
    return {'final_only': bool(reasons), 'reasons': reasons, 'advisories': advisories,
            'remaining_tokens': remaining_tokens, 'remaining_seconds': max(0, remaining_time),
            'remaining_cli_calls': max(0, limits['cli_calls'] - step),
            'remaining_disclosed_bytes': max(0, limits['disclosed_bytes'] - result['disclosed_bytes']),
            'estimated_next_call_tokens': estimate,
            'reserved_final_seconds': reserve_seconds,
            'forecast_policy': policy}
