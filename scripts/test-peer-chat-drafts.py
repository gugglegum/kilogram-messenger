"""Protected composer public qualification using the existing private egui/GPU API.

Synthetic disposable accounts only. No OS input, clipboard, personal profiles or
network settings; execute only inside test-peer-chat-desktop.ps1's owned Job.
"""
import argparse
import hashlib
import importlib.util
import json
import time
import traceback
import ctypes
from ctypes import wintypes
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('desktop_driver', ROOT / 'scripts/test-peer-chat-desktop.py')
gui = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gui)


class ComposerReadLock:
    """One read-only handle denying sharing on an exact disposable sidecar.

    No process/window input, ACL or system/network configuration is changed.
    """
    def __init__(self, actor):
        path = (actor.home / 'composer/state.dpapi').resolve()
        assert ROOT / '.tmp/usable-peer-chat' in path.parents and actor.process.poll() is None
        self.api = ctypes.WinDLL('kernel32', use_last_error=True)
        self.api.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
        self.api.CreateFileW.restype = wintypes.HANDLE
        self.api.CloseHandle.argtypes = [wintypes.HANDLE]
        self.api.CloseHandle.restype = wintypes.BOOL
        until = time.perf_counter() + 2
        while True:
            self.handle = self.api.CreateFileW(str(path), 0x80000000, 0, None, 3, 0x80, None)
            if self.handle != ctypes.c_void_p(-1).value:
                break
            code = ctypes.get_last_error()
            if code not in (32, 33) or time.perf_counter() >= until:
                raise ctypes.WinError(code)
            time.sleep(.02)
    def __enter__(self):
        return self
    def __exit__(self, kind, value, trace):
        if not self.api.CloseHandle(self.handle):
            error = ctypes.WinError(ctypes.get_last_error())
            if value is not None:
                value.add_note('Separate own file-handle cleanup failure: ' + repr(error))
            else:
                raise error


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--seconds', type=int, default=1440)
    parser.add_argument('--background', action='store_true', required=True)
    parser.add_argument('--dormant-fixture', type=Path)
    args = parser.parse_args()
    gui.BACKGROUND = True
    out = args.evidence.resolve()
    assert ROOT / '.tmp/usable-peer-chat' in out.parents and out.name.startswith('gui-public-')
    out.mkdir(exist_ok=False)
    exe = args.exe.resolve()
    assert exe == ROOT / '.tmp/usable-peer-chat/gui-bin/kilogram-windows.exe'
    end = time.perf_counter() + args.seconds
    actors, failures, cleanup_errors = [], [], []

    def save(name, value):
        (out / name).write_text(json.dumps(value, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')

    def start(name):
        actor = gui.Window(exe, out, name, end, background=True)
        actors.append(actor)
        actor.create()
        actor.wait(lambda v: v['composer_available'] and not v['composer_loading'])
        return actor

    def draft(view, key):
        return next(d for d in view['drafts'] if d['context'] == key)

    def saved(actor, key, text):
        return actor.wait(lambda v: any(d['context'] == key and d['text'] == text and d['saved'] for d in v['drafts']))

    def all_drafts(view):
        return {d['context']: d['text'] for d in view['drafts']}

    def wait_expired(actor, label):
        until = min(end - 60, time.perf_counter() + 200)
        while time.perf_counter() < until:
            view = actor.inspect()
            if any(c['label'] == label and c['contexts'] and all(not x['permission_current'] for x in c['contexts']) for c in view['contacts']):
                return view
            time.sleep(.5)
        raise TimeoutError('Actual signed permission did not expire in the bounded fixture')

    def identity(home):
        record = json.loads((home / 'setup.json').read_text(encoding='utf-8'))
        public = record['public']
        keys = {k: hashlib.sha256(Path(public[k]).read_bytes()).hexdigest()
                for k in ('credential_file', 'certificate_file', 'authority_file', 'device_list_file', 'receipt_file')}
        return dict(public=public, key_hashes=keys, local_id=record['local_id'])

    try:
        if args.dormant_fixture:
            receipt_path = args.dormant_fixture.resolve()
            assert ROOT / '.tmp/usable-peer-chat' in receipt_path.parents
            native = json.loads(receipt_path.read_text(encoding='utf-8-sig'))
            native_outer = json.loads((receipt_path.parent.parent / 'outer.json').read_text(encoding='utf-8-sig'))
            assert native_outer['passed'] and native_outer['empty_owned_job'] and not native_outer['forced']
            assert native['passed'] and native['kind'] == 'actual-durable-unapproved-register-gap' and not native['approved'] and not native['consent']
            raw_home = native['profile']
            # Rust canonical Windows paths carry the verbatim drive prefix.
            # Normalize only that spelling, then enforce the SAME own root.
            if raw_home.startswith('\\\\?\\') and len(raw_home) > 6 and raw_home[5] == ':':
                raw_home = raw_home[4:]
            home = Path(raw_home).resolve()
            own = home.relative_to(ROOT / '.tmp/usable-peer-chat')
            assert own.parts[0].startswith('gui-public-protected-drafts-native-dormant-') and home.name == 'profile'
            A = gui.Window(exe, out, 'A-dormant', end, directory=home.parent, background=True)
            actors.append(A); A.create()
            A.wait(lambda v: v['composer_available'] and not v['composer_loading'])
            assert A.inspect()['account'] == native['account']
            seq = A.command('escape'); A.until(lambda e: e.get('kind') == 'frame' and e['seq'] == seq)
            key = A.select('Pending')['selected']
            text = 'Прежний несогласованный черновик — не новому адресату'
            A.text('composer', text); before = saved(A, key, text)
            subject = next(c for c in before['contacts'] if c['relationship'] == native['relationship'])
            assert not subject['approved'] and subject['can_cancel'] and all(not c['installed'] for c in subject['contexts'])
            attempts = []
            for attempt in range(3):
                A.click('cancel-invitation')
                cancelled = A.wait(lambda v: all(c['relationship'] != native['relationship'] for c in v['contacts']) or v['problem'] is not None)
                attempts.append(dict(attempt=attempt+1, view=cancelled))
                if cancelled['problem'] is None:
                    break
                assert cancelled['problem'] == 'Приглашение изменилось; требуется новое действие'
                A.click('problem-ack')
            else:
                raise RuntimeError('Exact cancellation did not stabilize')
            assert all_drafts(cancelled)[key] == text
            A.click('draft-dormant-open'); render = A.screenshot()
            for context in native['contexts']:
                A.click('draft-retire:' + context)
                A.wait(lambda v: context not in all_drafts(v))
            after = A.inspect()
            assert after['pending'] == [] and after['contacts'] == [] and after['unbound_draft']['saved']
            save('dormant-exact-retirement.json', dict(passed=True, fixture=native, before=before, cancelled=cancelled, after=after, render=render, cancellation_attempts=attempts, no_approval_or_send=True))
            A.close()
            save('result.json', dict(passed=True, actual_egui_gpu=True, actual_current_user_dpapi=True, dormant_exact_retirement=True, prepared_actual_Register_gap=True, physical_crash=False, physical_network=False, background=True, latency_qualified=False))
            return
        A, B, C = start('A'), start('B'), start('C')
        save('AB-decisions.json', gui.pair(A, B, 'B', fresh_stale_decisions=True))
        save('AC-decisions.json', gui.pair(A, C, 'C', fresh_stale_decisions=True))
        # A first explicit send establishes history independently of draft ACKs.
        A.select('B'); B.select('A')
        _, initial = A.send('protected-draft-public-history-before-close')
        B.wait(lambda v: any(r['request_id'] == initial['request_id'] for r in v['history']))
        A.wait(lambda v: v['draft_bytes'].get(v['selected']) == 0)
        history_before = A.history()
        A.select('C'); C.select('A')
        _, c_original = A.send('protected-draft-C-history-before-corruption')
        C.wait(lambda v: any(r['request_id'] == c_original['request_id'] for r in v['history']))
        c_history_before = C.history()
        A.wait(lambda v: v['draft_bytes'].get(v['selected']) == 0)
        before_identity = identity(A.home)
        bkey = A.select('B')['selected']
        equal = 'Одинаковый черновик\nв двух разных переписках'
        A.text('composer', equal); saved(A, bkey, equal)
        ckey = A.select('C')['selected']
        A.text('composer', equal); saved(A, ckey, equal)
        for label, key in [('B', bkey), ('C', ckey), ('B', bkey)]:
            state = A.select(label)
            assert draft(state, key)['text'] == equal
        A.click('unbound-open')
        boundary = 'Ж' * 2047 + '\n!'
        assert len(boundary.encode('utf-8')) == 4096
        A.text('unbound-composer', boundary)
        A.wait(lambda v: v['unbound_draft']['text'] == boundary and v['unbound_draft']['saved'])
        save('drafts-before-close.json', A.inspect())
        save('drafts-render.json', A.screenshot())
        # Peers are actually closed. A reopens with the same profile/keys and no
        # new invitation or send; the saved composers are local, not peer history.
        B.close(); C.close(); A.close()
        assert A.closure['reports'][0]['draft_flush_confirmed']
        A = start('A-reopened')
        reopened = A.wait(lambda v: all_drafts(v).get(bkey) == equal and all_drafts(v).get(ckey) == equal and v['unbound_draft']['text'] == boundary)
        assert identity(A.home) == before_identity
        assert reopened['pending'] == [], 'Draft reopen created a send'
        A.select('B'); assert A.history() == history_before
        save('same-profile-offline-reopen.json', dict(passed=True, identity=before_identity, view=reopened, history=history_before))
        # A capacity refusal must preserve BOTH exact slots. It grants no send.
        A.click('draft-transfer')
        rejected = A.wait(lambda v: v['problem'] is not None)
        assert all_drafts(rejected)[bkey] == equal and rejected['unbound_draft']['text'] == boundary
        save('transfer-capacity-refusal.json', rejected)
        A.click('problem-ack')
        A.click('unbound-open'); A.click('draft-discard')
        A.wait(lambda v: v['unbound_draft']['text'] == '' and v['unbound_draft']['saved'])
        A.text('unbound-composer', '\nявно перенесённый текст')
        A.wait(lambda v: v['unbound_draft']['saved'] and v['unbound_draft']['text'] == '\nявно перенесённый текст')
        A.select('B'); A.click('draft-transfer')
        merged = equal + '\nявно перенесённый текст'
        transferred = A.wait(lambda v: all_drafts(v).get(bkey) == merged and draft(v, bkey)['saved'] and v['unbound_draft']['text'] == '' and v['unbound_draft']['saved'])
        assert all_drafts(transferred)[ckey] == equal and transferred['pending'] == []
        save('atomic-unbound-transfer.json', transferred)
        # Close immediately after a real editor change, without waiting for the
        # debounce ACK. Default close must flush that exact latest revision.
        A.select('C'); entered = A.text('composer', '\nправка прямо перед закрытием')
        # A normal click positions the caret; it is not an implicit End key.
        # Prove the complete requested edit is present, then preserve EXACTLY
        # the editor's admitted result across the close/IO boundary.
        latest = draft(entered, ckey)['text']
        assert '\nправка прямо перед закрытием' in latest and latest != equal
        save('latest-admitted-edit-before-close.json', dict(view=entered, exact_latest_text=latest, caret_not_forced_to_end=True))
        A.close(); assert A.closure['reports'][0]['draft_flush_confirmed']
        A = start('A-after-flush')
        final = A.wait(lambda v: all_drafts(v).get(bkey) == merged and all_drafts(v).get(ckey) == latest)
        assert identity(A.home) == before_identity and final['pending'] == []
        A.select('C'); A.click('draft-discard')
        saved(A, ckey, '')
        save('exact-discard-and-final.json', A.inspect())
        save('final-render.json', A.screenshot())
        A.select('C')
        retry_text = 'Последняя правка переживает временный отказ файла'
        with ComposerReadLock(A):
            A.text('composer', retry_text)
            A.wait(lambda v: not v['composer_available'], 15)
            seq = A.command('close'); A.until(lambda e: e.get('kind') == 'frame' and e['seq'] == seq)
            A.click('close-confirm')
            failed_close = A.wait(lambda v: v['draft_close_error'] is not None)
            assert not failed_close['closing'] and draft(failed_close, ckey)['text'] == retry_text
            save('actual-sharing-close-error.json', failed_close)
            save('sharing-error-render.json', A.screenshot())
        A.click('close-confirm')  # exact readback/reconcile, then actual flush
        A.close()
        assert A.closure['reports'][0]['draft_flush_confirmed'] and not A.closure['reports'][0]['draft_explicit_unsaved']
        A = start('A-after-retry'); retried = saved(A, ckey, retry_text)
        assert identity(A.home) == before_identity
        save('actual-sharing-retry-and-reopen.json', dict(passed=True, after=retried, previous_error=failed_close, original_requests_untouched=True))
        A.close()
        # Deliberately corrupt only a conclusively closed disposable C store.
        # Preserve its ciphertext as failure evidence; never reset to an empty
        # store or treat history authority as composer/send authority.
        cipher = C.home / 'composer/state.dpapi'
        original_cipher = cipher.read_bytes()
        (out / 'C-before-corruption.dpapi').write_bytes(original_cipher)
        damaged = original_cipher[:len(original_cipher) // 2]
        cipher.write_bytes(damaged)
        C = gui.Window(exe, out, 'C-corrupt', end, background=True)
        actors.append(C); C.create()
        C.wait(lambda v: not v['composer_loading'] and not v['composer_available'])
        C.select('A'); assert C.history() == c_history_before
        C.text('composer', 'только в окне при повреждённом хранилище')
        volatile = C.wait(lambda v: v['draft_bytes'].get(v['selected'], 0) > 0)
        assert C.widget('send') and not C.widget('send')['enabled']
        save('corrupt-history-preserved-volatile.json', volatile)
        save('corrupt-render.json', C.screenshot())
        seq = C.command('close'); C.until(lambda e: e.get('kind') == 'frame' and e['seq'] == seq)
        C.click('close-confirm')
        C.wait(lambda v: v['draft_close_error'] is not None)
        C.click('close-back')
        back = C.inspect()
        assert back['draft_bytes'] == volatile['draft_bytes'] and not back['closing']
        seq = C.command('close'); C.until(lambda e: e.get('kind') == 'frame' and e['seq'] == seq)
        C.click('close-confirm'); C.wait(lambda v: v['draft_close_error'] is not None)
        C.click('close-unsaved')
        C.process.stdin.close(); C.process.wait(timeout=60); C.close()
        report = C.closure['reports'][0]
        assert report['draft_explicit_unsaved'] and not report['draft_flush_confirmed']
        assert cipher.read_bytes() == damaged, 'Unreadable store was reset or rewritten'
        save('corrupt-isolation-explicit-close.json', dict(passed=True, history=c_history_before, close=report,
                                                         before_sha256=hashlib.sha256(original_cipher).hexdigest(), damaged_sha256=hashlib.sha256(damaged).hexdigest(),
                                                         body_abandoned_explicitly=True, lossless_close=False))
        # A separate short signed-permission fixture makes expiry real, without
        # changing clocks, signed bytes, A's future runtime fixture or Windows.
        D = gui.Window(exe, out, 'D', end, ttl=120, background=True)
        E = gui.Window(exe, out, 'E', end, ttl=120, background=True)
        actors.extend([D, E]); D.create(); E.create()
        save('expired-pair-decisions.json', gui.pair(D, E, 'E', fresh_stale_decisions=True))
        D.select('E'); E.select('A')
        _, expiry_message = D.send('history-remains-independent-of-expired-draft')
        E.wait(lambda v: any(r['request_id'] == expiry_message['request_id'] for r in v['history']))
        D.wait(lambda v: v['draft_bytes'].get(v['selected']) == 0)
        expired = wait_expired(D, 'E')
        expired_key = expired['selected']
        expired_text = 'Черновик после окончания разрешения\nне отправлять автоматически'
        D.text('composer', expired_text); saved(D, expired_key, expired_text)
        expired_before = D.inspect(); expired_identity = identity(D.home); expired_history = D.history()
        assert not D.widget('send')['enabled']
        # A delivered receipt may remain in this window's presenter. Saving a
        # draft must create NO NEW request, not erase that prior real receipt.
        assert all(p['request_id'] == expiry_message['request_id'] for p in expired_before['pending'])
        E.close(); D.close()
        D = gui.Window(exe, out, 'D-reopened', end, ttl=120, background=True)
        actors.append(D); D.create(); D.select('E')
        expired_after = saved(D, expired_key, expired_text)
        assert not D.widget('send')['enabled']
        assert all(p['request_id'] == expiry_message['request_id'] for p in expired_after['pending'])
        assert identity(D.home) == expired_identity and D.history() == expired_history
        assert all(not x['permission_current'] for c in expired_after['contacts'] if c['label'] == 'E' for x in c['contexts'])
        save('actual-expiry-draft-reopen.json', dict(passed=True, before=expired_before, after=expired_after, history=expired_history, no_permission_or_request_created=True))
        save('expired-draft-render.json', D.screenshot()); D.close()
        save('result.json', dict(passed=True, actual_egui_gpu=True, actual_current_user_dpapi=True, physical_network=False, background=True,
                                 equal_context_drafts=True, utf8_boundary_bytes=4096, explicit_transfer=True, close_debounce_flush=True,
                                 same_identity=True, automatic_sends=0, actual_sharing_retry_close=True, corrupt_history_isolation=True, explicit_unsaved_close=True, real_expired_draft_reopen=True, latency_qualified=False))
    except Exception as error:
        failures.append(dict(error=repr(error), traceback=traceback.format_exc()))
        save('failure.json', failures)
        print(traceback.format_exc(), flush=True)
    finally:
        for actor in reversed(actors):
            try: actor.close()
            except Exception as error: cleanup_errors.append(dict(actor=actor.name, error=repr(error)))
        save('closures.json', dict(actors=[a.closure for a in actors], errors=cleanup_errors))
        if failures or cleanup_errors:
            save('result.json', dict(passed=False, failures=failures, cleanup_errors=cleanup_errors))
            raise SystemExit(1)


if __name__ == '__main__':
    main()
