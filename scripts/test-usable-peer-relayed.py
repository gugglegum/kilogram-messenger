"""Controlled public RelayOnly exercise on one PC, never a physical NAT result.

Reuses the ordinary public-product driver without alternate setup/data clients.
Run only under test-usable-peer-relayed.ps1's bounded native Job.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def route_proof(case):
    generations = {}
    for path in sorted(case.glob('*.jsonl')):
        events = [json.loads(line)['event'] for line in path.read_text(encoding='utf-8').splitlines()]
        endpoint = [e['value'] for e in events if e['type'] == 'diagnostic_route']
        assert len(endpoint) == 1 and endpoint[0]['policy'] == 'relay-only' and endpoint[0]['advertised_ips'] == 0, path.name
        controls = [e['value'] for e in events if e['type'] == 'control_route']
        assert controls and all(c['policy'] == 'relay-only' and c['selected'] == 'relay' for c in controls), path.name
        statuses = [e['value']['status'] for e in events if e['type'] == 'connection']
        assert all(all(r in (None, 'relay') for r in s.get('selected_routes', [])) for s in statuses), 'direct bypass observed'
        active = [s for s in statuses if s.get('live_admitted')]
        assert active and all(s.get('selected_routes') == ['relay', 'relay'] for s in active), path.name
        generations[path.stem] = dict(endpoint=endpoint[0], control_count=len(controls),
            control_directions=sorted(set(c['direction'] for c in controls)),
            active_observations=len(active), selected_routes=['relay', 'relay'])
    assert set(generations) == {'A', 'B', 'A-restarted', 'B-restarted'}
    assert {'client', 'server'} <= {d for g in generations.values() for d in g['control_directions']}
    profiles = {}
    for side in ('A', 'B'):
        home = case / side / 'profile'
        setup = json.loads((home / 'setup.json').read_text(encoding='utf-8'))
        state = setup['connection']
        assert state['diagnostic_relay_only'] is True
        profile = json.loads((home / 'connection' / state['profile']).read_text(encoding='utf-8'))
        route = profile['route']
        assert route['policy'] == 'relay-only' and route.get('bind') is None and route.get('lan_peer_ipv4') is None, route
        assert route['relay'].startswith('https://')
        profiles[side] = dict(route=route, sha256=hashlib.sha256((home / 'connection' / state['profile']).read_bytes()).hexdigest())
    return dict(passed=True, generations=generations, runtime_profiles=profiles,
        no_direct_fallback='control and runtime2 use clear_ip_transports plus strict selected-route gates',
        physical_LAN=False, physical_cross_network=False, NAT_traversal_proven=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--samples', type=int, default=10)
    args = parser.parse_args()
    assert os.environ.get('KILOGRAM_TEST_PEER_ROUTE') == 'relay-only'
    original = sys.argv
    case = args.evidence.resolve()
    primary = None
    proof = None
    try:
        sys.argv = ['test-usable-peer-chat.py', '--exe', str(args.exe.resolve()), '--evidence', str(case),
            '--samples', str(args.samples), '--seconds', '840', '--recovery', '--idle-seconds', '30']
        runpy.run_path(str(ROOT / 'scripts/test-usable-peer-chat.py'))['main']()
        functional = json.loads((case/'result.json').read_text(encoding='utf-8'))
        assert functional['passed'] and not functional['forced_frontends'], 'ordinary public closure failed'
        proof = route_proof(case)
        recovered = json.loads((case/'offline-recovery.json').read_text(encoding='utf-8'))
        history = json.loads((case/'history.json').read_text(encoding='utf-8'))
        pending = recovered['original_event_ids']
        assert len(pending) == 2 and history['A'] == history['B']
        for side in ('A', 'B'):
            assert {r['text']: r['event_id'] for r in history[side] if r['text'] in pending} == pending
        proof['original_pending_ids_preserved_in_both_final_histories'] = pending
        # A diagnostic account must not silently reopen under ordinary Auto.
        before = {p: hashlib.sha256(p.read_bytes()).hexdigest() for p in (case/'A/profile').rglob('*') if p.is_file()}
        environment = os.environ.copy()
        environment.pop('KILOGRAM_TEST_PEER_ROUTE')
        refused = subprocess.run([str(args.exe.resolve()), '--profile', str(case/'A/profile'), '--jsonl'],
            input=b'/quit\n', capture_output=True, timeout=15, env=environment,
            creationflags=subprocess.CREATE_NO_WINDOW | subprocess.BELOW_NORMAL_PRIORITY_CLASS)
        after = {p: hashlib.sha256(p.read_bytes()).hexdigest() for p in (case/'A/profile').rglob('*') if p.is_file()}
        assert refused.returncode != 0 and not refused.stdout and b'Diagnostic route differs from saved profile' in refused.stderr
        assert before == after, 'mode mismatch mutated saved account'
        proof['ordinary_reopen_refused_without_mutation'] = True
    except Exception as error:
        primary = dict(type=type(error).__name__, message=str(error))
        raise
    finally:
        sys.argv = original
        if case.exists():
            (case/'relay-result.json').write_text(json.dumps(dict(passed=primary is None, failure=primary, route_proof=proof),
                indent=2, ensure_ascii=False)+'\n', encoding='utf-8')


if __name__ == '__main__':
    main()
