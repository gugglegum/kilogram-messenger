"""Focused actual public interaction, on disposable profiles under the native Job guard.

No physical-network or performance-gate claim. Reuses the existing product Actor.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import queue
import runpy
import subprocess
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
BaseActor = runpy.run_path(str(Path(__file__).with_name('test-usable-peer-chat.py')))['Actor']


def load(path):
    return json.loads(path.read_text(encoding='utf-8-sig'))


def save(path, value):
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False)+'\n', encoding='utf-8')


class Actor(BaseActor):
    def __init__(self, *args, hold=False, **kwargs):
        self.hold = hold
        self.launched = time.perf_counter()
        super().__init__(*args, **kwargs)

    def write(self, line):
        if self.hold and threading.current_thread() is self.reader and line in ('/accept', '/saved'):
            return  # Only the fixture's automatic reply is held; main-thread human input is real.
        super().write(line)

    def info(self, phase=None, permission=None):
        mark = self.mark()
        self.write('/status')
        _, status = self.until(lambda e: (e['type'] in ('lifecycle', 'permission') and
            (phase is None or e['value'].get('phase') == phase) and
            (permission is None or e['value'].get('state') == permission)) or
            (phase is None and permission is None and e['type'] == 'result' and 'status' in e['value']), 10, mark)
        mark = self.mark()
        self.write('/help')
        _, help_event = self.until(lambda e: e['type'] == 'help', 10, mark)
        assert '/status' in help_event['text'] and '/quit' in help_event['text']
        return dict(status=status, help=help_event)


def plain_open(exe, out):
    """Measure useful normal output before account creation or a network wait."""
    began = time.perf_counter()
    process = subprocess.Popen([str(exe), '--profile', str(out/'plain-profile')], stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        creationflags=subprocess.CREATE_NO_WINDOW | subprocess.BELOW_NORMAL_PRIORITY_CLASS)
    lines = queue.Queue()
    transcript = []

    def read():
        for raw in process.stdout:
            event = dict(tick=time.perf_counter(), text=raw.decode('utf-8').rstrip())
            transcript.append(event)
            lines.put(event)

    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    forced = False
    try:
        first = lines.get(timeout=10)
        assert 'Открываю локальный аккаунт' in first['text']
        while not any('Нажмите Enter' in row['text'] for row in transcript):
            lines.get(timeout=10)
        process.stdin.write(b'/status\n/help\n')
        process.stdin.flush()
        until = time.perf_counter()+10
        while not (any('Ожидаю приглашение' in row['text'] for row in transcript) and
                   any('Enter — создать приглашение' in row['text'] for row in transcript)):
            assert time.perf_counter() < until
            lines.get(timeout=10)
        process.stdin.write(b'/quit\n')
        process.stdin.flush()
        assert process.wait(timeout=20) == 0
        reader.join(timeout=2)
        assert not reader.is_alive()
        assert not (out/'plain-profile/setup.json').exists(), 'read-only commands created an account'
        return dict(passed=True, first_useful_output_ms=(first['tick']-began)*1000,
            method='one driver monotonic before Popen through normal stdout', transcript=transcript,
            no_latency_gate=True, quit_exit=0, no_account_created=True)
    finally:
        if process.poll() is None:
            forced = True
            process.kill()
            process.wait(timeout=5)
        save(out/'plain-opening.json', dict(forced=forced, transcript=transcript))


def unavailable_invitation(exe, out, invitation):
    process = subprocess.Popen([str(exe), '--profile', str(out/'unavailable-profile'), '--join', invitation],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        creationflags=subprocess.CREATE_NO_WINDOW | subprocess.BELOW_NORMAL_PRIORITY_CLASS)
    lines, transcript = queue.Queue(), []

    def read():
        for raw in process.stdout:
            text = raw.decode('utf-8').rstrip()
            transcript.append(text); lines.put(text)

    reader = threading.Thread(target=read, daemon=True); reader.start()
    forced, stderr = False, ''
    try:
        while not any('Проверяю приглашение' in row for row in transcript):
            lines.get(timeout=10)
        information_input_written=True
        try:
            process.stdin.write(b'/status\n/help\n'); process.stdin.flush()
        except BrokenPipeError:
            information_input_written=False  # An immediate observed failure need not wait for a question.
        code = process.wait(timeout=45)
        reader.join(timeout=2)
        assert not reader.is_alive()
        stderr = process.stderr.read().decode('utf-8')
        assert code != 0 and 'у собеседника открыт Kilogram' in stderr
        assert invitation not in stderr and str(out) not in stderr
        assert not (out/'unavailable-profile/setup.json').exists()
        return dict(passed=True, expected_nonzero_scope='offline invitation sender only', exit=code,
            stderr=stderr, no_account_created=True, information_input_written=information_input_written,
            help_observed=any('Ожидание продолжается автоматически' in row for row in transcript))
    finally:
        if process.poll() is None:
            forced = True; process.kill(); process.wait(timeout=5)
        save(out/'normal-unavailable.json', dict(forced=forced, exit=process.returncode, stderr=stderr, stdout=transcript))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    args = parser.parse_args()
    exe, out = args.exe.resolve(), args.evidence.resolve()
    assert ROOT in out.parents and '.tmp' in out.parts and exe.name == 'kilogram-peer.exe'
    out.mkdir(parents=True, exist_ok=False)
    assert 'KILOGRAM_TEST_PEER_ROUTE' not in os.environ
    os.environ['KILOGRAM_PEER_PERMISSION_SECONDS'] = '90'  # Existing disposable signed-interval fixture; no clock override.
    began, actors, expected, closed, forced = time.perf_counter(), [], [], [], []
    end = began+840
    failure = None
    proof = {}
    try:
        proof['plain'] = plain_open(exe, out)
        pair_began = time.perf_counter()
        A = Actor(exe, out/'A/profile', out, 'A', end, hold=True)
        actors.append(A)
        A.until(lambda e: e['type'] == 'confirm' and e['value']['command'] == '/saved')
        proof['saved_wait'] = A.info(phase='waiting-recovery-saved')
        assert not load(out/'A/profile/setup.json')['acknowledged']
        assert not any(e['type'] == 'invitation' for _, e in A.events)
        after_saving=A.mark()
        A.write('/saved')
        _, invite = A.until(lambda e: e['type'] == 'invitation')
        assert any(e['type']=='lifecycle' and e['value'].get('phase')=='preparing-invitation'
            for _,e in A.events[after_saving:]), 'Preparation feedback missing after the human saved decision'
        A.until(lambda e: e['type'] == 'lifecycle' and e['value'].get('phase') == 'waiting-peer')
        proof['waiting_peer'] = A.info(phase='waiting-peer')
        B = Actor(exe, out/'B/profile', out, 'B', end, invite['value']['invitation'], hold=True)
        actors.append(B)
        B.until(lambda e: e['type'] == 'confirm' and e['value']['command'] == '/accept')
        proof['invitation_wait'] = B.info(phase='waiting-local-approval')
        assert not (out/'B/profile/setup.json').exists()
        B.write('/accept')
        B.until(lambda e: e['type'] == 'confirm' and e['value']['command'] == '/saved')
        proof['second_saved_wait'] = B.info(phase='waiting-recovery-saved')
        assert not load(out/'B/profile/setup.json')['acknowledged']
        B.write('/saved')
        A.until(lambda e: e['type'] == 'confirm' and e['value']['command'] == '/accept')
        proof['peer_wait'] = A.info(phase='waiting-local-approval')
        assert load(out/'A/profile/setup.json')['peer'] is None
        duplicate = subprocess.run([str(exe), '--profile', str(out/'A/profile'), '--jsonl'], input=b'/quit\n',
            capture_output=True, timeout=15, creationflags=subprocess.CREATE_NO_WINDOW | subprocess.BELOW_NORMAL_PRIORITY_CLASS)
        assert duplicate.returncode != 0 and not duplicate.stdout and b'Close the existing account window first' in duplicate.stderr
        proof['continuous_profile_ownership'] = dict(passed=True, refused_exit=duplicate.returncode, stdout_empty=True)
        normal_duplicate = subprocess.run([str(exe), '--profile', str(out/'A/profile')], input=b'/quit\n',
            capture_output=True, timeout=15, creationflags=subprocess.CREATE_NO_WINDOW | subprocess.BELOW_NORMAL_PRIORITY_CLASS)
        error_text = normal_duplicate.stderr.decode('utf-8')
        assert normal_duplicate.returncode != 0 and 'другом окне' in error_text and str(out) not in error_text
        assert 'Close the existing account' not in error_text
        proof['normal_locked_account_error'] = dict(exit=normal_duplicate.returncode, stderr=error_text)
        A.write('/accept')
        A.ready(); B.ready(); A.connected(); B.connected()
        proof['cold_pairing_seconds'] = time.perf_counter()-pair_began
        proof['connected'] = [A.info(), B.info()]
        initial = [load(out/side/'profile/setup.json')['public'] for side in ('A', 'B')]

        def send(sender, receiver, text):
            mark = receiver.mark()
            sender.send(text)
            receiver.until(lambda e: e['type'] == 'message' and e['value'].get('text') == text, 45, mark)
            expected.append(text)

        for index in range(2):
            send(A, B, 'clarity-A-B-'+str(index))
            send(B, A, 'clarity-B-A-'+str(index))
        offline_mark = A.mark()
        B.close(); closed.append(B.label)
        A.until(lambda e: e['type'] == 'connection' and e['value']['status'].get('live_admitted') is False,
            20, offline_mark)
        proof['offline'] = A.info()
        queued = ['clarity-original-pending-0', 'clarity-original-pending-1']
        for text in queued:
            A.send(text)
        pending = {r['text']:r['event_id'] for r in A.history() if r['text'] in queued}
        assert len(pending) == 2
        A.close(); closed.append(A.label)
        A = Actor(exe, out/'A/profile', out, 'A-restarted', end); actors.append(A); A.ready()
        assert {r['text']:r['event_id'] for r in A.history() if r['text'] in queued} == pending
        B = Actor(exe, out/'B/profile', out, 'B-restarted', end); actors.append(B); B.ready(); A.connected(); B.connected()
        for text in queued:
            B.until(lambda e: e['type'] == 'message' and e['value'].get('text') == text, 45)
        expected += queued
        send(A, B, 'clarity-after-return-A-B'); send(B, A, 'clarity-after-return-B-A')
        history = A.history()
        assert history == B.history() and len(history) == len(expected) == 8
        save(out/'ordinary-history.json', dict(A=history, B=history, pending=pending))

        terms=load(out/'A/profile/consent/inputs.json')
        permission_end=terms['not_before']+terms['ttl']
        assert time.time()<permission_end-3, 'Fixture did not leave a valid pre-expiry decision window'
        while time.time()<permission_end-20:
            assert time.perf_counter()<end-120
            time.sleep(.1)
        marks = [A.mark(), B.mark()]
        A.write('/renew')
        own_prompt = A.until(lambda e: e['type'] == 'renewal', 45, marks[0])[1]
        proof['renewal_wait_current_permission'] = A.info(permission='current')
        assert load(out/'A/profile/setup.json')['renewal']['pending']['approved'] is False
        assert not load(out/'B/profile/setup.json').get('renewal'), 'An unapproved draft must not be published'
        mark=A.mark(); A.write('clarity-refused-while-decision-pending')
        A.until(lambda e:e['type']=='operation_error' and e['value'].get('code')=='permission_required'
            and e['value'].get('reason')=='decision_pending',15,mark)
        assert A.history()==history
        expiry_marks=[A.mark(),B.mark()]
        for node,mark in zip((A,B),expiry_marks):
            node.until(lambda e:e['type']=='ready' and e['value'].get('permission')=='expired',30,mark)
        proof['expired'] = [A.info(permission='expired'), B.info(permission='expired')]
        assert A.history() == B.history() == history
        mark = A.mark(); A.write('clarity-refused-during-expiry')
        A.until(lambda e: e['type'] == 'operation_error' and e['value'].get('code') == 'permission_required'
            and e['value'].get('reason')=='permission_not_current', 15, mark)
        assert A.history() == history
        renewal_marks=[A.mark(),B.mark()]
        A.write('/renew-accept')
        A.until(lambda e: e['type'] == 'renewal_pending', 30, renewal_marks[0])
        proof['waiting_other_decision'] = A.info()
        peer_prompt = B.until(lambda e: e['type'] == 'renewal', 45, renewal_marks[1])[1]
        assert own_prompt['value']['id'] == peer_prompt['value']['id']
        proof['renewal_wait_peer_after_first_explicit_approval'] = B.info()
        assert load(out/'B/profile/setup.json')['renewal']['pending']['approved'] is False
        B.write('/renew-accept')
        for node, mark in zip((A, B), renewal_marks):
            ready=node.until(lambda e: e['type'] == 'ready' and 'runtime_instance' in e['value'], 90, mark)[1]
            node.until(lambda e: e['type'] == 'connection' and e['value']['status'].get('live_admitted')
                and e['value']['status'].get('runtime_instance')==ready['value']['runtime_instance'], 90, mark)
        proof['renewed'] = [A.info(), B.info()]
        assert [load(out/side/'profile/setup.json')['public'] for side in ('A', 'B')] == initial
        send(A, B, 'clarity-after-renewal-A-B'); send(B, A, 'clarity-after-renewal-B-A')
        final = A.history()
        assert final == B.history() and len(final) == len(expected) == 10
        assert len({r['event_id'] for r in final}) == len(final)
        assert {r['text']:r['event_id'] for r in final if r['text'] in pending} == pending
        visible = [e['value'] for actor in actors for _, e in actor.events if e['type'] == 'message']
        assert sorted(r['text'] for r in visible) == sorted(expected)
        assert len({r['event_id'] for r in visible}) == len(final)
        save(out/'history.json', dict(A=final, B=final, pending=pending, notifications=visible))
        A.close(); closed.append(A.label); B.close(); closed.append(B.label)
        proof['unavailable_invitation'] = unavailable_invitation(exe, out, invite['value']['invitation'])
        proof['first_jsonl_output'] = [dict(actor=node.label, milliseconds=(node.events[0][0]-node.launched)*1000,
            event=node.events[0][1]['type']) for node in actors]
        save(out/'interaction.json', dict(passed=True, observations=proof, signed_interval_seconds=90,
            no_system_clock_change=True, physical_network=False, no_latency_gate=True))
    except Exception as error:
        failure = dict(type=type(error).__name__, message=str(error))
        raise
    finally:
        for actor in actors:
            if actor.process.poll() is None:
                try:
                    actor.close(); closed.append(actor.label)
                except Exception as error:
                    forced.append(dict(actor=actor.label, error=str(error)))
                    if actor.process.poll() is None:
                        actor.process.kill(); actor.process.wait(timeout=5)
        save(out/'result.json', dict(passed=failure is None and not forced, failure=failure,
            forced_frontends=forced, ordinary_closed=closed, elapsed=time.perf_counter()-began,
            exe_sha256=hashlib.sha256(exe.read_bytes()).hexdigest(), public_path=True,
            physical_network=False, personal_profiles_used=False))


if __name__ == '__main__':
    main()
