"""Bounded normal-frontend A/B/C exercise. Local causal clock; no LAN/NAT claim.

Reuses the existing public Actor and the native Windows Job wrapper. Profiles
are new disposable directories; every failure and original ID is retained.
"""
import argparse, ctypes, importlib.util, json, os, socket, subprocess, threading, time, traceback, uuid
from pathlib import Path

spec=importlib.util.spec_from_file_location('public_peer',Path(__file__).with_name('test-usable-peer-chat.py'))
base=importlib.util.module_from_spec(spec);spec.loader.exec_module(base)

class Actor(base.Actor):
    def __init__(self,exe,home,evidence,label,deadline,join=None,console=False,hold_accept=False):
        if not console:
            super().__init__(exe,home,evidence,label,deadline,join,hold_accept=hold_accept);return
        # A new HIDDEN console belongs solely to this one disposable actor.
        # Existing user windows/consoles are never attached or signalled.
        self.hold_accept=False;self.label=label;self.deadline=deadline;self.events=[]
        self.condition=threading.Condition();self.input_lock=threading.Lock()
        startup=subprocess.STARTUPINFO();startup.dwFlags=subprocess.STARTF_USESHOWWINDOW;startup.wShowWindow=0
        self.log=(evidence/(label+'.jsonl')).open('x',encoding='utf-8');self.err=(evidence/(label+'.stderr.bin')).open('xb')
        self.process=subprocess.Popen([str(exe),'--profile',str(home),'--jsonl'],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=self.err,
            startupinfo=startup,creationflags=subprocess.CREATE_NEW_CONSOLE|subprocess.BELOW_NORMAL_PRIORITY_CLASS)
        self.reader=threading.Thread(target=self.read,daemon=True);self.reader.start()
    def close(self):
        super().close()
        closed=[e['value'] for _,e in self.events if e['type']=='account_closed']
        if closed:
            assert len(closed)==1 and closed[0]['graceful'] and not closed[0]['forced'] and closed[0]['reaped'] and closed[0]['eof'] and closed[0]['helper_cleanup_confirmed'],closed
    def status(self):
        mark=self.mark();self.write('/status')
        return self.until(lambda e:e['type']=='status',10,mark)[1]['value']
    def current(self,label,current=True,seconds=210,since=0):
        until=min(self.deadline-60,time.perf_counter()+seconds)
        while time.perf_counter()<until:
            status=self.status()
            pair=next(p for p in status['pairs'] if p['label']==label)
            if pair.get('status') and all(s.get('permission_current') is current for s in pair['status']):return pair
            time.sleep(.25)
        raise TimeoutError('Permission state '+self.label+'/'+label)
    def live(self,label,seconds=60):
        until=min(self.deadline-60,time.perf_counter()+seconds)
        while time.perf_counter()<until:
            pair=next((p for p in self.status()['pairs'] if p['label']==label),None)
            if pair and pair.get('status') and all(s.get('connected') is True and s.get('permission_current') is True for s in pair['status']):return pair
            time.sleep(.1)
        raise TimeoutError('Fresh live state '+self.label+'/'+label)
    def connected(self, seconds=240):
        return self.until(lambda e:e['type']=='connection' and (e['value'].get('status',{}).get('live_admitted') is True
            or isinstance(e['value'].get('status',{}).get('live_admitted'),list)
            and all(e['value']['status']['live_admitted'])),seconds)
    def select(self,name):
        mark=self.mark();self.write('/chat '+name)
        return self.until(lambda e:e['type']=='selected' and e['value']['label']==name,20,mark)

def legacy_prepare(exe,out,end):
    """Previous accepted image, real two-context history and offline send debt."""
    actors=[];failure=None;closed=[]
    def save(name,value):(out/name).write_text(json.dumps(value,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    def choose(actor,slot):
        mark=actor.mark();actor.write('/use '+str(slot))
        actor.until(lambda e:e['type']=='notice' and 'Выбран чат' in e['text'],10,mark)
    try:
        os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='1800'
        A=base.Actor(exe,out/'A/profile',out,'legacy-A',end);actors.append(A)
        _,link=A.until(lambda e:e['type']=='invitation',180)
        B=base.Actor(exe,out/'B/profile',out,'legacy-B',end,link['value']['invitation']);actors.append(B)
        A.ready();B.ready();A.connected();B.connected()
        initial={}
        for slot in (1,2):
            choose(A,slot);choose(B,slot)
            for sender,receiver,name in [(A,B,'A'),(B,A,'B')]:
                text=f'legacy-context-{slot}-{name}-{uuid.uuid4().hex}'
                mark=receiver.mark();sender.send(text)
                receiver.until(lambda e:e['type']=='message' and e['value']['text']==text,30,mark)
            left=A.history();right=B.history();assert left==right and len(left)==2
            initial[str(slot)]=left
        B.close();closed.append('legacy-B')
        choose(A,2);offline=[];request=None
        # Stop on the first actually retained protected queue request, not on
        # an assumed packet count. The old runtime's real reference/credit
        # window governs whether and when it materializes further messages.
        for n in range(96):
            text=f'legacy-offline-{n}-{uuid.uuid4().hex}'
            _,_,event=A.send(text);offline.append(dict(text=text,result=event['value']))
            files=list((out/'A/profile').glob('**/intent.dpapi'))
            if event['value']['state']=='queued' and files:
                request=event['value'];break
        before=A.history();A.close();closed.append('legacy-A')
        retained=list((out/'A/profile').glob('**/intent.dpapi'))
        setup=json.loads((out/'A/profile/setup.json').read_text(encoding='utf-8'))
        assert setup['version']==1 and setup['connection']['last_outcome']=='graceful-stop'
        save('legacy-baseline.json',dict(passed=True,public=setup['public'],record=setup,initial_histories=initial,
            before_secondary=before,offline=offline,queued_request=request,
            protected_intent_files=[dict(path=str(p.relative_to(out)),sha256=base.hashlib.sha256(p.read_bytes()).hexdigest()) for p in retained],
            real_previous_image=True,ordinary_closed=closed))
        print('LEGACY_PREPARATION',len(offline),'protected_intent',bool(retained),flush=True)
    except Exception as error:
        failure=repr(error);save('failure.json',dict(error=failure,traceback=traceback.format_exc()));print(traceback.format_exc(),flush=True)
    finally:
        for actor in reversed(actors):
            try:actor.close()
            except Exception as error:failure=failure or repr(error)
        save('result.json',dict(passed=failure is None,error=failure,legacy_preparation=True,ordinary_closed=closed))
    if failure:raise SystemExit(1)

def invitation_reopen(exe,out,end):
    actors=[];failure=None
    def save(name,value):(out/name).write_text(json.dumps(value,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    try:
        A=Actor(exe,out/'A/profile',out,'inviter-first',end);actors.append(A)
        _,first=A.until(lambda e:e['type']=='invitation',120)
        public=json.loads((out/'A/profile/setup.json').read_text(encoding='utf-8'))['public']
        A.close()
        A=Actor(exe,out/'A/profile',out,'inviter-reopened',end);actors.append(A)
        _,second=A.until(lambda e:e['type']=='invitation',120)
        def decode(event):
            value=event['value']['invitation'].split('kilogram://peer/',1)[1]
            return json.loads(base.base64.urlsafe_b64decode(value+'='*((-len(value))%4)))
        left,right=decode(first),decode(second)
        for field in ('token','digest','relay'):assert left[field]==right[field],field
        assert left['address']['id']==right['address']['id']
        assert json.loads((out/'A/profile/setup.json').read_text(encoding='utf-8'))['public']==public
        assert not any(e['type']=='recovery' for _,e in A.events)
        cancelled=[]
        for n in range(9):
            label='Контакт1' if n==0 else f'Unresolved{n}'
            if n:
                mark=A.mark();A.write('/add '+label)
                A.until(lambda e:e['type']=='invitation' and e['value']['label']==label,30,mark)
            mark=A.mark();A.write('/cancel-add '+label)
            A.until(lambda e:e['type']=='contact_cancelled',15,mark)
            mark=A.mark();A.write('/chats');_,catalogue=A.until(lambda e:e['type']=='chats',15,mark)
            assert catalogue['value']['pairs']==[],catalogue
            cancelled.append(dict(label=label,pairs_after=0))
        assert json.loads((out/'A/profile/setup.json').read_text(encoding='utf-8'))['public']==public
        save('invitation-reopen.json',dict(passed=True,same_identity=True,same_subject=True,same_capability=True,
            current_addresses=True,new_recovery=False,relationship=second['value']['relationship'],cancelled=cancelled))
    except Exception as error:
        failure=repr(error);save('failure.json',dict(error=failure,traceback=traceback.format_exc()))
    finally:
        for actor in reversed(actors):
            try:actor.close()
            except Exception as error:failure=failure or repr(error)
        save('result.json',dict(passed=failure is None,error=failure,scope='pending-invitation-reopen'))
    if failure:raise SystemExit(1)

def owned_ctrl_c(actor,out):
    from ctypes import wintypes as w
    k=ctypes.WinDLL('kernel32',use_last_error=True)
    k.AttachConsole.argtypes=[w.DWORD];k.AttachConsole.restype=w.BOOL
    k.FreeConsole.argtypes=[];k.FreeConsole.restype=w.BOOL
    k.SetConsoleCtrlHandler.argtypes=[ctypes.c_void_p,w.BOOL];k.SetConsoleCtrlHandler.restype=w.BOOL
    k.GetConsoleProcessList.argtypes=[ctypes.POINTER(w.DWORD),w.DWORD];k.GetConsoleProcessList.restype=w.DWORD
    k.GenerateConsoleCtrlEvent.argtypes=[w.DWORD,w.DWORD];k.GenerateConsoleCtrlEvent.restype=w.BOOL
    k.GetExitCodeProcess.argtypes=[w.HANDLE,ctypes.POINTER(w.DWORD)];k.GetExitCodeProcess.restype=w.BOOL
    assert actor.process.poll() is None
    # FreeConsole detaches ONLY this controller. An inherited parent console
    # must not receive our broadcast; stdout/stderr are independent pipes.
    # Microsoft AttachConsole reports ERROR_ACCESS_DENIED if already attached.
    if not k.FreeConsole():raise ctypes.WinError(ctypes.get_last_error())
    if not k.AttachConsole(actor.process.pid):raise ctypes.WinError(ctypes.get_last_error())
    dispatched=False
    try:
        pids=(w.DWORD*8)();count=k.GetConsoleProcessList(pids,8)
        assert count==2 and set(pids[:count])=={os.getpid(),actor.process.pid},list(pids[:min(count,8)])
        exit_code=w.DWORD()
        assert k.GetExitCodeProcess(w.HANDLE(int(actor.process._handle)),ctypes.byref(exit_code)) and exit_code.value==259
        assert k.SetConsoleCtrlHandler(None,True)
        scope=dict(actor_pid=actor.process.pid,controller_pid=os.getpid(),console_pids=list(pids[:count]),retained_handle_active=True,controller_detached_before_attach=True,signal='CTRL_C_EVENT')
        (out/'signal-scope-before.json').write_text(json.dumps(scope,indent=2)+'\n',encoding='utf-8')
        # CTRL_C_EVENT is broadcast ONLY within the new verified own console.
        assert k.GenerateConsoleCtrlEvent(0,0)
        dispatched=True
        actor.process.wait(timeout=30)
        return scope
    finally:
        if not dispatched:
            assert k.FreeConsole()
            assert k.SetConsoleCtrlHandler(None,False)
        # After dispatch keep the controller's ignore flag/console until its
        # imminent ordinary process exit. FreeConsole resets handlers; doing
        # that while its queued broadcast is arriving can kill the controller.
        # Windows releases this sole remaining hidden client on process exit.

def legacy_readback(exe,out,end,case,signal):
    actors=[];failure=None
    def save(name,value):(out/name).write_text(json.dumps(value,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    try:
        case=case.resolve();assert base.ROOT in case.parents and '.tmp' in case.parts
        baseline=json.loads((case/'legacy-baseline.json').read_text(encoding='utf-8-sig'))
        intent=json.loads((case.parent/'intent-public-proof.json').read_text(encoding='utf-8-sig'))
        A=Actor(exe,case/'A/profile',out,'migrated-readback-'+signal,end,console=signal=='ctrlc');actors.append(A);A.ready()
        histories={}
        for label,key in [('Прежний собеседник','1'),('Прежний собеседник/2','2')]:
            A.select(label);rows=A.history();histories[key]=rows
            old=baseline['initial_histories'][key] if key=='1' else baseline['before_secondary']
            assert len(rows)==len(old)
            for row in old:assert all(next(r for r in rows if r['event_id']==row['event_id'])[k]==v for k,v in row.items())
        assert any(r['request_id']==intent['request_id'] for r in histories['2'])
        assert not any(e['type']=='recovery' for _,e in A.events)
        header=json.loads((case/'A/profile/setup.json').read_text(encoding='utf-8'))
        assert header['public']['account_id']==baseline['public']['account_id'] and header['public']['device_id']==baseline['public']['device_id']
        if signal=='ctrlc':closure=owned_ctrl_c(A,out)
        else:A.process.stdin.close();closure=dict(signal='stdin-EOF')
        A.process.wait(timeout=30);A.close()
        assert any(e['type']=='account_closed' for _,e in A.events)
        save('legacy-readback.json',dict(passed=True,primary_secondary=histories,original_request_id=intent['request_id'],same_account_device=True,new_recovery=False,ordinary_shutdown=closure))
    except Exception as error:
        failure=repr(error);save('failure.json',dict(error=failure,traceback=traceback.format_exc()))
    finally:
        for actor in reversed(actors):
            try:actor.close()
            except Exception as error:failure=failure or repr(error)
        save('result.json',dict(passed=failure is None,error=failure,scope='legacy-primary-secondary-readback-'+signal))
    if failure:raise SystemExit(1)

def legacy_resume(exe,out,end,case):
    """Convert the real same-profile fixture; B remains offline until proofs."""
    case=case.resolve();assert base.ROOT in case.parents and '.tmp' in case.parts
    baseline=json.loads((case/'legacy-baseline.json').read_text(encoding='utf-8-sig'))
    intent=json.loads((case.parent/'intent-public-proof.json').read_text(encoding='utf-8-sig'))
    actors=[];failure=None
    def save(name,value):(out/name).write_text(json.dumps(value,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    try:
        A=Actor(exe,case/'A/profile',out,'migrating-A',end);actors.append(A);A.ready()
        mark=A.mark();A.write('/add C')
        _,link=A.until(lambda e:e['type']=='invitation',120,mark)
        header=json.loads((case/'A/profile/setup.json').read_text(encoding='utf-8'))
        assert header['version']==2 and header.get('migration') is None
        for field in ('account_id','device_id','claim','state_dir','account_root_dir','credential_file','certificate_file'):
            assert header['public'][field]==baseline['public'][field],field
        assert not any(e['type']=='recovery' for _,e in A.events)
        before={r['event_id']:r for r in baseline['before_secondary']}
        A.select('Прежний собеседник/2');secondary=A.history()
        assert all(all(next(r for r in secondary if r['event_id']==eid).get(k)==v for k,v in row.items()) for eid,row in before.items())
        mark=A.mark();A.write('/pending');_,pending=A.until(lambda e:e['type']=='pending',20,mark)
        assert pending['value']['value']['request_id']==intent['request_id'] or any(r.get('request_id')==intent['request_id'] for r in secondary),pending
        if pending['value']['value']['request_id']==intent['request_id']:assert pending['value']['value']['context']==intent['context'],pending
        save('migration-before-peer-return.json',dict(passed=True,same_public=header['public'],secondary=secondary,
            original_request_id=intent['request_id'],original_context=intent['context'],pending=pending['value'],B_offline=True,
            continuous_profile_handoff=True,no_recovery_or_identity_created=True))
        C=Actor(exe,out/'C/profile',out,'migration-C',end,link['value']['invitation']);actors.append(C);C.ready();C.connected()
        A.select('C');C.select('Контакт1')
        text='before-reopen-A-C-'+uuid.uuid4().hex;mark=C.mark();A.send(text)
        C.until(lambda e:e['type']=='message' and e['value']['text']==text,30,mark)
        # Reopen the converted account once before B returns, including its
        # secondary cursor and the original protected/native request identity.
        A.close();A=Actor(exe,case/'A/profile',out,'converted-A-reopened',end);actors.append(A);A.ready()
        A.select('Прежний собеседник/2');reopened=A.history()
        assert {r['event_id']:r for r in reopened}=={r['event_id']:r for r in secondary}
        mark=A.mark();A.write('/pending');_,again=A.until(lambda e:e['type']=='pending',20,mark)
        assert again['value']['value']['request_id']==intent['request_id'] or any(r.get('request_id')==intent['request_id'] for r in reopened)
        save('migration-reopen-before-peer-return.json',dict(passed=True,history=reopened,pending=again['value'],B_offline=True))
        B=Actor(exe,case/'B/profile',out,'legacy-B-returned',end);actors.append(B);_,ready=B.ready()
        if ready['value'].get('permission') in ('expired','not-current'):
            A.write('/renew');A.until(lambda e:e['type']=='renewal',60);A.write('/renew-accept')
            B.until(lambda e:e['type']=='renewal',60);B.write('/renew-accept')
        B.connected()
        mark=B.mark();B.write('/use 2');B.until(lambda e:e['type']=='notice' and 'Выбран чат' in e['text'],10,mark)
        text=baseline['offline'][0]['text']
        B.until(lambda e:e['type']=='message' and e['value']['text']==text,60)
        delivered=B.history();converted=A.history()
        assert {r['event_id']:r['text'] for r in delivered}=={r['event_id']:r['text'] for r in converted}
        # A's new third relationship still uses its original credentials.
        A.select('C');C.select('Контакт1')
        for sender,receiver,name in [(A,C,'A-C'),(C,A,'C-A')]:
            text='migrated-'+name+'-'+uuid.uuid4().hex;mark=receiver.mark();sender.send(text)
            receiver.until(lambda e:e['type']=='message' and e['value']['text']==text,30,mark)
        save('migration-delivery.json',dict(passed=True,secondary=delivered,new_contact=A.history(),B_returned_after_both_A_local_proofs=True))
        print('LEGACY_RUNTIME6_TO_CONTACTS_PASS primary=retained secondary=nonempty protected_original_request=retained',flush=True)
    except Exception as error:
        failure=repr(error);save('failure.json',dict(error=failure,traceback=traceback.format_exc()));print(traceback.format_exc(),flush=True)
    finally:
        for actor in reversed(actors):
            try:actor.close()
            except Exception as error:failure=failure or repr(error)
        save('result.json',dict(passed=failure is None,error=failure,legacy_conversion=True,original_case=str(case)))
    if failure:raise SystemExit(1)

def correction_scope(exe,out,end,mode,fixtures=None):
    """Existing public adapter, fresh profiles or exact native-prepared CAS gaps.

    No DB editing, key copying, global network settings or physical-NAT claim.
    """
    actors=[];failure=None;proof={};samples=[];cleanup_errors=[]
    def save(name,value):(out/name).write_text(json.dumps(value,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    def start(home,label,join=None,hold=False):
        node=Actor(exe,home,out,label,end,join,hold_accept=hold);actors.append(node);return node
    def send(left,right,text):
        mark=right.mark();sent,acked,event=left.send(text)
        seen,row=right.until(lambda e:e['type']=='message' and e['value']['text']==text,30,mark)
        samples.append(dict(text=text,request_id=event['value']['request_id'],event_id=row['value']['event_id'],send_to_visible_ms=(seen-sent)*1000))
    def public(home):return json.loads((home/'setup.json').read_text(encoding='utf-8'))['public']
    os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='1800'
    try:
        if mode=='approval-seed':
            for gap in ('joined','inviter'):
                root=out/gap;A=start(root/'A/profile',gap+'-seed-A');_,link=A.until(lambda e:e['type']=='invitation',180)
                B=start(root/'B/profile',gap+'-seed-B',link['value']['invitation']);A.ready();B.ready();A.connected();B.connected()
                A.select('Контакт1');B.select('Контакт1')
                for left,right,name in ((A,B,'AB'),(B,A,'BA')):send(left,right,gap+'-original-'+name+'-'+uuid.uuid4().hex)
                rows=A.history();assert rows==B.history() and len(rows)==2
                proof[gap]=dict(A_public=public(root/'A/profile'),B_public=public(root/'B/profile'),original_history=rows,B_status=B.status())
                A.close();B.close()
            save('approval-seed.json',proof)
        elif mode=='approval-gaps':
            records=json.loads((fixtures/'fixtures.json').read_text(encoding='utf-8'));assert len(records)==2
            for record in records:
                for field in ('A','B'):record[field]=str(Path(record[field].removeprefix('\\\\?\\')).resolve())
            seed=Path(records[0]['A']).parents[2]
            assert base.ROOT in seed.parents and seed.name=='case' and seed.parent.name.startswith('multi-contact-approval-seed-')
            baseline=json.loads((seed/'approval-seed.json').read_text(encoding='utf-8'))
            for record in records:
                gap=record['gap'];original=baseline[gap];home=Path(record['A']);rel=record['pending']['relationship']
                assert home==seed/gap/'A/profile' and Path(record['B'])==fixtures/gap/'C/profile' and record['real_owner_CAS'] is True
                A=start(home,gap+'-pending-A',hold=True);A.ready()
                A.until(lambda e:e['type']=='confirm' and e['value']['label']=='Pending',30)
                B=start(seed/gap/'B/profile',gap+'-existing-B');B.ready();B.live('Контакт1');A.live('Контакт1')
                assert public(home)==original['A_public']
                A.select('Контакт1');B.select('Контакт1')
                assert A.history()==B.history()==original['original_history']
                pending=next(p for p in A.status()['pairs'] if p['relationship']==rel)
                assert pending['approved'] is False and pending['active'] is False
                # Read-only input does not confirm the pending other contact.
                A.write('/help');A.status()
                b_before=B.current('Контакт1')
                prompt_mark=A.mark();A.select('Контакт1');B.select('Контакт1')
                for left,right,name in ((B,A,'background-BA'),(A,B,'ordinary-AB')):send(left,right,gap+'-'+name+'-'+uuid.uuid4().hex)
                established=A.history();assert established==B.history() and len(established)==4
                assert next(p for p in A.status()['pairs'] if p['relationship']==rel)['approved'] is False
                A.until(lambda e:e['type']=='confirm' and e['value']['label']=='Pending',15,prompt_mark)
                A.write('/accept')
                C=start(Path(record['B']),gap+'-new-C');C.ready();C.live('Pending');A.live('Pending')
                A.select('Pending');C.select('Pending')
                for left,right,name in ((A,C,'AC'),(C,A,'CA')):send(left,right,gap+'-new-'+name+'-'+uuid.uuid4().hex)
                fresh=A.history();assert fresh==C.history() and len(fresh)==2
                before=A.status();assert next(p for p in before['pairs'] if p['relationship']==rel)['approved'] is True
                A.close();C.close()
                A=start(home,gap+'-approved-reopen-A');C=start(Path(record['B']),gap+'-approved-reopen-C')
                A.ready();C.ready();A.live('Pending');C.live('Pending')
                A.select('Pending');C.select('Pending');assert A.history()==C.history()==fresh
                A.select('Контакт1');assert A.history()==B.history()==established
                b_after=B.current('Контакт1')
                assert [s['consent'] for s in b_before['status']]==[s['consent'] for s in b_after['status']]
                assert public(home)==original['A_public'] and public(Path(record['B']))==record['B_public']
                assert not any(e['type'] in ('recovery','invitation','confirm') for node in (A,C) for _,e in node.events)
                proof[gap]=dict(pending_before=pending,before=before,after=A.status(),B_before=b_before,B_after=b_after,original_history=original['original_history'],established_history=established,new_history=fresh,same_account=True,same_invitation=record['pending']['record']['invitation'],same_contexts=record['pending']['record']['contexts'],fresh_explicit_action=True,no_new_invitation_or_profile=True)
                A.close();B.close();C.close()
            save('approval-public-reopen.json',proof)
        else:
            assert mode=='symmetric'
            A=start(out/'A/profile','triangle-A');_,link=A.until(lambda e:e['type']=='invitation',180)
            B=start(out/'B/profile','triangle-B',link['value']['invitation']);A.ready();B.ready();A.connected();B.connected()
            mark=A.mark();A.write('/add C');_,link=A.until(lambda e:e['type']=='invitation',90,mark)
            C=start(out/'C/profile','triangle-C',link['value']['invitation']);C.ready();C.connected();A.live('C')
            mark=B.mark();B.write('/add C');_,link=B.until(lambda e:e['type']=='invitation',90,mark)
            C.write('/add B '+link['value']['invitation']);B.live('C');C.live('B')
            links=[(A,'Контакт1',B,'Контакт1','AB'),(A,'C',C,'Контакт1','AC'),(B,'C',C,'B','BC')]
            for left,ll,right,rl,key in links:
                left.select(ll);right.select(rl)
                for sender,receiver,name in ((left,right,'forward'),(right,left,'back')):send(sender,receiver,key+'-'+name+'-'+uuid.uuid4().hex)
            originals={}
            for left,ll,right,rl,key in links:
                left.select(ll);right.select(rl);originals[key]=left.history();assert originals[key]==right.history()
            identities={label:public(out/label/'profile') for label in ('A','B','C')}
            for node in (A,B,C):assert len(node.status()['pairs'])==2;node.close()
            began=time.perf_counter()
            A=start(out/'A/profile','triangle-A-cold');B=start(out/'B/profile','triangle-B-cold');C=start(out/'C/profile','triangle-C-cold')
            for node in (A,B,C):node.ready()
            local_ready=time.perf_counter();observations=[]
            links=[(A,'Контакт1',B,'Контакт1','AB'),(A,'C',C,'Контакт1','AC'),(B,'C',C,'B','BC')]
            for left,ll,right,rl,key in links:
                left.live(ll,seconds=max(.1,9-(time.perf_counter()-local_ready)));right.live(rl,seconds=max(.1,9-(time.perf_counter()-local_ready)))
                observations.append(dict(pair=key,all_local_ready_to_live_ms=(time.perf_counter()-local_ready)*1000))
                left.select(ll);right.select(rl);assert left.history()==right.history()==originals[key]
                for sender,receiver,name in ((left,right,'forward'),(right,left,'back')):send(sender,receiver,key+'-cold-'+name+'-'+uuid.uuid4().hex)
            assert max(r['all_local_ready_to_live_ms'] for r in observations)<10000,observations
            for left,ll,right,rl,key in links:
                left.select(ll);right.select(rl);assert left.history()==right.history()
            C.close();A.select('Контакт1');B.select('Контакт1')
            for sender,receiver,name in ((A,B,'AB'),(B,A,'BA')):send(sender,receiver,'other-peer-offline-'+name+'-'+uuid.uuid4().hex)
            rows={}
            for left,ll,right,rl,key in links:
                left.select(ll)
                if key=='AB':right.select(rl);rows[key]=left.history();assert rows[key]==right.history() and len(rows[key])==6
                else:
                    # C is conclusively ordinary-closed; compare its last saved history from before close.
                    rows[key]=left.history();assert len(rows[key])==4
            assert all(public(out/label/'profile')==identity for label,identity in identities.items())
            proof=dict(cold_simultaneous_three_accounts=True,contacts_per_account=2,total_control_limit=2,observations=observations,whole_cold_seconds=time.perf_counter()-began,original_histories=originals,histories=rows,offline_C_AB_delivery=True,physical_network=False)
            save('symmetric-public.json',proof)
        notices=[e['value'] for node in actors for _,e in node.events if e['type']=='message']
        observed=[n['event_id'] for n in notices]
        assert len(observed)==len(set(observed)) and set(observed)=={s['event_id'] for s in samples}
        save('correction-notifications.json',dict(passed=True,unique=True,rows=notices))
        save('samples.json',samples)
        print('MULTI_CONTACT_CORRECTION_PUBLIC_PASS',mode,flush=True)
    except Exception as error:
        failure=repr(error);save('failure.json',dict(error=failure,traceback=traceback.format_exc()));print(traceback.format_exc(),flush=True)
    finally:
        for node in reversed(actors):
            try:node.close()
            except Exception as error:
                cleanup_errors.append(dict(actor=node.label,error=repr(error)));failure=failure or repr(error)
        save('result.json',dict(passed=failure is None,error=failure,cleanup_errors=cleanup_errors,scope=mode,actors=[n.label for n in actors],physical_network=False))
    if failure:raise SystemExit(1)

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--exe',required=True,type=Path);p.add_argument('--evidence',required=True,type=Path)
    p.add_argument('--seconds',type=int,default=800);p.add_argument('--samples',type=int,default=4)
    p.add_argument('--smoke',action='store_true')
    p.add_argument('--continuity',action='store_true')
    p.add_argument('--require-latency',action='store_true')
    p.add_argument('--bind-outage',action='store_true')
    p.add_argument('--invitation-reopen',action='store_true')
    p.add_argument('--legacy-prepare',action='store_true')
    p.add_argument('--legacy-resume',type=Path)
    p.add_argument('--legacy-readback',choices=['eof','ctrlc'])
    p.add_argument('--correction',choices=['symmetric','approval-seed','approval-gaps'])
    p.add_argument('--gap-fixtures',type=Path)
    a=p.parse_args();assert 120<=a.seconds<=840 and 1<=a.samples<=12
    out=a.evidence.resolve();out.mkdir(parents=True,exist_ok=False)
    assert base.ROOT in out.parents and '.tmp' in out.parts
    end=time.perf_counter()+a.seconds;actors=[];closed=[];failure=None;samples=[]
    if a.correction:return correction_scope(a.exe,out,end,a.correction,a.gap_fixtures)
    if a.legacy_prepare:return legacy_prepare(a.exe,out,end)
    if a.invitation_reopen:return invitation_reopen(a.exe,out,end)
    if a.legacy_resume:
        return legacy_readback(a.exe,out,end,a.legacy_resume,a.legacy_readback) if a.legacy_readback else legacy_resume(a.exe,out,end,a.legacy_resume)
    nonce=uuid.uuid4().hex;expected={'AB':[],'AC':[]}
    def save(name,value):(out/name).write_text(json.dumps(value,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    def start(label,join=None):
        os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='180' if a.continuity else '1800'
        actor=Actor(a.exe,out/label.split('-')[0]/'profile',out,label,end,join);actors.append(actor);return actor
    def send(sender,receiver,text,phase='steady'):
        mark=receiver.mark();sent,acked,event=sender.send(text)
        visible,row=receiver.until(lambda e:e['type']=='message' and e['value']['text']==text,30,mark)
        sample=dict(text=text,send_ack_ms=(acked-sent)*1000,send_to_visible_ms=(visible-sent)*1000,
            event_id=row['value']['event_id'],request_id=event['value']['request_id'],relationship=row['value'].get('relationship'),context=row['value']['context'],phase=phase)
        if event['value']['event_id'] is not None:assert event['value']['event_id']==row['value']['event_id']
        samples.append(sample);return sample
    try:
        A=start('A');_,link=A.until(lambda e:e['type']=='invitation',180)
        B=start('B',link['value']['invitation']);A.ready();B.ready();A.connected();B.connected()
        A.select('Контакт1');B.select('Контакт1')
        for n in range(a.samples):
            for sender,receiver,d in [(A,B,'AB'),(B,A,'BA')]:
                text=f'{nonce}-{d}-{n}';send(sender,receiver,text);expected['AB'].append(text)
        ownA=json.loads((out/'A/profile/setup.json').read_text(encoding='utf-8'))
        identity=ownA['public']
        identity_pins={k:base.hashlib.sha256(Path(identity[k]).read_bytes()).hexdigest()
            for k in ('credential_file','certificate_file','authority_file','device_list_file','receipt_file')}
        save('account-before-add.json',dict(account=identity['account_id'],device=identity['device_id'],claim=identity['claim'],public_file_hashes=identity_pins))
        mark=A.mark();A.write('/add C');_,link=A.until(lambda e:e['type']=='invitation',90,mark)
        C=start('C',link['value']['invitation']);C.ready();C.connected();A.connected()
        A.select('C');C.select('Контакт1')
        for n in range(a.samples):
            for sender,receiver,d in [(A,C,'AC'),(C,A,'CA')]:
                text=f'{nonce}-{d}-{n}';send(sender,receiver,text);expected['AC'].append(text)
            # The visible target remains C. B must arrive through its own
            # background worker and notification, without switching A.
            text=f'{nonce}-BA-background-{n}';send(B,A,text);expected['AB'].append(text)
        after=json.loads((out/'A/profile/setup.json').read_text(encoding='utf-8'))
        assert after['public']==identity
        assert identity_pins=={k:base.hashlib.sha256(Path(identity[k]).read_bytes()).hexdigest() for k in identity_pins}
        assert sum(e['type']=='recovery' for _,e in A.events)==1
        save('single-identity.json',dict(passed=True,same_public=identity,one_recovery=True,public_file_hashes=identity_pins))
        if not a.smoke:
            B.close();closed.append('B')
            for sender,receiver,d in [(A,C,'A-C-with-B-offline'),(C,A,'C-A-with-B-offline')]:
                text=f'{nonce}-{d}';send(sender,receiver,text);expected['AC'].append(text)
            C.close();closed.append('C')
            pending={}
            for label,key in [('Контакт1','AB'),('C','AC')]:
                A.select(label);texts=[f'{nonce}-{key}-offline-{n}' for n in range(2)]
                receipts={}
                for text in texts:receipts[text]=A.send(text)[2]['value']
                materialization=min(end-60,time.perf_counter()+30)
                while True:
                    rows=A.history();pending[key]={r['text']:r['event_id'] for r in rows if r['text'] in texts}
                    if len(pending[key])==2:break
                    assert time.perf_counter()<materialization,'Accepted original requests not materialized';time.sleep(.1)
                for text in texts:
                    row=next(r for r in rows if r['text']==text)
                    assert row['request_id']==receipts[text]['request_id']
                save('original-requests-'+key+'.json',receipts)
                expected[key]+=texts
            save('pending-before.json',pending)
            A.close();closed.append('A');A=start('A-restarted');A.ready()
            for label,key in [('Контакт1','AB'),('C','AC')]:
                A.select(label);rows=A.history()
                assert {r['text']:r['event_id'] for r in rows if r['text'] in pending[key]}==pending[key]
                original=json.loads((out/('original-requests-'+key+'.json')).read_text(encoding='utf-8'))
                assert {r['text']:r['request_id'] for r in rows if r['text'] in pending[key]}=={t:r['request_id'] for t,r in original.items()}
            save('pending-after-before-peers.json',dict(passed=True,pending=pending,both_peers_offline=True))
            if a.bind_outage:
                A.close();closed.append('A-restarted');outages=[]
                for boundary,variable in [('control','KILOGRAM_TEST_PEER_BIND_ADDRESS'),('data','KILOGRAM_TEST_PEER_DATA_BIND_ADDRESS')]:
                    held=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
                    try:
                        held.setsockopt(socket.SOL_SOCKET,socket.SO_EXCLUSIVEADDRUSE,1);held.bind(('127.0.0.1',0))
                        os.environ[variable]=f'127.0.0.1:{held.getsockname()[1]}'
                        try:A=start('A-'+boundary+'-bind-outage')
                        finally:os.environ.pop(variable,None)
                        A.ready()
                        if boundary=='control':A.until(lambda e:e['type']=='network_unavailable' and e['value']['boundary']=='control-bind',30)
                        def waiting(status):
                            return status.get('network_waiting') is True if boundary=='data' else status.get('control_network_ready') is False
                        stop=min(end-60,time.perf_counter()+30)
                        while True:
                            before=A.status()
                            if waiting(before):break
                            assert time.perf_counter()<stop,'Actual own bind failure missing';time.sleep(.1)
                        local={}
                        for label,key in [('Контакт1','AB'),('C','AC')]:
                            A.select(label);local[key]=A.history()
                            assert {r['text']:r['event_id'] for r in local[key] if r['text'] in pending[key]}==pending[key]
                        held.close()
                        while True:
                            after=A.status()
                            if after.get('network_ready') is True and after.get('control_network_ready') is True:break
                            assert time.perf_counter()<stop,'Own bind failed to recover';time.sleep(.1)
                        for field in ('account','device','claim','incarnation','instance','pid'):assert before[field]==after[field],field
                        outages.append(dict(boundary=boundary,actual_exclusive_socket=True,before=before,after=after,history=local,same_owner=True))
                        A.close();closed.append(A.label)
                    finally:held.close()
                save('bind-outages.json',dict(passed=True,phases=outages,both_peers_offline=True))
                A=start('A-after-bind-outages');A.ready()
            B=start('B-restarted');B.ready();B.connected();B.select('Контакт1')
            C=start('C-restarted');C.ready();C.connected();C.select('Контакт1')
            for actor,key in [(B,'AB'),(C,'AC')]:
                for text in pending[key]:actor.until(lambda e:e['type']=='message' and e['value']['text']==text,45)
        if a.continuity:
            # Genuine signed expiry, no clock edits. B's permission was issued
            # first. Renew it explicitly, then observe C's independent expiry.
            A.current('Контакт1',False);B.current('Контакт1',False)
            A.select('Контакт1');B.select('Контакт1')
            def renew(left,right,label):
                mark=left.mark();left.write('/renew')
                left.until(lambda e:e['type']=='renewal',60,mark);peer_mark=right.mark();left.write('/renew-accept')
                right.until(lambda e:e['type']=='renewal',90,peer_mark);right.write('/renew-accept')
                left.current(label);right.current('Контакт1')
                left.live(label);right.live('Контакт1')
            renew(A,B,'Контакт1')
            A.current('C',False);C.current('Контакт1',False)
            b_before=A.current('Контакт1');A.select('C')
            old_history=A.history();mark=A.mark();A.write('must-not-queue-expired-C')
            _,refusal=A.until(lambda e:e['type']=='operation_error',15,mark)
            assert refusal['value']['accepted'] is False and refusal['value']['queue_admission'] is False
            assert A.history()==old_history
            text=f'{nonce}-B-during-C-expired';send(B,A,text);expected['AB'].append(text)
            C.select('Контакт1');renew(A,C,'C')
            b_after=A.current('Контакт1')
            assert [s['consent'] for s in b_before['status']]==[s['consent'] for s in b_after['status']]
            for sender,receiver,d,key in [(A,C,'C-after-renewal','AC'),(B,A,'B-after-C-renewal','AB')]:
                text=f'{nonce}-{d}';send(sender,receiver,text,phase='after-renewal');expected[key].append(text)
            save('contact-continuity.json',dict(passed=True,genuine_expiry=True,explicit_renewal_both=True,
                C_refusal=refusal,B_before=b_before,B_after=b_after,C_history_during_expiry=old_history))
        histories={}
        for label,key,other in [('Контакт1','AB',B),('C','AC',C)]:
            A.select(label);left=A.history();other.select('Контакт1');right=other.history()
            assert left==right
            assert sorted(r['text'] for r in left)==sorted(expected[key])
            assert len({r['event_id'] for r in left})==len(expected[key])
            histories[key]=dict(A=left,peer=right)
        save('histories.json',histories)
        for sample in samples:
            row=next(r for pair in histories.values() for r in pair['A'] if r['text']==sample['text'])
            assert row['request_id']==sample['request_id'] and row['event_id']==sample['event_id']
        notices={actor.label:[e['value'] for _,e in actor.events if e['type']=='message'] for actor in actors}
        for key,peer_prefix in [('AB','B'),('AC','C')]:
            rows=histories[key]['A'];rel=rows[0]['relationship']
            for node,prefix in [('A','A'),('peer',peer_prefix)]:
                role=next(s['role'] for p in (A if node=='A' else (B if key=='AB' else C)).status()['pairs']
                    if p['relationship']==rel for s in p['status'] if s['context']==rows[0]['context'])
                wanted={r['event_id'] for r in rows if r['role']!=role}
                observed=[r['event_id'] for label,rs in notices.items() if label.split('-')[0]==prefix
                    for r in rs if r['relationship']==rel]
                assert len(observed)==len(set(observed)) and set(observed)==wanted,(key,node,observed,wanted)
        save('notifications.json',dict(passed=True,unique=True,role_correct=True,actors=notices))
        assert sum(e['type']=='recovery' for actor in actors if actor.label.split('-')[0]=='A' for _,e in actor.events)==1
        assert identity_pins=={k:base.hashlib.sha256(Path(identity[k]).read_bytes()).hexdigest() for k in identity_pins}
        values=sorted(s['send_to_visible_ms'] for s in samples if s['phase']=='steady')
        latency=dict(p95_ms=values[base.math.ceil(len(values)*.95)-1],max_ms=max(values),count=len(values),
            gate=a.require_latency,p95_limit_ms=500,max_limit_ms=2000)
        save('latency-summary.json',latency)
        if a.require_latency:assert latency['p95_ms']<500 and latency['max_ms']<=2000,latency
        save('latencies.json',dict(method='same PC driver monotonic send-to-visible, actual frontend; not physical LAN',rows=samples))
        print('PUBLIC_ACCOUNT_ABC_PASS',len(histories['AB']['A']),len(histories['AC']['A']),flush=True)
    except Exception as error:
        failure=repr(error);save('failure.json',dict(error=failure,traceback=traceback.format_exc()));print(traceback.format_exc(),flush=True)
    finally:
        for actor in reversed(actors):
            try:actor.close()
            except Exception as error:
                if actor.label not in closed:failure=failure or repr(error)
        save('result.json',dict(passed=failure is None,error=failure,local_fixture=True,physical_network=False,actors=[x.label for x in actors],samples=samples))
    if failure:raise SystemExit(1)

if __name__=='__main__':main()
