"""Finite contact setup/retirement qualification through the existing egui API.

Disposable accounts only; run in test-peer-chat-desktop.ps1's owned Job.
No OS input, clipboard, personal profiles or network settings.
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
draft_spec = importlib.util.spec_from_file_location('draft_status_fixture', ROOT / 'scripts/test-peer-chat-drafts.py')
draft_fixture = importlib.util.module_from_spec(draft_spec)
draft_spec.loader.exec_module(draft_fixture)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--seconds', type=int, default=1440)
    parser.add_argument('--background', action='store_true', required=True)
    args = parser.parse_args()
    out = args.evidence.resolve()
    assert ROOT / '.tmp/usable-peer-chat' in out.parents
    out.mkdir(exist_ok=False)
    exe = args.exe.resolve()
    assert exe == ROOT / '.tmp/usable-peer-chat/gui-bin/kilogram-windows.exe'
    end = time.perf_counter() + args.seconds
    actors, failures, cleanup_errors = [], [], []

    def save(name, value):
        (out / name).write_text(json.dumps(value, ensure_ascii=False, indent=2)+'\n', encoding='utf-8')

    def start(name, directory=None):
        actor = gui.Window(exe, out, name, end, directory=directory, background=True)
        actors.append(actor)
        actor.create()
        actor.wait(lambda v: v['composer_available'] and not v['composer_loading'])
        return actor

    def contact(view, label):
        return next((c for c in view['contacts'] if c['label'] == label), None)

    def saved(actor, key, text):
        return actor.wait(lambda v: any(d['context'] == key and d['text'] == text and d['saved'] for d in v['drafts']))

    def saved_unbound(actor, text):
        return actor.wait(lambda v: v['unbound_draft']['text'] == text and v['unbound_draft']['saved'])

    def approve(actor, label):
        actor.wait(lambda v: v['decision'] is not None)
        if not actor.widget('decision-accept'):
            actor.click('decision-open')
        actor.click('decision-accept')
        return actor.wait(lambda v: contact(v, label) is not None and contact(v, label)['approved'])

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

    def identity(actor):
        header = json.loads((actor.home / 'setup.json').read_text(encoding='utf-8'))
        public = header['public']
        return dict(public=public, local_id=header['local_id'],
                    keys={k: hashlib.sha256(Path(public[k]).read_bytes()).hexdigest()
                          for k in ('credential_file', 'certificate_file', 'authority_file', 'device_list_file', 'receipt_file')})

    try:
        A, B, C = start('A'), start('B'), start('C')
        save('AB-decisions.json', gui.pair(A, B, 'B', fresh_stale_decisions=True))
        A.select('B'); B.select('A')
        _, initial = A.send('contact-flow-initial-AB')
        B.wait(lambda v: any(r['request_id'] == initial['request_id'] for r in v['history']))

        A.add('C'); link = A.invitation(); C.add('A', link); link = None
        approve(C, 'A')
        waiting = C.wait(lambda v: contact(v, 'A') is not None and contact(v, 'A')['approved']
                         and not contact(v, 'A')['needs_decision'] and v['decision'] is None
                         and contact(v, 'A')['setup_phase'] == 'peer_reply')
        assert not C.widget('decision-open'), 'A completed preview is offered again'
        save('joiner-awaiting-peer.json', waiting)
        save('awaiting-peer-render.json', C.screenshot())
        pending = A.wait(lambda v: contact(v, 'C') is not None and contact(v, 'C')['needs_decision'])
        relationship = contact(pending, 'C')['relationship']
        equal = 'Одинаковый текст — разные защищённые черновики'
        ckey = C.select('A')['selected']
        C.text('composer', equal); saved(C, ckey, equal)
        assert not C.widget('send')['enabled'], 'Uninitialized new conversation accepted a send'
        c_identity = identity(C)
        C.close()
        C = start('C-reopened')
        C.select('A')
        reopened_wait = saved(C, ckey, equal)
        assert identity(C) == c_identity and reopened_wait['decision'] is None
        assert contact(reopened_wait, 'A')['approved'] and not contact(reopened_wait, 'A')['needs_decision']
        save('same-invitation-joiner-reopen.json', dict(before=waiting, after=reopened_wait, identity_unchanged=True, no_new_invitation=True))

        # A's pending C is not approved by selecting B or receiving its traffic.
        A.select('B'); B.select('A')
        _, concurrent = B.send('B-delivers-while-C-awaits-A')
        delivered_while_pending = A.wait(lambda v: any(r['request_id'] == concurrent['request_id'] for r in v['history'])
                                       and contact(v, 'C') is not None and not contact(v, 'C')['approved'])
        bkey = delivered_while_pending['selected']
        save('B-delivery-while-C-pending.json', delivered_while_pending)
        A.text('composer', equal); saved(A, bkey, equal)
        A.click('unbound-open'); A.text('unbound-composer', equal); saved_unbound(A, equal)
        a_identity = identity(A)
        B.close()
        A.select('B')
        offline = send_staged(A, equal)
        before_restart = A.history()
        original = next(r for r in before_restart if r['request_id'] == offline['request_id'])
        assert original['event_id'] and not original['incoming']
        A.wait(lambda v: any(p['request_id'] == original['request_id'] and p['event_id'] == original['event_id']
                            and p['state'] == 'Materialized' for p in v['pending']))
        saved_unbound(A, equal)
        save('original-before-restart.json', dict(original=original, view=A.inspect(), history=before_restart))
        A.close()
        A = start('A-reopened')
        A.select('B')
        after_restart = A.history()
        # A materialized intent is retired by Recovery::reconcile: the runtime
        # history/outbox owns subsequent delivery. A new presenter therefore
        # need not recreate its predecessor's ephemeral `pending` projection.
        # Require the exact authenticated original history BEFORE B returns.
        retained = A.wait(lambda v: any(r['request_id'] == original['request_id'] and r['event_id'] == original['event_id']
                                      and r['text'] == original['text'] and not r['incoming'] for r in v['history']))
        assert core(before_restart) == core(after_restart) and identity(A) == a_identity
        assert retained['unbound_draft']['text'] == equal and retained['unbound_draft']['saved']
        assert contact(retained, 'C') is not None and not contact(retained, 'C')['approved']
        save('original-after-restart-before-B-return.json', dict(original=original, view=retained, history=after_restart))
        B = start('B-reopened')
        B.select('A'); B.live('A'); A.live('B')
        B.wait(lambda v: any(r['request_id'] == original['request_id'] and r['event_id'] == original['event_id'] for r in v['history']))

        pending_again = A.wait(lambda v: contact(v, 'C') is not None and contact(v, 'C')['needs_decision'], 120)
        assert contact(pending_again, 'C')['relationship'] == relationship
        A.click('contact:' + relationship)
        A.wait(lambda v: v['decision'] is not None and v['decision']['relationship'] == relationship)
        save('fresh-inviter-decision-after-reopen.json', A.inspect())
        approve(A, 'C')
        A.live('C'); C.live('A'); A.select('C'); C.select('A')
        ready = saved(C, ckey, equal)
        assert ready['decision'] is None and not contact(ready, 'A')['needs_decision']
        assert C.history() == [], 'The protected draft was sent during setup'
        save('completed-same-invitation.json', dict(A=A.inspect(), C=ready, draft_not_sent=True))
        save('queue-ready-render.json', A.screenshot())
        sent = send_staged(C, equal)
        A.wait(lambda v: any(r['request_id'] == sent['request_id'] for r in v['history']))
        _, reply = A.send('contact-flow-AC-reply')
        C.wait(lambda v: any(r['request_id'] == reply['request_id'] for r in v['history']))
        saved_unbound(A, equal)
        A.select('B'); B.select('A')
        _, later = B.send('B-remains-usable-after-C-completes')
        A.wait(lambda v: any(r['request_id'] == later['request_id'] for r in v['history']))
        ab_a, ab_b = A.history(), B.history()
        A.select('C'); ac_a, ac_c = A.history(), C.history()
        assert len(ab_a) == len(ab_b) == 4 and len(ac_a) == len(ac_c) == 2
        assert core(ab_a) == core(ab_b) and core(ac_a) == core(ac_c)
        assert len({r['request_id'] for r in ab_a + ac_a}) == 6
        assert sum(r['request_id'] == original['request_id'] for r in ab_b) == 1
        save('exact-histories.json', dict(AB_A=ab_a, AB_B=ab_b, AC_A=ac_a, AC_C=ac_c, original=original))

        # A pending invitation has its own new relationship, never an old label's
        # identity. Its cancellation does not clear unrelated protected text.
        cancelled = []
        for _ in range(2):
            A.add('Cancel')
            pending_cancel = A.wait(lambda v: contact(v, 'Cancel') is not None
                                    and contact(v, 'Cancel')['setup_phase'] == 'invitation')
            cancelled.append(contact(pending_cancel, 'Cancel')['relationship'])
            A.click('cancel-invitation')
            A.wait(lambda v: contact(v, 'Cancel') is None)
            saved_unbound(A, equal)
        assert cancelled[0] != cancelled[1]
        save('cancel-and-same-label-new-subject.json', dict(passed=True, relationships=cancelled, unrelated_draft_preserved=True))
        A.close(); B.close(); C.close()

        # Reuse a conclusively closed synthetic signed-expiry fixture in place.
        # Its current image must show expiry, retain history/draft and never renew
        # implicitly. No profile/DB/key copy or clock modification is used.
        prior = ROOT / '.tmp/usable-peer-chat/gui-public-protected-drafts-08'
        previous = json.loads((prior / 'gui-public-case/actual-expiry-draft-reopen.json').read_text(encoding='utf-8-sig'))
        assert previous['passed'] and json.loads((prior/'outer.json').read_text(encoding='utf-8-sig'))['passed']
        D = start('D-expired', directory=prior / 'gui-public-case/D')
        D.select('E')
        expired = D.wait(lambda v: contact(v, 'E') is not None and 'истекло' in contact(v, 'E')['setup_status'])
        old_context = previous['after']['selected']
        old_draft = next(d['text'] for d in previous['after']['drafts'] if d['context'] == old_context)
        saved(D, old_context, old_draft)
        assert D.history() == previous['history'] and not D.widget('send')['enabled']
        assert expired['decision'] is None
        save('actual-expired-setup.json', dict(passed=True, view=expired, history=previous['history'], original_draft=old_draft, no_automatic_renewal=True))
        expiry_label = 'Разрешение истекло. История доступна локально.'
        assert expired['selected_setup_status'] == expiry_label
        # Actual sidebar input complements the native renderer's deliberately
        # different per-context observations. Here both signed contexts really
        # are expired; do not pretend they have different live network routes.
        legacy = contact(expired, 'E')
        secondary = legacy['contexts'][1]['context']
        if not D.widget('secondary:' + legacy['relationship']):
            D.click('secondary-toggle:' + legacy['relationship'])
        D.click('secondary:' + legacy['relationship'])
        switched = D.wait(lambda v: v['selected'] == secondary and v['selected_setup_status'] == expiry_label)
        D.select('E')
        primary_again = saved(D, old_context, old_draft)
        assert primary_again['selected_setup_status'] == expiry_label
        save('actual-primary-secondary-selection.json', dict(primary=expired, secondary=switched, primary_again=primary_again,
             actual_sidebar_input=True, different_context_observations_modelled_only_in_native=True))
        save('expired-setup-render.json', D.screenshot())
        # Existing exact disposable file-handle fixture keeps the new revision
        # unacknowledged. No OS settings/clock or composer algorithm changes.
        delta = '\nНовая правка ещё не подтверждена'
        with draft_fixture.ComposerReadLock(D):
            unacked = D.text('composer', delta)
            current = next(d for d in unacked['drafts'] if d['context'] == old_context)
            edit = current['text']
            assert delta in edit and edit != old_draft and not current['saved']
            assert current['status'] != 'Черновик сохранён на этом устройстве'
            assert unacked['selected_setup_status'] == expiry_label
            save('expired-unacknowledged-edit.json', unacked)
            save('expired-unacknowledged-render.json', D.screenshot())
            D.wait(lambda v: not v['composer_available'], 15)
            seq = D.command('close'); D.until(lambda e: e.get('kind') == 'frame' and e['seq'] == seq)
            D.click('close-confirm')
            blocked = D.wait(lambda v: v['draft_close_error'] is not None)
            D.click('close-back')
            back = D.inspect()
            assert not back['closing'] and next(d for d in back['drafts'] if d['context'] == old_context)['text'] == edit
            save('expired-close-error-back.json', dict(error=blocked, back=back))
        D.click('draft-check')
        saved(D, old_context, edit)
        # Leave this reused synthetic fixture's original body intact for later
        # qualification. This is an explicit ordinary edit, never a DB reset.
        D.click('draft-discard'); saved(D, old_context, '')
        D.text('composer', old_draft); saved(D, old_context, old_draft)
        D.click('unbound-open')
        unbound = D.wait(lambda v: v['selected'] is None and v['focused_contact'] is None)
        assert not D.widget('setup-status'), 'An unbound draft still appears addressed to a saved contact'
        assert any(d['context'] == old_context and d['text'] == old_draft and d['saved'] for d in unbound['drafts'])
        save('explicit-unbound-is-not-contact.json', unbound)
        D.close()
        # The already-Ready unavailable C fixture is also genuinely expired by
        # signed time. Reuse it in place; do not corrupt/reset/copy another DB.
        old_corrupt = json.loads((prior / 'gui-public-case/corrupt-isolation-explicit-close.json').read_text(encoding='utf-8-sig'))
        directory = prior / 'gui-public-case/C'
        cipher = directory / 'profile/composer/state.dpapi'
        header_path = directory / 'profile/setup.json'
        cipher_digest = hashlib.sha256(cipher.read_bytes()).hexdigest()
        header = json.loads(header_path.read_text(encoding='utf-8'))
        assert old_corrupt['passed'] and cipher_digest == old_corrupt['damaged_sha256']
        assert header['version'] == 3 and header['composer']['ready']
        F = gui.Window(exe, out, 'F-expired-unavailable', end, directory=directory, background=True)
        actors.append(F); F.create()
        F.wait(lambda v: not v['composer_loading'] and not v['composer_available'])
        F.select('A')
        F.wait(lambda v: v['selected_setup_status'] == expiry_label)
        history = F.history()
        assert history == old_corrupt['history'] and history
        prior_pending = F.inspect()['pending']
        body = 'Истёкшее разрешение; новая правка только в окне'
        volatile = F.text('composer', body)
        current = next(d for d in volatile['drafts'] if d['context'] == volatile['selected'])
        assert current['text'] == body and not current['saved'] and current['status'] == 'Черновик пока только в этом окне'
        assert volatile['selected_setup_status'] == expiry_label and not F.widget('send')['enabled']
        assert volatile['history'] == history and volatile['pending'] == prior_pending and volatile['decision'] is None
        save('expired-ready-unavailable.json', dict(view=volatile, history=history, ciphertext_sha256=cipher_digest))
        save('expired-ready-unavailable-render.json', F.screenshot())
        seq = F.command('close'); F.until(lambda e: e.get('kind') == 'frame' and e['seq'] == seq)
        F.click('close-confirm'); blocked = F.wait(lambda v: v['draft_close_error'] is not None)
        F.click('close-back'); back = F.inspect()
        assert back['draft_bytes'] == volatile['draft_bytes'] and not back['closing']
        # Starting close revokes the old visible target. Back preserves drafts,
        # not authority to silently reselect that target. Read history after a
        # fresh ordinary selection, rather than misreading an unbound viewport.
        F.select('A')
        assert F.history() == history
        reselected = F.inspect()
        assert reselected['selected'] == volatile['selected'] and reselected['pending'] == prior_pending
        assert next(d for d in reselected['drafts'] if d['context'] == reselected['selected'])['text'] == body
        seq = F.command('close'); F.until(lambda e: e.get('kind') == 'frame' and e['seq'] == seq)
        F.click('close-confirm'); F.wait(lambda v: v['draft_close_error'] is not None)
        F.click('close-unsaved'); F.process.stdin.close(); F.process.wait(timeout=60); F.close()
        assert F.closure['reports'][0]['draft_explicit_unsaved'] and not F.closure['reports'][0]['draft_flush_confirmed']
        assert hashlib.sha256(cipher.read_bytes()).hexdigest() == cipher_digest
        assert json.loads(header_path.read_text(encoding='utf-8')) == header
        save('expired-ready-unavailable-close.json', dict(passed=True, error=blocked, back=back, reselected=reselected, closure=F.closure,
             ciphertext_unchanged=True, header_unchanged=True, no_new_original=True))
        save('result.json', dict(passed=True, actual_egui_gpu=True, actual_owner_DPAPI=True, physical_network=False, latency_qualified=False,
             current_GUI_sha256=hashlib.sha256(exe.read_bytes()).hexdigest(), same_invitation_reopen=True, delayed_approval=True,
             obsolete_card_absent_after_joiner_preview=True, other_contact_delivered_while_pending=True,
             protected_original_before_and_after_restart_before_peer_return=True, offline_original_automatic_delivery=True,
             AB_rows=4, AC_rows=2, protected_drafts_retained=True, cancellation_and_same_label_replacement=True, actual_signed_expiry=True,
             expired_unacknowledged_edit=True, expired_ready_unavailable=True, actual_close_error_back=True, explicit_unsaved_close=True))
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
