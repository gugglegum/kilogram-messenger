"""Bounded real offscreen egui/GPU Unicode, protected drafts and delivery.

No OS input, installed fonts, personal profiles or physical-network claim.
Run only in test-peer-chat-desktop.ps1's owned native Job.
"""
import argparse
import hashlib
import importlib.util
import json
import time
import traceback
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('desktop_driver', ROOT / 'scripts/test-peer-chat-desktop.py')
gui = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gui)
gui.BACKGROUND = True

MIXED = 'Привет / Latin\n第二行 中文 漢字 🙂 😀 🦀 🫶 🫠\né e\u0301 | ❤\ufe0e ❤\ufe0f | 👩\u200d💻'
C_BODY = '/accept — другой адресат 中文 🙂\nかな カナ 한글; é e\u0301'
UNBOUND = 'Без адресата 第二行 🙂 e\u0301'
LONG = 'Начало 中文 🙂\n' + ('Длинная строка 漢字 🙂 é e\u0301 — ' * 34) + '\nКонец 第二行 🫶'
LONG_DRAFT = '\n'.join(f'{i:02} 中文 漢字 🙂 é e\u0301' for i in range(24))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--seconds', type=int, default=1440)
    parser.add_argument('--background', action='store_true', required=True)
    args = parser.parse_args()
    out, exe = args.evidence.resolve(), args.exe.resolve()
    assert ROOT / '.tmp/usable-peer-chat' in out.parents
    assert exe == ROOT / '.tmp/usable-peer-chat/gui-bin/kilogram-windows.exe'
    assert all(0 < len(s.encode('utf-8')) <= 4096 for s in (MIXED, C_BODY, UNBOUND, LONG, LONG_DRAFT))
    out.mkdir(exist_ok=False)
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

    def saved(actor, key, text):
        return actor.wait(lambda v: any(d['context'] == key and d['text'] == text and d['saved'] for d in v['drafts']))

    def unbound_saved(actor):
        return actor.wait(lambda v: v['unbound_draft']['text'] == UNBOUND and v['unbound_draft']['saved'])

    def identity(actor):
        header = json.loads((actor.home / 'setup.json').read_text(encoding='utf-8'))
        public = header['public']
        return dict(public=public, local_id=header['local_id'],
                    keys={k: hashlib.sha256(Path(public[k]).read_bytes()).hexdigest()
                          for k in ('credential_file', 'certificate_file', 'authority_file', 'device_list_file', 'receipt_file')})

    def send_staged(actor, text):
        before = actor.inspect()
        key = before['selected']
        known = {r['request_id'] for r in before['history']} | {p['request_id'] for p in before['pending']}
        assert any(d['context'] == key and d['text'] == text for d in before['drafts'])
        actor.click('send')
        view = actor.wait(lambda v: any(p['context'] == key and p['request_id'] not in known and p['text'] == text
                                      and p['state'] in ('Queued', 'Materialized', 'Delivered') for p in v['pending'])
                          or any(r['request_id'] not in known and r['text'] == text and not r['incoming'] for r in v['history']), 40)
        candidates = [p for p in view['pending'] if p['context'] == key and p['request_id'] not in known and p['text'] == text]
        if candidates:
            return candidates[0]
        return next(r for r in view['history'] if r['request_id'] not in known and r['text'] == text and not r['incoming'])

    def core(rows):
        return sorted((r['event_id'], r['request_id'], r['role'], r['text']) for r in rows)

    try:
        save('corpus.json', {k: dict(text=s, utf8_hex=s.encode('utf-8').hex(), scalars=[f'U+{ord(c):04X}' for c in s])
                             for k, s in dict(mixed=MIXED, other_contact=C_BODY, unbound=UNBOUND, long=LONG, long_draft=LONG_DRAFT).items()})
        A, B, C = start('A'), start('B'), start('C')
        save('AB-decisions.json', gui.pair(A, B, 'B中文', fresh_stale_decisions=True))
        save('AC-decisions.json', gui.pair(A, C, 'C漢字', fresh_stale_decisions=True))
        a_identity = identity(A)
        bkey = A.select('B中文')['selected']
        A.text('composer', MIXED); saved(A, bkey, MIXED)
        save('mixed-composer-render.json', A.screenshot())
        ckey = A.select('C漢字')['selected']
        assert ckey != bkey
        A.text('composer', C_BODY); saved(A, ckey, C_BODY)
        A.click('unbound-open'); A.text('unbound-composer', UNBOUND); unbound_saved(A)
        before = A.inspect()
        A.close()
        A = start('A-drafts-reopened')
        assert identity(A) == a_identity
        A.select('B中文'); after_b = saved(A, bkey, MIXED)
        assert A.history() == []
        save('reopened-mixed-composer-render.json', A.screenshot())
        A.select('C漢字'); after_c = saved(A, ckey, C_BODY)
        assert A.history() == []
        unbound_saved(A)
        save('protected-drafts-reopened.json', dict(before=before, after_B=after_b, after_C=after_c,
             identity=a_identity, exact_same_contexts=True, no_automatic_send=True))
        save('other-contact-render.json', A.screenshot())

        # Send the saved original once while B is closed, then restart its
        # sender. The exact same ID/event/body must survive before B returns.
        B.close()
        A.select('B中文')
        original_send = send_staged(A, MIXED)
        before_restart = A.history()
        original = next(r for r in before_restart if r['request_id'] == original_send['request_id'])
        assert original['text'] == MIXED and original['event_id'] and not original['incoming']
        A.wait(lambda v: any(p['request_id'] == original['request_id'] and p['event_id'] == original['event_id']
                            and p['state'] == 'Materialized' for p in v['pending']))
        saved(A, ckey, C_BODY); unbound_saved(A)
        save('original-before-restart.json', dict(tick=time.perf_counter(), original=original, view=A.inspect(), history=before_restart))
        A.close()
        A = start('A-original-reopened')
        A.select('B中文')
        after_restart = A.history()
        assert identity(A) == a_identity and core(before_restart) == core(after_restart)
        save('original-after-restart-before-B-return.json', dict(tick=time.perf_counter(), original=original, view=A.inspect(), history=after_restart))
        B = start('B-reopened')
        save('B-return.json', dict(tick=time.perf_counter(), pid=B.process.pid))
        B.select('A'); B.live('A'); A.live('B中文')
        B.wait(lambda v: any(r['request_id'] == original['request_id'] and r['event_id'] == original['event_id'] and r['text'] == MIXED for r in v['history']))
        save('incoming-mixed-history-render.json', B.screenshot())

        # One long incoming body exercises real bubble wrapping in the final
        # GPU path. Native production-boundary input separately checks wheels.
        _, long_send = B.send(LONG)
        A.wait(lambda v: any(r['request_id'] == long_send['request_id'] and r['text'] == LONG for r in v['history']))
        assert A.widget('send')['eligible_center'] and A.widget('composer')['eligible_center']
        save('long-wrapped-history-render.json', A.screenshot())
        A.select('C漢字'); C.select('A')
        saved(A, ckey, C_BODY)
        c_send = send_staged(A, C_BODY)
        C.wait(lambda v: any(r['request_id'] == c_send['request_id'] and r['text'] == C_BODY for r in v['history']))
        save('C-literal-slash-history-render.json', C.screenshot())
        A.wait(lambda v: v['draft_bytes'].get(ckey, 0) == 0)
        A.text('composer', LONG_DRAFT); saved(A, ckey, LONG_DRAFT)
        assert A.widget('send')['enabled'] and A.widget('send')['eligible_center']
        save('long-draft-controls-render.json', A.screenshot())
        A.select('B中文'); A.select('C漢字'); saved(A, ckey, LONG_DRAFT)
        unbound_saved(A)
        A.select('B中文'); ab_a, ab_b = A.history(), B.history()
        A.select('C漢字'); ac_a, ac_c = A.history(), C.history()
        assert len(ab_a) == len(ab_b) == 2 and len(ac_a) == len(ac_c) == 1
        assert core(ab_a) == core(ab_b) and core(ac_a) == core(ac_c)
        assert len({r['request_id'] for r in ab_a + ac_a}) == 3
        assert [r['text'] for r in ab_a] == [MIXED, LONG]
        assert ac_a[0]['text'] == C_BODY
        assert all(r['incoming'] == (r['text'] == LONG) for r in ab_a)
        assert all(r['incoming'] == (r['text'] == MIXED) for r in ab_b)
        assert not ac_a[0]['incoming'] and ac_c[0]['incoming']
        save('exact-histories.json', dict(AB_A=ab_a, AB_B=ab_b, AC_A=ac_a, AC_C=ac_c, original=original))
        save('final-drafts.json', A.inspect())
        for actor in (A, B, C): actor.close()
        save('result.json', dict(passed=True, current_GUI_sha256=hashlib.sha256(exe.read_bytes()).hexdigest(),
             actual_egui_GPU=True, actual_DPAPI=True, exact_UTF8=True, draft_reopen=True, original_before_B_return=True,
             automatic_offline_delivery=True, AB_rows=2, AC_rows=1, unique_messages=3,
             real_contact_switch=True, long_wrap_and_controls=True, native_scroll_separate=True,
             color_emoji=False, ZWJ_ligatures=False, physical_network=False, latency_qualified=False, IME=False))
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
