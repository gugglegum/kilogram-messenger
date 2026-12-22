"""Finite disposable public eframe/widget qualification, not an OS UI agent.

Run only in the accompanying native Job wrapper. The GUI's opt-in debug adapter
injects production RawInput and reports GPU readback separately from model ACK.
Invitations remain in memory; recovery words are never exported or captured.
"""
import argparse, hashlib, json, math, os, socket, subprocess, threading, time, traceback, uuid
from pathlib import Path

ROOT=Path(__file__).resolve().parents[1]
BACKGROUND=False

def background_observer(path,deadline):
    import importlib.util
    spec=importlib.util.spec_from_file_location('peer_chat_gui_background',ROOT/'scripts/peer_chat_gui_background.py')
    module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
    return module.BackgroundObservation(path,deadline)

class Window:
    def __init__(self,exe,out,name,deadline,ttl=1800,extra_env=None,directory=None,background=None):
        self.exe,self.out,self.name,self.deadline=exe,out,name,deadline
        self.directory=(directory or out/name.split('-')[0]).resolve();self.directory.mkdir(parents=True,exist_ok=True)
        assert ROOT/'.tmp/usable-peer-chat' in self.directory.parents and self.directory.relative_to(ROOT/'.tmp/usable-peer-chat').parts[0].startswith('gui-public-')
        self.home=self.directory/'profile';self.events=[];self.condition=threading.Condition();self.seq=0;self.scope=None;self.frame=None;self.closed=False;self.closure=None;self.cleaning_up=False
        self.log=(out/(name+'.jsonl')).open('x',encoding='utf-8');self.stderr=(out/(name+'.stderr.bin')).open('xb')
        env=dict(os.environ,KILOGRAM_GUI_QUALIFICATION='1',KILOGRAM_TEST_ACCOUNT_STAGES='1',KILOGRAM_PEER_PERMISSION_SECONDS=str(ttl))
        if extra_env:env.update(extra_env)
        background=BACKGROUND if background is None else background
        self.background_observation=background_observer(out/(name+'-background.json'),deadline) if background else None
        command=[str(exe),'--profile',str(self.home),'--qualification-case',str(self.directory)]
        if self.background_observation:command+=['--qualification-background',*map(str,self.background_observation.position)]
        self.process=subprocess.Popen(command,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=self.stderr,env=env,creationflags=subprocess.BELOW_NORMAL_PRIORITY_CLASS|subprocess.CREATE_NO_WINDOW)
        if self.background_observation:self.background_observation.bind(self.process)
        self.reader=threading.Thread(target=self.read,name='gui-read-'+name,daemon=True);self.reader.start()
        try:
            _,hello=self.until(lambda e:e.get('kind')=='hello',15);self.scope=hello['scope']
            assert hello['pid']==self.process.pid and hello['real_eframe'] and hello['raw_input_only']
            assert hello.get('background',False)==bool(background),'Background opt-in was not acknowledged'
        except Exception as primary:
            if self.background_observation:
                try:self.background_observation.finish()
                except Exception as diagnostic:primary.add_note('Separate background diagnostic failure: '+repr(diagnostic))
            raise
    def read(self):
        try:
            for raw in self.process.stdout:
                assert len(raw)<=1024*1024,'GUI output bound'
                when=time.perf_counter();event=json.loads(raw)
                saved=event if event.get('kind')!='private-copied-invitation' else dict(kind='private-copied-invitation',redacted=True)
                self.log.write(json.dumps(dict(tick=when,event=saved),ensure_ascii=False)+'\n');self.log.flush()
                with self.condition:self.events.append((when,event));self.condition.notify_all()
        except Exception as error:
            with self.condition:self.events.append((time.perf_counter(),dict(kind='driver-error',error=repr(error))));self.condition.notify_all()
        finally:
            with self.condition:self.events.append((time.perf_counter(),dict(kind='eof')));self.condition.notify_all()
    def mark(self):
        with self.condition:return len(self.events)
    def until(self,predicate,seconds=30,since=0):
        cutoff=min(self.deadline-60,time.perf_counter()+seconds)
        with self.condition:
            index=since
            while True:
                if self.background_observation and not self.cleaning_up:self.background_observation.check()
                for when,event in self.events[index:]:
                    if predicate(event):return when,event
                    if event.get('kind') in ('eof','driver-error','qualification-refused'):
                        raise RuntimeError(self.name+' stopped/refused before required observation: '+json.dumps(event,ensure_ascii=False))
                index=len(self.events);left=cutoff-time.perf_counter()
                if left<=0:
                    if self.background_observation:self.background_observation.checkpoint()
                    raise TimeoutError(self.name+' GUI observation deadline; last kinds='+str([e.get('kind') for _,e in self.events[-8:]]))
                self.condition.wait(min(.1,left))
    def command(self,kind,**fields):
        assert self.scope is not None and not self.closed
        self.seq+=1;packet=dict(scope=self.scope,seq=self.seq,command=dict(kind=kind,**fields))
        encoded=json.dumps(packet,ensure_ascii=False,separators=(',',':')).encode('utf-8')+b'\n';assert len(encoded)<=32768
        self.process.stdin.write(encoded);self.process.stdin.flush();return self.seq
    def inspect(self):
        seq=self.command('inspect');_,frame=self.until(lambda e:e.get('kind')=='frame' and e['seq']==seq)
        self.frame=frame
        if self.background_observation and not self.cleaning_up:
            assert frame['view']['background'] and frame['view']['modeled_local_focus'] and frame['view']['native_focused'] is False
        return frame['view']
    def wait(self,predicate,seconds=120):
        cutoff=min(self.deadline-60,time.perf_counter()+seconds)
        while time.perf_counter()<cutoff:
            view=self.inspect()
            if predicate(view):return view
            if view.get('lifecycle')=='Failed':raise RuntimeError(self.name+' failed: '+str(view.get('problem')))
            time.sleep(.025)
        raise TimeoutError(self.name+' condition deadline')
    def widget(self,tag):
        assert self.frame is not None
        return next((w for w in self.frame['widgets'] if w['tag']==tag),None)
    def ready_widget(self,tag,seconds=30):
        self.wait(lambda _:bool(self.widget(tag) and self.widget(tag)['enabled'] and self.widget(tag)['eligible_center']),seconds)
        return self.widget(tag)
    def click(self,tag):
        create = {'add-open', 'scope-invite-open', 'group-new', 'channel-new',
                  'scoped-group-new', 'scoped-channel-new'}
        details = {'group-member-list', 'group-invite-list', 'group-leave',
                   'group-archive', 'scope-disclosure-open', 'scope-transition',
                   'scope-device-panel'}
        workspace = {
            'composer', 'send', 'group-editor', 'group-send', 'file-attach',
            'group-attachment', 'conversation-create-menu', 'unbound-open',
        }
        draft = {'draft-save', 'draft-discard'}
        revision = tag.startswith(('revision-edit:', 'revision-history:', 'revision-retract:'))
        if tag in create | details | workspace | draft or revision:
            self.inspect()
            if self.widget('conversation-details-close') and (tag in create | workspace | draft or revision):
                self._click('conversation-details-close')
            if not self.widget(tag):
                if tag in create and self.widget('conversation-create-menu'):
                    self._click('conversation-create-menu')
                elif tag in details and self.widget('conversation-details') and not self.widget('conversation-details-close'):
                    self._click('conversation-details')
                elif tag in draft and self.widget('composer-draft-menu'):
                    self._click('composer-draft-menu')
                elif revision:
                    self._click('revision-actions:' + tag.split(':', 1)[1])
        return self._click(tag)
    def _click(self,tag):
        widget=self.ready_widget(tag);seq=self.command('click',widget=tag,id=widget['id'])
        _,self.frame=self.until(lambda e:e.get('kind')=='frame' and e['seq']==seq);return self.frame['view']
    def text(self,tag,text):
        self.click(tag);widget=self.widget(tag);assert widget and widget['enabled']
        seq=self.command('text',widget=tag,id=widget['id'],text=text)
        _,self.frame=self.until(lambda e:e.get('kind')=='frame' and e['seq']==seq);return self.frame['view']
    def create(self):
        state=self.wait(lambda v:v['lifecycle'] in ('Welcome','Ready','SavingRecovery'),120)
        if state['lifecycle']=='Welcome':self.click('create-account');state=self.wait(lambda v:v['lifecycle']=='SavingRecovery',180)
        if state['lifecycle']=='SavingRecovery':
            # Disposable test consent. Never inspect/capture the revealed words.
            if self.widget('recovery-reveal'):self.click('recovery-reveal')
            self.click('recovery-saved');self.click('recovery-continue')
        return self.wait(lambda v:v['lifecycle']=='Ready',180)
    def screenshot(self):
        seq=self.command('screenshot');return self.until(lambda e:e.get('kind')=='render' and e['seq']==seq)[1]
    def add(self,label,invitation=None):
        self.click('add-open');self.text('add-label',label)
        if invitation is not None:self.text('add-invitation',invitation)
        return self.click('add-join' if invitation else 'add-create')
    def invitation(self):
        mark=self.mark();self.click('copy-invitation')
        return self.until(lambda e:e.get('kind')=='private-copied-invitation',30,mark)[1]['invitation']
    def select(self,label):
        view=self.wait(lambda v:any(c['label']==label and c['contexts'] for c in v['contacts']),120)
        contact=next(c for c in view['contacts'] if c['label']==label)
        self.click('contact:'+contact['relationship'])
        context=contact['contexts'][0]['context']
        return self.wait(lambda v:v['selected']==context and bool(self.widget('composer') and self.widget('composer')['enabled']),30)
    def live(self,label,seconds=120):
        return self.wait(lambda v:any(c['label']==label and c['contexts'] and all(s['installed'] and s['connected'] and s['permission_current'] for s in c['contexts']) for c in v['contacts']),seconds)
    def stage(self,text):
        view=self.wait(lambda v:v['selected'] is not None and v['draft_bytes'].get(v['selected'],0)==0,30)
        self.text('composer',text);return self.wait(lambda v:v['draft_bytes'].get(v['selected'])==len(text.encode('utf-8')),10)
    def send(self,text,*,settle_draft=False):
        prior=self.inspect();known={r['request_id'] for r in prior['history']}|{p['request_id'] for p in prior['pending']}
        self.stage(text)
        if settle_draft:
            # Setup after navigation can replace the captured button while the
            # first draft saves. Wait for the displayed saved draft and two
            # identical actionable frames before the one unmeasured gesture.
            target=prior['selected'];last_button=None
            def stable(view):
                nonlocal last_button
                assert view['selected']==target
                widget=self.widget('send')
                saved=any(d['context']==target and d['text']==text and d['saved'] for d in view['drafts'])
                if not saved or not widget or not widget['enabled'] or not widget['eligible_center']:
                    last_button=None
                    return False
                identity=(widget['id'],widget['rect'])
                same=identity==last_button
                last_button=identity
                return same
            self.wait(stable,30)
            button=self.widget('send')
        else:
            button=self.ready_widget('send')
        start=time.perf_counter();seq=self.command('click',widget='send',id=button['id'])
        self.until(lambda e:e.get('kind')=='frame' and e['seq']==seq)
        admitted=lambda v:any(p['request_id'] not in known and p['text']==text and p['state'] in ('Queued','Materialized','Delivered') for p in v['pending'])
        canonical=lambda v:[r for r in v['history'] if not r['incoming'] and r['request_id'] not in known and r['text']==text]
        view=self.wait(lambda v:admitted(v) or bool(canonical(v)),40)
        if admitted(view):return start,next(p for p in view['pending'] if p['request_id'] not in known and p['text']==text)
        # A completed operation panel is volatile. A NEW actual local canonical
        # row proves materialization, without inventing/retrying a request.
        row=canonical(view)[0]
        return start,dict(request_id=row['request_id'],event_id=row['event_id'],text=row['text'],context=view['selected'],state='Materialized',source='new-canonical-sender-history')
    def history(self):
        context=self.inspect()['selected']
        def ready(view):
            assert view['selected']==context,'History selection changed'
            model=next((m for m in view['history_model'] if m['context']==context),None)
            if model and model['problem']:raise RuntimeError('GUI history problem: '+model['problem'])
            return bool(model and model['loaded'] and not model['loading'])
        # Initial selection can still have an automatic foreground query in
        # flight. Establish its actual applied batch BEFORE the next gesture.
        view=self.wait(ready);last=next(m for m in view['history_model'] if m['context']==context)['last_query']
        self.ready_widget('history-first');mark=self.mark();self.click('history-first');rows=[]
        for _ in range(256):
            _,page=self.until(lambda e:e.get('kind')=='history-applied' and not e['background'] and e['context']==context and (last is None or e['batch']>last),30,mark)
            assert page['problem'] is None
            applied=self.wait(lambda v:ready(v) and next(m for m in v['history_model'] if m['context']==context)['last_query']==page['batch'])
            rows+=page['items']
            if not page['has_more']:return rows
            last=page['batch'];self.ready_widget('history-next');mark=self.mark();self.click('history-next')
        raise RuntimeError('GUI bounded fixture history page count')
    def close(self,expected_failure=False,expected_owner_started=False,expected_notification_cleanup=False):
        if self.closed:return
        self.cleaning_up=True;primary=None
        try:
            self._close(expected_failure,expected_owner_started,expected_notification_cleanup)
        except Exception as error:
            primary=error
            raise
        finally:
            if self.background_observation:
                try:
                    observation=self.background_observation.finish()
                    if self.closure is not None:self.closure['background_observation']=observation
                    if primary is None:assert observation['passed'],'Background isolation/closure observation failed'
                except Exception as diagnostic_error:
                    if primary is None:raise
                    # Preserve the primary UI/closure error; diagnostics are separate.
                    try:(self.out/(self.name+'-background-diagnostic-error.json')).write_text(json.dumps(dict(primary=repr(primary),diagnostic=repr(diagnostic_error)))+'\n',encoding='utf-8')
                    except OSError as write_error:primary.add_note('Separate background diagnostic persistence failure: '+repr(diagnostic_error)+'; '+repr(write_error))
            self.cleaning_up=False
    def _close(self,expected_failure=False,expected_owner_started=False,expected_notification_cleanup=False):
        if self.process.poll() is None:
            already_closed=any(e.get('kind')=='closed' for _,e in self.events)
            existing_flow=bool(self.frame and (self.frame['view'].get('closing') or self.frame['view'].get('draft_saving')))
            if not already_closed and not existing_flow:
                self.inspect();seq=self.command('close')
                _,self.frame=self.until(lambda e:e.get('kind')=='frame' and e['seq']==seq)
                if self.widget('close-confirm'):self.click('close-confirm')
            # Keep the private reader alive while the real editor flushes.
            # EOF is needed for qualification-reader closure, not a substitute
            # for a storage ACK. Old-image baseline probes have no such field.
            if 'closing' in self.frame['view']:
                until=min(self.deadline,time.perf_counter()+30)
                while self.process.poll() is None and not self.frame['view'].get('closing') and not any(e.get('kind')=='closed' for _,e in self.events):
                    if self.frame['view'].get('draft_close_error'):
                        raise RuntimeError('GUI draft close flush not confirmed: '+self.frame['view']['draft_close_error'])
                    assert time.perf_counter()<until,'GUI draft close phase timeout'
                    # The ordinary worker can finish between the command and
                    # its next frame. Its exact closed receipt is authoritative
                    # too; EOF alone is never a draft/cleanup acknowledgement.
                    seq=self.command('inspect')
                    _,event=self.until(lambda e:e.get('kind')=='closed' or e.get('kind')=='frame' and e['seq']==seq)
                    if event.get('kind')=='closed':break
                    self.frame=event
                    time.sleep(.02)
            self.process.stdin.close()
        code=self.process.wait(timeout=min(60,max(1,self.deadline-time.perf_counter())))
        self.reader.join(3)
        self.closed=True;self.log.close();self.stderr.close()
        reports=[e for _,e in self.events if e.get('kind')=='closed']
        self.closure=dict(name=self.name,pid=self.process.pid,exit=code,stdout_eof=not self.reader.is_alive(),reports=reports)
        assert not self.reader.is_alive(),'GUI stdout EOF'
        assert len(reports)==1,(self.name,code,reports)
        report=reports[0]
        if expected_notification_cleanup:
            assert code!=0 and not report['clean'] and report['owner_started'] and report['notification_cleanup_failed']
            assert not report['primary'] and not report['cleanup'] and report['draft_flush_confirmed']
        elif expected_failure:
            assert code!=0 and not report['clean'] and report['owner_started']==expected_owner_started and report['primary'],(self.name,code,report)
        else:assert code==0 and report['clean'],(self.name,code,reports)
        assert not report['forced'] and report['empty_owned_job'] and report['worker_joined'] and report['lease_released']
        if report['owner_started']:assert report['graceful'] and report['reaped'] and report['eof'] and report['helper_cleanup_confirmed']

def pair(left,right,label,during_pending=None,reopen_pending=None,fresh_stale_decisions=False,right_label='A'):
    left.add(label);link=left.invitation();right.add(right_label,link);link=None
    if during_pending:during_pending()
    prior_decisions=[]
    if reopen_pending:left,right,prior_decisions=reopen_pending(left,right)
    deadline=min(left.deadline-60,time.perf_counter()+240);decisions=list(prior_decisions);seen=set();last_gesture={};refusals={};relationships={}
    expected_accounts={left.scope:right.inspect()['account'],right.scope:left.inspect()['account']}
    while time.perf_counter()<deadline:
        complete=True
        for actor,peer in ((left,label),(right,right_label)):
            view=actor.inspect();contact=next((c for c in view['contacts'] if c['label']==peer),None)
            if contact:
                previous=relationships.setdefault(actor.scope,contact['relationship']);assert previous==contact['relationship'],'Pair relationship replaced'
                assert contact['peer_account'] in (None,expected_accounts.get(actor.scope)), 'Unexpected peer in disposable pairing'
            if view.get('problem'):
                old=last_gesture.get(actor.scope);card=view.get('decision')
                known=(fresh_stale_decisions and view['problem']=='Показанное решение изменилось; требуется новое действие' and old is not None
                       and card is not None and not card['renewal'] and card['generation']>=old[1]
                       and not any(c['needs_decision'] and c['label']!=peer for c in view['contacts'])
                       and refusals.get(actor.scope,0)<2)
                if not known:raise RuntimeError('GUI initial decision action refused: '+view['problem'])
                refusals[actor.scope]=refusals.get(actor.scope,0)+1
                with (actor.out/'pair-decision-refusals.jsonl').open('a',encoding='utf-8') as stream:
                    stream.write(json.dumps(dict(actor=actor.name,scope=actor.scope,refused_generation=old[1],new_generation=card['generation'],problem=view['problem'],contact=contact,expected_peer=expected_accounts.get(actor.scope),fresh_gesture_required=True),ensure_ascii=False)+'\n')
                decisions=[d for d in decisions if (d['actor'],d['generation'])!=old]
                actor.click('problem-ack')
                seen.discard((actor.scope,old[1]))
                # The old input never moves to the replacement. A subsequent
                # iteration obtains a NEW drawn widget/ticket for this one pair.
                complete=False;continue
            if contact and contact['contexts'] and all(c['installed'] and c['permission_current'] for c in contact['contexts']):continue
            complete=False
            # The joiner's preview acceptance already authorizes this exact
            # peer. A published old card is not a request for another action
            # while the inviter is being reopened/confirmed. Wait for the
            # automatic technical exchange; require the full live gates below.
            if contact and contact['approved'] and not contact['needs_decision']:
                continue
            if view['decision'] is not None or any(c['needs_decision'] for c in view['contacts']):
                if view['decision'] and (actor.scope,view['decision']['generation']) in seen:continue
                if not actor.widget('decision-accept') and actor.widget('decision-open'):actor.click('decision-open')
                if actor.widget('decision-accept') and actor.widget('decision-accept')['enabled']:
                    decisions.append(dict(actor=actor.name,generation=actor.frame['view']['decision']['generation']))
                    seen.add((actor.scope,actor.frame['view']['decision']['generation']))
                    last_gesture[actor.scope]=(actor.name,actor.frame['view']['decision']['generation'])
                    actor.click('decision-accept')
        if complete:
            left.select(label);right.select(right_label);lv=left.live(label);rv=right.live(right_label)
            assert next(c for c in lv['contacts'] if c['label']==label)['peer_account']==rv['account']
            assert next(c for c in rv['contacts'] if c['label']==right_label)['peer_account']==lv['account']
            return decisions
        time.sleep(.05)
    raise TimeoutError('GUI pairing deadline')

def renew(left,right,label,right_label='A'):
    left.select(label);right.select(right_label);left.click('renew');seen=set();decisions=[]
    end=min(left.deadline-60,time.perf_counter()+180)
    while time.perf_counter()<end:
        complete=True
        for actor,peer in ((left,label),(right,right_label)):
            view=actor.inspect();contact=next(c for c in view['contacts'] if c['label']==peer)
            if contact['contexts'] and all(s['permission_current'] for s in contact['contexts']):continue
            complete=False;card=view['decision']
            if card and (actor.scope,card['generation']) not in seen:
                assert card['renewal'],'Unexpected initial consent during renewal'
                if not actor.widget('decision-accept') and actor.widget('decision-open'):actor.click('decision-open')
                if actor.widget('decision-accept') and actor.widget('decision-accept')['enabled']:
                    generation=actor.frame['view']['decision']['generation'];seen.add((actor.scope,generation));actor.click('decision-accept');decisions.append(dict(actor=actor.name,generation=generation))
        if complete:left.live(label);right.live(right_label);return decisions
        time.sleep(.05)
    raise TimeoutError('GUI explicit renewal deadline')

def migration(exe,out,end,case):
    """Convert the actual old profiles in place. Never copy a key or DB."""
    case=case.resolve()
    assert ROOT/'.tmp/usable-peer-chat' in case.parents and case.relative_to(ROOT/'.tmp/usable-peer-chat').parts[0].startswith('gui-public-legacy-')
    assert json.loads((case/'result.json').read_text(encoding='utf-8-sig'))['passed']
    baseline=json.loads((case/'legacy-baseline.json').read_text(encoding='utf-8-sig'))
    assert baseline['passed'] and baseline['real_previous_image'] and baseline['protected_intent_files'] and baseline['queued_request']
    original=json.loads((case.parent/'intent-public-proof.json').read_text(encoding='utf-8-sig'))
    assert original['ordinary_current_user_dpapi'] and original['encrypted_file_sha256']==baseline['protected_intent_files'][0]['sha256']
    actors=[];failure=None;closures=[];cleanup_errors=[]
    def save(name,value):(out/name).write_text(json.dumps(value,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    def start(name):
        actor=Window(exe,out,name,end,directory=case/name.split('-')[0]);actors.append(actor);return actor
    def public(node):return json.loads((case/node/'profile/setup.json').read_text(encoding='utf-8'))['public']
    def keys(record):return {k:hashlib.sha256(Path(record[k]).read_bytes()).hexdigest() for k in ('credential_file','certificate_file','authority_file','device_list_file','receipt_file')}
    identities={node:public(node) for node in ('A','B')};keyhashes={node:keys(record) for node,record in identities.items()}
    def ready(actor):
        view=actor.wait(lambda v:v['lifecycle'] in ('MigrationReview','Ready'),180)
        if view['lifecycle']=='MigrationReview':
            assert view['decision'] and not view['decision']['renewal']
            save(actor.name+'-migration-render.json',actor.screenshot());actor.click('decision-accept')
        view=actor.wait(lambda v:v['lifecycle']=='Ready',180)
        assert not any(e.get('kind')=='frame' and e['view']['lifecycle'] in ('Welcome','SavingRecovery','Creating') for _,e in actor.events)
        node=actor.name.split('-')[0];after=public(node);before=identities[node]
        for field in ('account_id','device_id','claim','state_dir','account_root_dir','credential_file','certificate_file'):
            assert after[field]==before[field],field
        assert keys(after)==keyhashes[node]
        return view
    def select(actor,slot):
        view=actor.inspect();assert len(view['contacts'])==1
        contact=view['contacts'][0];assert len(contact['contexts'])==2
        if slot==1:actor.click('contact:'+contact['relationship'])
        else:
            if not actor.widget('secondary:'+contact['relationship']):actor.click('secondary-toggle:'+contact['relationship'])
            actor.click('secondary:'+contact['relationship'])
        context=contact['contexts'][slot-1]['context'];actor.wait(lambda v:v['selected']==context,30)
        return actor.history()
    def same(rows,expected):
        fields=('event_id','request_id','role','ordinal','text')
        return len(rows)==len(expected) and all(all(left.get(k)==right[k] for k in fields if k in right) for left,right in zip(rows,expected))
    try:
        A=start('A-migrated');ready(A)
        first=select(A,1);assert same(first,baseline['initial_histories']['1'])
        second=select(A,2)
        assert all(any(all(r.get(k)==old[k] for k in ('event_id','request_id','role','ordinal','text') if k in old) for r in second) for old in baseline['before_secondary'])
        before=A.wait(lambda v:any(p['request_id']==original['request_id'] for p in v['pending']) or any(r['request_id']==original['request_id'] for r in v['history']),60)
        assert before['selected']==original['context']
        save('migration-before-peer-return.json',dict(passed=True,primary=first,secondary=second,pending=before['pending'],original_request=original['request_id'],original_context=original['context'],B_offline=True,same_identity_and_key_hashes=True))
        A.close();closures.append(A.name);A=start('A-reopened');ready(A);reopened=select(A,2)
        again=A.wait(lambda v:any(p['request_id']==original['request_id'] for p in v['pending']) or any(r['request_id']==original['request_id'] for r in v['history']),60)
        assert {r['event_id']:r for r in reopened}=={r['event_id']:r for r in second}
        save('migration-reopen-before-peer-return.json',dict(passed=True,secondary=reopened,pending=again['pending'],B_offline=True,original_request=original['request_id']))
        B=start('B-migrated');ready(B)
        if any(not s['permission_current'] for actor in (A,B) for contact in actor.inspect()['contacts'] for s in contact['contexts']):
            left_label=A.inspect()['contacts'][0]['label'];right_label=B.inspect()['contacts'][0]['label']
            save('migration-explicit-renewal.json',renew(A,B,left_label,right_label))
        for actor in (A,B):
            label=actor.inspect()['contacts'][0]['label'];actor.live(label)
        select(A,2);select(B,2)
        B.wait(lambda v:any(r['request_id']==original['request_id'] for r in v['history']),90)
        secondaryA=A.history();secondaryB=B.history();assert same(secondaryA,secondaryB)
        assert sorted(r['text'] for r in secondaryA)==sorted([r['text'] for r in baseline['initial_histories']['2']]+[r['text'] for r in baseline['offline']])
        assert len({r['event_id'] for r in secondaryA})==len(secondaryA)
        assert same(select(A,1),first) and same(select(B,1),first)
        save('migration-delivery.json',dict(passed=True,primary=first,secondary=secondaryA,original_request=original['request_id'],both_converted_in_place=True,public_key_hashes_before=keyhashes,public_key_hashes_after={n:keys(public(n)) for n in identities}))
        for sender,receiver in ((A,B),(B,A)):
            text='migrated-GUI-'+uuid.uuid4().hex;_,pending=sender.send(text)
            receiver.wait(lambda v:any(r['request_id']==pending['request_id'] for r in v['history']),30)
        assert same(A.history(),B.history())
        for actor in (B,A):actor.close();closures.append(actor.name)
        save('result.json',dict(passed=True,scope='actual-GUI-v1-in-place-migration',ordinary_closures=closures,secondary_size=len(secondaryA),same_keys=True,no_new_account=True,local_only=True))
    except Exception as error:
        failure=repr(error);save('failure.json',dict(error=failure,traceback=traceback.format_exc()));print(traceback.format_exc(),flush=True)
        captures=[]
        for actor in actors:
            if not actor.closed and actor.process.poll() is None and actor.frame and actor.frame['view']['lifecycle']=='Ready':
                try:captures.append(dict(actor=actor.name,render=actor.screenshot(),frame=actor.inspect()))
                except Exception as capture_error:captures.append(dict(actor=actor.name,error=repr(capture_error)))
        save('failure-scenes.json',captures)
    finally:
        for actor in reversed(actors):
            try:actor.close()
            except Exception as error:cleanup_errors.append(dict(actor=actor.name,error=repr(error)))
        save('closures.json',dict(actors=[a.closure for a in actors],errors=cleanup_errors))
        if failure or cleanup_errors:
            failure=failure or 'Separate cleanup failed'
            save('result.json',dict(passed=False,error=failure,cleanup_errors=cleanup_errors,scope='actual-GUI-v1-in-place-migration',ordinary_closures=closures,local_only=True))
            raise SystemExit(1)


def main():
    global BACKGROUND
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--exe',type=Path,required=True);parser.add_argument('--evidence',type=Path,required=True);parser.add_argument('--seconds',type=int,default=1440);parser.add_argument('--smoke',action='store_true');parser.add_argument('--send-fixture',action='store_true');parser.add_argument('--continuity',action='store_true');parser.add_argument('--samples',type=int,default=62);parser.add_argument('--migration-fixture',type=Path);parser.add_argument('--background',action='store_true')
    args=parser.parse_args();assert 1<=args.samples<=100 and 120<=args.seconds<=1440
    BACKGROUND=args.background
    out=args.evidence.resolve();assert ROOT in out.parents and '.tmp' in out.parts and out.name.startswith('gui-public-');out.mkdir(parents=True,exist_ok=False)
    exe=args.exe.resolve();assert exe.name=='kilogram-windows.exe' and exe.parent.name=='gui-bin'
    end=time.perf_counter()+args.seconds
    if args.migration_fixture:return migration(exe,out,end,args.migration_fixture)
    actors=[];failure=None;samples=[];closures=[];cleanup_errors=[];nonce=uuid.uuid4().hex;expected={'AB':[],'AC':[]};send_lifecycle=[]
    def save(name,value):(out/name).write_text(json.dumps(value,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    def start(name,extra_env=None):
        actor=Window(exe,out,name,end,ttl=180 if args.continuity else 1800,extra_env=extra_env);actors.append(actor);return actor
    def send(sender,receiver,text,phase='steady'):
        # Stage text before the actual pointer-down. Unlike a keyboard event, a
        # click does not claim that Windows granted this offscreen fixture focus.
        sender.stage(text);watch=receiver.command('watch',text=text);receiver.until(lambda e:e.get('kind')=='watching' and e['seq']==watch)
        sent=time.perf_counter();entered=sender.command('click',widget='send',id=sender.widget('send')['id'])
        def journal(value):
            with (out/'send-attempts.jsonl').open('a',encoding='utf-8') as stream:stream.write(json.dumps(value,ensure_ascii=False)+'\n')
        journal(dict(kind='ingress',tick=sent,sender=sender.name,receiver=receiver.name,text=text,phase=phase,widget_seq=entered,watch_seq=watch))
        _,pressed=sender.until(lambda e:e.get('kind')=='frame' and e['seq']==entered)
        # Observe the actual GUI receive/send boundary, including the predecessor
        # projection formerly able to replace the current Checking operation.
        current=next((s for s in pressed['view']['send_states'] if s['context']==pressed['view']['selected']),None)
        follow=sender.inspect()
        retained=next((s for s in follow['send_states'] if s['context']==follow['selected']),None)
        assert current and retained and current['request_id']==retained['request_id'],(current,retained)
        if retained['state'] in ('Checking','Unconfirmed','RetryAvailable','Blocked'):
            assert sender.widget('send') and not sender.widget('send')['enabled'],follow
        predecessor=any(p['context']==current['context'] and p['request_id']!=current['request_id'] for p in pressed['view']['pending'])
        send_lifecycle.append(dict(actor=sender.name,pressed=pressed['view'],after_receive=follow,old_projection_coexisted=predecessor))
        visible,receipt=receiver.until(lambda e:e.get('kind')=='render' and e['seq']==watch,30)
        journal(dict(kind='render',tick=visible,text=text,send_to_gpu_render_ms=(visible-sent)*1000,receipt=receipt))
        assert receipt['witness'] and receipt['witness']['passed'],receipt
        state=sender.wait(lambda v:any(p['text']==text and p['state'] in ('Queued','Materialized','Delivered') for p in v['pending']),30)
        pending=next(p for p in state['pending'] if p['text']==text)
        sample=dict(phase=phase,text=text,send_to_gpu_render_ms=(visible-sent)*1000,request_id=pending['request_id'],event_id=receipt['witness']['event_id'],render=receipt)
        if pending['event_id']:assert pending['event_id']==sample['event_id']
        samples.append(sample);journal(dict(kind='sample',value=sample));return sample
    try:
        A=start('A');A.wait(lambda v:v['lifecycle']=='Welcome');save('welcome-render.json',A.screenshot())
        if args.smoke:
            A.click('create-account');A.wait(lambda v:v['lifecycle']=='SavingRecovery',180)
            public=json.loads((A.home/'setup.json').read_text(encoding='utf-8'))['public']
            A.close();closures.append(A.name);A=start('A-recovery-reopened')
            A.wait(lambda v:v['lifecycle']=='SavingRecovery',180)
            assert json.loads((A.home/'setup.json').read_text(encoding='utf-8'))['public']==public
            save('recovery-wait-close-reopen.json',dict(passed=True,same_public_identity=True,no_phrase_export=True,ordinary_close_before_save_ack=True))
        A.create();save('empty-account-render.json',A.screenshot())
        if args.smoke:
            A.close();closures.append('A');save('result.json',dict(passed=True,smoke=True,actual_eframe=True,recovery_secret_exported=False));return
        B=start('B');B.create();save('AB-decisions.json',pair(A,B,'B',fresh_stale_decisions=True))
        if args.send_fixture:
            for actor in (B,A):actor.close();closures.append(actor.name)
            save('result.json',dict(passed=True,preparation_only=True,actual_public_GUI_pair=True,profile_A=str(A.home),profile_B=str(B.home),ordinary_closures=closures,scope='Separate native send fixtures reopen these disposable accounts in place; no keys/profile cloning and no claim of the full public/latency outcome.'))
            return
        # No fixture commands during this interval: model events and actual
        # eframe scheduling alone determine the frame count and idle resume.
        idle_before={a.name:a.inspect()['frame'] for a in (A,B)};idle_start=time.perf_counter();time.sleep(3)
        idle_after={a.name:a.inspect()['frame'] for a in (A,B)}
        idle=dict(seconds=time.perf_counter()-idle_start,frames_before=idle_before,frames_after=idle_after,frame_deltas={n:idle_after[n]-idle_before[n] for n in idle_before},fixture_input_during_wait=False,physical_desktop_exclusive=False)
        save('idle-observation.json',idle)
        identity=json.loads((A.home/'setup.json').read_text(encoding='utf-8'))['public']
        identity_hashes={k:hashlib.sha256(Path(identity[k]).read_bytes()).hexdigest() for k in ('credential_file','certificate_file','authority_file','device_list_file','receipt_file')}
        before_duplicate=A.inspect();duplicate=start('A-duplicate');duplicate.wait(lambda v:v['lifecycle']=='Failed',30);duplicate.close(expected_failure=True)
        after_duplicate=A.inspect();assert before_duplicate['account']==after_duplicate['account'] and before_duplicate['owner']==after_duplicate['owner']
        save('duplicate-open.json',dict(passed=True,before=before_duplicate,after=after_duplicate,reports=[e for _,e in duplicate.events if e.get('kind')=='closed']))
        for n in range(args.samples):
            sender,receiver=(A,B) if n%2==0 else (B,A)
            text=f'{nonce}-gui-{n:03}';send(sender,receiver,text);expected['AB'].append(text)
        save('chat-render.json',B.screenshot())
        before_cancel=A.inspect();B_permit=next(c for c in before_cancel['contacts'] if c['label']=='B')
        A.add('Cancelled')
        cancellable=A.wait(lambda v:v['invitation_available'] and any(c['label']=='Cancelled' and c['can_cancel'] for c in v['contacts']),60)
        cancel_relationship=next(c['relationship'] for c in cancellable['contacts'] if c['label']=='Cancelled')
        cancel_attempts=[]
        for attempt in range(3):
            # The async invitation export can legitimately supersede a displayed
            # cancellation ticket. Refusal stays refusal; a new explicit gesture
            # is allowed only after observing the SAME still-unsigned relation.
            fresh=A.inspect();subject=next(c for c in fresh['contacts'] if c['label']=='Cancelled')
            assert subject['relationship']==cancel_relationship and subject['can_cancel'] and not subject['approved'] and subject['peer_account'] is None
            A.click('cancel-invitation')
            after_cancel=A.wait(lambda v:(all(c['label']!='Cancelled' for c in v['contacts']) and not v['invitation_available']) or v['problem'] is not None,20)
            cancel_attempts.append(dict(attempt=attempt+1,relationship=cancel_relationship,problem=after_cancel['problem']))
            if after_cancel['problem'] is None:break
            assert after_cancel['problem']=='Приглашение изменилось; требуется новое действие',after_cancel['problem']
            A.click('problem-ack');A.wait(lambda v:v['problem'] is None,10)
        else:raise RuntimeError('Cancellation subject did not stabilize within three fresh gestures')
        save('cancel-gesture-attempts.json',dict(attempts=cancel_attempts,original_relationship=cancel_relationship,scope='same unsigned invitation only; no retry of other errors or qualification refusals'))
        assert before_cancel['account']==after_cancel['account'] and before_cancel['owner']==after_cancel['owner']
        B_after=next(c for c in after_cancel['contacts'] if c['label']=='B')
        assert [c['permission_id'] for c in B_permit['contexts']]==[c['permission_id'] for c in B_after['contexts']]
        A.select('B');B.select('A');text=f'{nonce}-B-after-cancel';send(B,A,text,'after-cancel');expected['AB'].append(text)
        save('cancel-pending-invitation.json',dict(passed=True,same_owner=True,same_account=True,B_before=B_permit,B_after=B_after,prior_history_and_permission_preserved=True))
        C=start('C');C.create()
        def while_C_waits():
            pending=C.wait(lambda v:v['decision'] is not None,60)
            C.click('help-open');C.click('help-close');readonly=C.wait(lambda v:C.widget('help-close') is None,10)
            assert readonly['decision'] and readonly['decision']['generation']==pending['decision']['generation']
            assert not any(c['approved'] for c in readonly['contacts'])
            A.select('B');B.select('A')
            for sender,receiver,direction in ((A,B,'AB'),(B,A,'BA')):
                text=f'{nonce}-{direction}-while-C-waits';send(sender,receiver,text,'human-wait');expected['AB'].append(text)
            after=C.inspect();assert after['decision'] and after['decision']['generation']==pending['decision']['generation']
            assert not any(s['installed'] for c in after['contacts'] for s in c['contexts'])
            save('existing-contact-during-add.json',dict(passed=True,C_before=pending,C_after=after,readonly_help_preserved_exact_pending=readonly))
        def reopen_A_pending(left,right):
            nonlocal A
            right.inspect()
            if not right.widget('decision-accept'):right.click('decision-open')
            generation=right.frame['view']['decision']['generation'];right.click('decision-accept')
            right.wait(lambda v:any(c['approved'] for c in v['contacts']),60)
            before=left.wait(lambda v:any(c['label']=='C' and c['needs_decision'] for c in v['contacts']),90)
            pending=next(c for c in before['contacts'] if c['label']=='C')
            left.click('contact:'+pending['relationship'])
            before=left.wait(lambda v:v['decision'] is not None,60)
            assert not next(c for c in before['contacts'] if c['label']=='C')['approved']
            left.close();closures.append(left.name)
            A=start('A-pending-reopened');A.wait(lambda v:v['lifecycle']=='Ready',180)
            current=A.wait(lambda v:any(c['label']=='C' and c['needs_decision'] for c in v['contacts']),120)
            saved=next(c for c in current['contacts'] if c['label']=='C')
            A.click('contact:'+saved['relationship']);after=A.wait(lambda v:v['decision'] is not None,60)
            assert after['account']==before['account'] and after['device']==before['device'] and A.scope!=left.scope
            assert saved['relationship']==pending['relationship'] and not saved['approved']
            save('pending-invitation-reopen.json',dict(passed=True,before=before,after=after,old_window_scope=left.scope,new_window_scope=A.scope,same_identity=True,no_new_invitation=True,old_window_closed=True,scope='ordinary durable pending inviter; actual interrupted CAS gaps are separate native evidence'))
            return A,right,[dict(actor=right.name,generation=generation)]
        save('AC-decisions.json',pair(A,C,'C',while_C_waits,reopen_A_pending if args.continuity else None,fresh_stale_decisions=True))
        assert json.loads((A.home/'setup.json').read_text(encoding='utf-8'))['public']==identity
        assert identity_hashes=={k:hashlib.sha256(Path(identity[k]).read_bytes()).hexdigest() for k in identity_hashes}
        for sender,receiver,direction in ((A,C,'AC'),(C,A,'CA')):
            text=f'{nonce}-{direction}';send(sender,receiver,text,'other-contact');expected['AC'].append(text)
        A.select('C');B.select('A');A_before=A.inspect();text=f'{nonce}-background-B'
        _,pending=B.send(text);expected['AB'].append(text)
        A.wait(lambda v:any(c['label']=='B' and c['contexts'][0]['unread']>0 for c in v['contacts']),30)
        assert A.inspect()['selected']==A_before['selected']
        save('background-receive.json',dict(passed=True,selected_before=A_before['selected'],selected_after=A.inspect()['selected'],request=pending))
        # A slash-looking payload is passed through the real composer unchanged.
        A.select('B');B.select('A');text='/accept '+nonce;send(A,B,text,'literal-slash');expected['AB'].append(text)
        B.close();closures.append('B');C.close();closures.append('C')
        pending=[]
        for label,key in (('B','AB'),('C','AC')):
            A.select(label);text=f'{nonce}-offline-{label}';_,request=A.send(text)
            state=A.wait(lambda v:any(p['request_id']==request['request_id'] and p['event_id'] is not None for p in v['pending']),30)
            request=next(p for p in state['pending'] if p['request_id']==request['request_id']);pending.append(request);expected[key].append(text)
        local_before={}
        for label,key in (('B','AB'),('C','AC')):
            A.select(label);local_before[key]=A.history();request=next(p for p in pending if p['text'].endswith('-'+label))
            assert any(r['request_id']==request['request_id'] and r['event_id']==request['event_id'] and r['text']==request['text'] for r in local_before[key])
        before=A.inspect();save('pending-before-sender-reopen.json',dict(requests=pending,view=before,local_histories=local_before,both_peers_closed=B.closed and C.closed))
        A.close();closures.append(A.name);A=start('A-reopened');A.wait(lambda v:v['lifecycle']=='Ready',180)
        # A materialized operation is already in the canonical queue/history.
        # Recovery.accept removes its completed DPAPI send intent; the last
        # operation panel is deliberately volatile. Prove the actual original
        # request/event/text in both GUI histories, without inventing a resend.
        local_after={}
        for label,key in (('B','AB'),('C','AC')):
            A.select(label);local_after[key]=A.history();request=next(p for p in pending if p['text'].endswith('-'+label))
            assert any(r['request_id']==request['request_id'] and r['event_id']==request['event_id'] and r['text']==request['text'] for r in local_after[key])
            assert local_after[key]==local_before[key]
        after=A.inspect();assert B.closed and C.closed
        save('pending-after-before-peer-return.json',dict(passed=True,requests=pending,view=after,local_histories=local_after,both_peers_closed=True,last_operation_panel_is_volatile=True))
        # A real own UDP bind failure, not a peer-offline simulation or OS edit.
        A.close();closures.append(A.name)
        held=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
        try:
            held.setsockopt(socket.SOL_SOCKET,socket.SO_EXCLUSIVEADDRUSE,1);held.bind(('127.0.0.1',0))
            A=start('A-control-outage',{'KILOGRAM_TEST_PEER_BIND_ADDRESS':f'127.0.0.1:{held.getsockname()[1]}'})
            A.wait(lambda v:v['lifecycle']=='Ready',180)
            waiting=A.wait(lambda v:v.get('network_issue') is not None and not v['control_network_ready'],30)
            local={}
            for label,key in (('B','AB'),('C','AC')):
                A.select(label);local[key]=A.history()
                request=next(p for p in pending if p['text'].endswith('-'+label))
                assert any(r['request_id']==request['request_id'] and r['event_id']==request['event_id'] for r in local[key])
            held.close();restored=A.wait(lambda v:v['control_network_ready'] and v['network_issue'] is None,45)
            assert restored['network_issue'] is None,'Recovered production control-ready must clear its old bind warning'
            assert waiting['owner']==restored['owner'] and waiting['account']==restored['account'] and waiting['device']==restored['device']
            save('own-control-bind-outage.json',dict(passed=True,real_exclusive_loopback_socket=True,before=waiting,after=restored,local_histories=local,same_gui_pid=A.process.pid))
        finally:held.close()
        B=start('B-reopened');B.wait(lambda v:v['lifecycle']=='Ready',180);C=start('C-reopened');C.wait(lambda v:v['lifecycle']=='Ready',180)
        A.live('B');A.live('C');B.live('A');C.live('A')
        for peer,request in ((B,pending[0]),(C,pending[1])):
            peer.select('A');peer.wait(lambda v:any(r['event_id']==request['event_id'] and r['request_id']==request['request_id'] for r in v['history']),45)
        if args.continuity:
            def expired(actor,label):return actor.wait(lambda v:any(c['label']==label and c['contexts'] and all(not s['permission_current'] for s in c['contexts']) for c in v['contacts']),240)
            expired(A,'B');expired(B,'A');renewed_B=renew(A,B,'B')
            expired(A,'C');expired(C,'A');B_before=next(c for c in A.inspect()['contacts'] if c['label']=='B')
            A.select('C');prior=A.history();blocked=f'{nonce}-must-not-admit-expired';A.stage(blocked)
            mark=A.mark();seq=A.command('enter');A.until(lambda e:e.get('kind')=='frame' and e['seq']==seq)
            rejected=A.inspect();assert rejected['draft_bytes'][rejected['selected']]==len(blocked.encode()) and not A.widget('send')['enabled']
            assert not any(p['text']==blocked for p in rejected['pending']) and A.history()==prior
            text=f'{nonce}-B-while-C-expired';_,accepted=B.send(text);expected['AB'].append(text)
            A.wait(lambda v:any(c['label']=='B' and c['contexts'][0]['unread']>0 for c in v['contacts']),30)
            # Default close now PROTECTS the unsent draft. Verify it under the
            # same binding before renewal; a separate exact discard gesture is
            # required before staging a different message.
            A.close();closures.append(A.name);A=start('A-after-expired-draft');A.wait(lambda v:v['lifecycle']=='Ready',180)
            reopened_expired=A.select('C');expired_context=reopened_expired['selected']
            recovered=A.wait(lambda v:any(d['context']==expired_context and d['text']==blocked and d['saved'] for d in v['drafts']))
            assert not A.widget('send')['enabled'] and not any(p['text']==blocked for p in recovered['pending']) and A.history()==prior
            save('protected-expired-draft-reopen.json',dict(passed=True,before=rejected,after=recovered,history=prior,no_automatic_send=True))
            renewed_C=renew(A,C,'C');B_after=next(c for c in A.inspect()['contacts'] if c['label']=='B')
            assert [s['permission_id'] for s in B_before['contexts']]==[s['permission_id'] for s in B_after['contexts']]
            retained=A.select('C');assert any(d['context']==expired_context and d['text']==blocked and d['saved'] for d in retained['drafts'])
            A.click('draft-discard');discarded=A.wait(lambda v:any(d['context']==expired_context and d['text']=='' and d['saved'] for d in v['drafts']))
            assert not any(p['text']==blocked for p in discarded['pending'])
            save('protected-draft-through-renewal-and-discard.json',dict(passed=True,before=retained,after=discarded,explicit_exact_discard=True,no_automatic_send=True))
            A.select('C');C.select('A');text=f'{nonce}-after-C-renewal';send(A,C,text,'after-renewal');expected['AC'].append(text)
            long_text=nonce+'\n'+('Длинная переписка · 中文 · 🙂 · العربية\n'*40)
            assert 2000<len(long_text.encode('utf-8'))<=4096
            _,long_request=A.send(long_text);expected['AC'].append(long_text)
            C.wait(lambda v:any(r['request_id']==long_request['request_id'] and r['text']==long_text for r in v['history']),30)
            save('unicode-long-message.json',dict(passed=True,request=long_request,utf8_bytes=len(long_text.encode('utf-8')),exact_receiver_text=True,whole_label_render_latency_claim=False))
            save('continuity.json',dict(passed=True,genuine_expiry=True,explicit_B=renewed_B,explicit_C=renewed_C,B_before=B_before,B_after=B_after,blocked_draft=rejected,B_during_C_expired=accepted))
        histories={}
        for label,key,peer in (('B','AB',B),('C','AC',C)):
            A.select(label);peer.select('A');left=A.history();right=peer.history()
            comparable=lambda rows:[{k:r[k] for k in ('event_id','request_id','role','ordinal','text')} for r in rows]
            assert comparable(left)==comparable(right),(key,len(left),len(right))
            assert sorted(r['text'] for r in left)==sorted(expected[key]) and len({r['event_id'] for r in left})==len(expected[key])
            histories[key]=dict(A=left,peer=right,context=A.inspect()['selected'])
        save('histories.json',histories)
        save('final-chat-renders.json',[dict(actor=actor.name,render=actor.screenshot()) for actor in (A,B,C)])
        notifications={}
        for key,prefix in (('AB','B'),('AC','C')):
            context=histories[key]['context']
            for side,node in (('A','A'),('peer',prefix)):
                wanted={row['event_id'] for row in histories[key][side] if row['incoming']}
                observed=[row['event_id'] for actor in actors if actor.name.split('-')[0]==node for _,event in actor.events if event.get('kind')=='history-applied' and event['background'] and event['context']==context for row in event['items'] if row['incoming']]
                assert len(observed)==len(set(observed)) and set(observed)==wanted,(key,node,len(observed),len(wanted))
                notifications[key+'-'+node]=observed
        save('notifications.json',dict(passed=True,unique=True,role_correct=True,events=notifications))
        save('send-lifecycle.json',dict(passed=True,actual_production_GUI=True,rows=send_lifecycle,predecessor_coexistence_count=sum(r['old_projection_coexisted'] for r in send_lifecycle),timing_interleavings='natural; deterministic response barriers are separate native checks'))
        values=sorted(s['send_to_gpu_render_ms'] for s in samples if s['phase']=='steady')
        latency=dict(count=len(values),p95_ms=values[math.ceil(.95*len(values))-1],max_ms=max(values),p95_limit=500,max_limit=2000,minimum_qualifying_samples=62,p95_gate_applied=len(values)>=62,meaning='one controller monotonic send-widget pointer-down ingress to receiver actual egui widget GPU readback; not model ACK, physical LAN, native keyboard focus or DWM Present')
        # Short focused functional cases do not qualify the agreed >=62-sample
        # percentile contract. Retain their full measurements and 2s maximum;
        # never reclassify older receipts that used an additional short gate.
        save('latencies.json',dict(summary=latency,rows=samples));assert (len(values)<62 or latency['p95_ms']<500) and latency['max_ms']<=2000,latency
        for actor in (C,B,A):actor.close();closures.append(actor.name)
        save('result.json',dict(passed=True,actual_eframe=True,local_only=True,physical_network=False,performance_qualified=len(values)>=62,ordinary_closures=closures,history_sizes={k:len(v['A']) for k,v in histories.items()},latency=latency))
    except Exception as error:
        failure=repr(error);save('failure.json',dict(error=failure,traceback=traceback.format_exc()));print(traceback.format_exc(),flush=True)
        captures=[]
        for actor in actors:
            if not actor.closed and actor.process.poll() is None and actor.frame and actor.frame['view']['lifecycle']=='Ready':
                try:captures.append(dict(actor=actor.name,render=actor.screenshot(),frame=actor.inspect()))
                except Exception as capture_error:captures.append(dict(actor=actor.name,error=repr(capture_error)))
        save('failure-scenes.json',captures)
    finally:
        for actor in reversed(actors):
            try:actor.close()
            except Exception as error:cleanup_errors.append(dict(actor=actor.name,error=repr(error)))
        save('closures.json',dict(actors=[a.closure for a in actors],errors=cleanup_errors))
        if failure or cleanup_errors:
            failure=failure or 'Separate cleanup failed'
            save('result.json',dict(passed=False,error=failure,cleanup_errors=cleanup_errors,ordinary_closures=closures,local_only=True,physical_network=False))
            raise SystemExit(1)

if __name__=='__main__':main()
