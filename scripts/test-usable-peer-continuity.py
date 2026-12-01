"""Disposable public-path expiry/renewal, under the existing native Job guard.
No wall-clock changes, personal accounts, physical-network or NAT claims.
"""
import argparse,hashlib,json,math,os,runpy,subprocess,time
from pathlib import Path
Actor=runpy.run_path(str(Path(__file__).with_name('test-usable-peer-chat.py')))['Actor']
def load(p):return json.loads(Path(p).read_text(encoding='utf-8-sig'))
def save(p,v):Path(p).write_text(json.dumps(v,ensure_ascii=False,indent=2)+'\n',encoding='utf8')
def identity(home):
    d=load(home/'setup.json');p=d['public']
    return dict(local_id=d['local_id'],contexts=d['contexts'],account=p['account_id'],device=p['device_id'])
def renewal(home):return load(home/'setup.json').get('renewal') or {}
def refs(exe,home):
    p=load(home/'setup.json')['public']
    r=subprocess.run([str(exe),'ordered','peer-continuity','--state-dir',p['state_dir'],'--expect-account',bytes(p['account_id']).hex(),'--expect-claim',p['claim'],'--expect-device',bytes(p['device_id']).hex(),'--action','status'],capture_output=True,timeout=30,creationflags=subprocess.CREATE_NO_WINDOW|subprocess.BELOW_NORMAL_PRIORITY_CLASS)
    assert r.returncode==0,('status helper failed',r.returncode)
    return json.loads(r.stdout)['references']
def wait_state(home,predicate,end,seconds=35):
    until=min(end,time.perf_counter()+seconds)
    while time.perf_counter()<until:
        state=renewal(home)
        if predicate(state):return state
        time.sleep(.05)
    raise TimeoutError('Persisted renewal state did not reach expected predicate')

def startup_expiry(exe,out,end):
    """Real short interval and slow verification-profile startup, no fault hook."""
    nodes=[];closed=[];errors=[];forced=[];failure=None
    try:
        os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='45'
        left=Actor(exe,out/'A',out,'A-startup',end);nodes.append(left)
        _,invite=left.until(lambda e:e['type']=='invitation')
        right=Actor(exe,out/'B',out,'B-startup',end,invite['value']['invitation']);nodes.append(right)
        for node in nodes:
            node.until(lambda e:e['type']=='permission' and e['value'].get('state')=='expired',180)
            assert node.process.poll() is None
        pauses=[e for node in nodes for _,e in node.events if e['type']=='connection_paused']
        assert pauses,'Fixture did not exercise expiry after an actual connect failure'
        assert all(e['value'].get('primary_error') and e['value'].get('permission_expired') is True for e in pauses)
        assert all(load(out/side/'consent/inputs.json')['ttl']==45 for side in ['A','B'])
        save(out/'startup-expiry.json',dict(passed=True,actual_short_signed_interval=True,clock_override=False,primary_errors=pauses,both_same_profiles_remain_open_readonly=True))
    except Exception as e:failure=f'{type(e).__name__}: {e}';raise
    finally:
        for node in nodes:
            try:node.close();closed.append(node.label)
            except Exception as e:
                errors.append(dict(label=node.label,error=str(e)))
                if node.process.poll() is None:
                    forced.append(node.label);node.process.kill();node.process.wait(timeout=10)
        save(out/'result.json',dict(passed=failure is None and not errors and not forced,failure=failure,ordinary_closed=closed,forced_frontends=forced,cleanup_errors=errors,scope='permission_expires_during_initial_connect',public_path=True,exe_sha256=hashlib.sha256(exe.read_bytes()).hexdigest()))

def simultaneous(exe,out,end):
    """Both people really approve distinct requests while the other is offline."""
    active=[None,None];actors=[];closed=[];errors=[];forced=[];failure=None;homes=[out/'A',out/'B']
    def start(i,label,join=None):
        node=Actor(exe,homes[i],out,label,end,join);active[i]=node;actors.append(node);return node
    def close(i):active[i].close();closed.append(active[i].label);active[i]=None
    try:
        os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='300'
        left=start(0,'A-initial');_,invite=left.until(lambda e:e['type']=='invitation');right=start(1,'B-initial',invite['value']['invitation'])
        left.ready();right.ready();left.connected();right.connected();same=[identity(h) for h in homes]
        close(1);m=left.mark();left.write('/renew');p=left.until(lambda e:e['type']=='renewal',30,m)[1]['value'];left.write('/renew-accept')
        ownA=0 if same[0]['device']<same[1]['device'] else 1
        wait_state(homes[0],lambda s:s.get('pending',{}).get('approved') and s['pending']['packet']['approvals'][ownA] is not None,end);close(0)
        right=start(1,'B-independent');right.ready()
        m=right.mark();right.write('/renew');q=right.until(lambda e:e['type']=='renewal',30,m)[1]['value'];assert p['id']!=q['id'];right.write('/renew-accept')
        wait_state(homes[1],lambda s:s.get('pending',{}).get('approved') and s['pending']['packet']['approvals'][1-ownA] is not None,end);close(1)
        before=[refs(exe,h) for h in homes];assert before[0]==before[1]
        save(out/'independent-approved.json',dict(A=p,B=q,references=before))
        left=start(0,'A-both-returned');right=start(1,'B-both-returned')
        for node in [left,right]:node.until(lambda e:e['type'] in ('renewal','renewal_pending','ready'),30)
        winner=min(p['id'],q['id']);loser=0 if p['id']!=winner else 1;node=[left,right][loser];own=[ownA,1-ownA][loser]
        node.until(lambda e:e['type']=='renewal' and e['value']['id']==winner,45)
        state=renewal(homes[loser]);assert not state['pending']['approved'] and state['pending']['packet']['approvals'][own] is None
        assert any(e['type']=='renewal_changed' for _,e in node.events)
        assert state['retired']==max(p['id'],q['id']) and [refs(exe,h) for h in homes]==before
        node.write('/renew-accept')
        for h in homes:wait_state(h,lambda s:s.get('pending') is None and s.get('active',{}).get('body',{}).get('id')==winner,end,60)
        left.connected();right.connected();assert [identity(h) for h in homes]==same
        for sender,receiver,text in [(left,right,'collision-winner-A'),(right,left,'collision-winner-B')]:
            m=receiver.mark();sender.send(text);receiver.until(lambda e:e['type']=='message' and e['value']['text']==text,30,m)
        history=left.history();assert history==right.history() and len(history)==2
        save(out/'collision.json',dict(passed=True,winner=winner,losing_side=loser,old_approval_not_reused=True,new_explicit_approval_required=True,no_install_before_new_approval=True,identities_unchanged=True,history=history))
        close(0);close(1)
    except Exception as e:failure=f'{type(e).__name__}: {e}';raise
    finally:
        for i,node in enumerate(active):
            if node:
                try:close(i)
                except Exception as e:
                    errors.append(dict(label=node.label,error=str(e)))
                    if node.process.poll() is None:forced.append(node.label);node.process.kill();node.process.wait(timeout=10)
        save(out/'result.json',dict(passed=failure is None and not errors and not forced,failure=failure,ordinary_closed=closed,forced_frontends=forced,cleanup_errors=errors,scope='independent_approved_collisions',public_path=True,exe_sha256=hashlib.sha256(exe.read_bytes()).hexdigest()))
def late_proposal(exe,out,end):
    """Current permission stays valid; only a previously approved PROPOSAL expires."""
    active=[None,None];closed=[];failure=None;forced=[];cleanup_errors=[];homes=[out/'A',out/'B'];actors=[]
    def start(side,label,join=None):
        node=Actor(exe,homes[side],out,label,end,join);active[side]=node;actors.append(node);return node
    def close(side):
        active[side].close();closed.append(active[side].label);active[side]=None
    try:
        os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='300'
        left=start(0,'A-initial');_,invite=left.until(lambda e:e['type']=='invitation');right=start(1,'B-initial',invite['value']['invitation'])
        left.ready();right.ready();left.connected();right.connected();same=[identity(h) for h in homes]
        close(0);os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='3'
        left=start(0,'A-short-proposal');left.ready();left.connected();mark=left.mark();left.write('/renew')
        _,event=left.until(lambda e:e['type']=='renewal',30,mark);old=event['value'];left.write('/renew-accept')
        wait_state(homes[0],lambda s:s.get('pending',{}).get('approved'),end)
        while time.time()<=old['expires']+1:time.sleep(.1)
        markB=right.mark();right.write('/renew');_,event=right.until(lambda e:e['type']=='renewal',30,markB)
        new=event['value'];assert new['id']!=old['id'];markA=left.mark();right.write('/renew-accept')
        _,event=left.until(lambda e:e['type']=='renewal' and e['value']['id']==new['id'],20,markA)
        state=renewal(homes[0]);assert not state['pending']['approved']
        own=0 if same[0]['device']<same[1]['device'] else 1
        assert state['pending']['packet']['approvals'][own] is None
        assert [identity(h) for h in homes]==same
        save(out/'expired-proposal-reconsidered.json',dict(passed=True,old_proposal=old,new_proposal=new,old_approval_not_reused=True,current_permission_not_expired=True,identities_unchanged=True))
        close(0);close(1)
    except Exception as e:failure=f'{type(e).__name__}: {e}';raise
    finally:
        for side,node in enumerate(active):
            if node:
                try:close(side)
                except Exception as e:
                    cleanup_errors.append(dict(label=node.label,error=str(e)))
                    if node.process.poll() is None:
                        forced.append(node.label);node.process.kill();node.process.wait(timeout=10)
        save(out/'result.json',dict(passed=failure is None and not forced and not cleanup_errors,failure=failure,ordinary_closed=closed,forced_frontends=forced,cleanup_errors=cleanup_errors,scope='expired_proposal_not_permission',public_path=True,personal_profiles_used=False,exe_sha256=hashlib.sha256(exe.read_bytes()).hexdigest()))
def main():
    ap=argparse.ArgumentParser(description=__doc__);ap.add_argument('--exe',type=Path,required=True);ap.add_argument('--evidence',type=Path,required=True);ap.add_argument('--seconds',type=int,default=840);ap.add_argument('--samples',type=int,default=5);ap.add_argument('--late-proposal',action='store_true');ap.add_argument('--startup-expiry',action='store_true');ap.add_argument('--simultaneous',action='store_true')
    a=ap.parse_args();exe=a.exe.resolve();out=a.evidence.resolve();out.mkdir(parents=True,exist_ok=False)
    assert '.tmp' in out.parts and exe.name=='kilogram-peer.exe' and 1<=a.samples<=20
    assert sum([a.late_proposal,a.startup_expiry,a.simultaneous])<=1
    if a.simultaneous:return simultaneous(exe,out,time.perf_counter()+a.seconds)
    if a.startup_expiry:return startup_expiry(exe,out,time.perf_counter()+a.seconds)
    if a.late_proposal:return late_proposal(exe,out,time.perf_counter()+a.seconds)
    homes=[out/'A',out/'B'];actors=[];closed=[];forced=[];cleanup_errors=[];end=time.perf_counter()+a.seconds;failure=None;active=[None,None];samples=[];phase='initial pairing'
    def start(side,label,join=None):
        node=Actor(exe,homes[side],out,label,end,join);actors.append(node);active[side]=node;return node
    def close(side):
        node=active[side];assert node;node.close();closed.append(node.label);active[side]=None
    def exchange(sender,receiver,text):
        mark=receiver.mark();sent,acked,event=sender.send(text);seen,_=receiver.until(lambda e:e['type']=='message' and e['value']['text']==text,45,mark)
        samples.append(dict(text=text,send_to_visible_ms=(seen-sent)*1000,send_ack_ms=(acked-sent)*1000));return event
    def prompt(node,since=0):return node.until(lambda e:e['type']=='renewal',40,since)[1]['value']
    try:
        os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='90'
        left=start(0,'A-initial');_,invite=left.until(lambda e:e['type']=='invitation');right=start(1,'B-initial',invite['value']['invitation'])
        left.ready();right.ready();left.connected();right.connected()
        identities=[identity(h) for h in homes]
        print('actual initial public pairing/admission complete',flush=True)
        exchange(left,right,'continuity-original-A');exchange(right,left,'continuity-original-B')
        original=left.history();assert original==right.history() and len(original)==2
        close(1)
        pending=['continuity-pending-0','continuity-pending-1']
        for text in pending:left.send(text)
        before=left.history();pending_ids={r['text']:r['event_id'] for r in before if r['text'] in pending};assert len(pending_ids)==2
        close(0)
        inputs=load(homes[0]/'consent/inputs.json');expiry=inputs['not_before']+inputs['ttl']
        assert inputs['ttl']==90
        phase='genuine initial expiry'
        while time.time()<=expiry+1:
            assert time.perf_counter()<end;time.sleep(.2)
        # A new proposal has a longer genuine signed interval, enough for a
        # person to wait longer than the old120s prompt limit. Initial expiry
        # remains the actual90s signature above, not a clock override.
        os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='240'
        left=start(0,'A-expired');left.ready();expired=left.history();assert expired==before
        mark=left.mark();left.write('must-not-materialize-expired')
        left.until(lambda e:e['type']=='operation_error' and e['value'].get('code')=='permission_required',10,mark)
        assert left.history()==before
        initial_refs=refs(exe,homes[0]);mark=left.mark();left.write('/renew');offer=prompt(left,mark)
        print('expired history/read-only refusal checked; human approval wait started',flush=True)
        phase='unapproved wait and reopen'
        state=renewal(homes[0]);assert not state['pending']['approved'] and all(s is None for s in state['pending']['packet']['approvals'])
        wait_until=time.perf_counter()+125
        duplicate=subprocess.run([str(exe),'--profile',str(homes[0]),'--jsonl'],input=b'/quit\n',capture_output=True,timeout=10,creationflags=subprocess.CREATE_NO_WINDOW|subprocess.BELOW_NORMAL_PRIORITY_CLASS)
        assert duplicate.returncode!=0 and not duplicate.stdout and b'Close the existing account window first' in duplicate.stderr
        save(out/'confirmation-ownership.json',dict(passed=True,exit=duplicate.returncode,stdout_empty=True,stage='unapproved renewal waiting'))
        while time.perf_counter()<wait_until:
            assert left.process.poll() is None and time.perf_counter()<end;time.sleep(.2)
        assert refs(exe,homes[0])==initial_refs and not renewal(homes[0])['pending']['approved']
        assert sum(e['type']=='renewal' and e['value']['id']==offer['id'] for _,e in left.events)==1
        close(0)
        left=start(0,'A-unapproved-reopened');left.ready();assert prompt(left)['id']==offer['id'];assert left.history()==before
        left.process.stdin.close();left.process.wait(timeout=30);left.reader.join(timeout=2)
        assert left.process.returncode==0 and not left.reader.is_alive()
        close(0)
        left=start(0,'A-after-unapproved-EOF');left.ready();assert prompt(left)['id']==offer['id'];assert left.history()==before
        left.write('/renew-accept');wait_state(homes[0],lambda s:s.get('pending',{}).get('approved') and s['pending']['packet']['approvals'][0 if identities[0]['device']<identities[1]['device'] else 1] is not None,end)
        close(0)
        left=start(0,'A-approved-reopened');left.ready();left.until(lambda e:e['type']=='renewal_pending',20)
        assert not any(e['type'] in ('recovery','invitation','renewal') for _,e in left.events)
        phase='peer decline'
        right=start(1,'B-expired');right.ready();assert right.history()==original
        assert prompt(right)['id']==offer['id'];right.write('/renew-decline')
        wait_state(homes[1],lambda s:s.get('pending') is None and s.get('declined') is not None,end)
        wait_state(homes[0],lambda s:s.get('pending') is None and s.get('declined') is not None,end)
        assert refs(exe,homes[0])==initial_refs and refs(exe,homes[1])==initial_refs
        save(out/'expired-history-approval-decline.json',dict(passed=True,initial_signed_ttl=90,human_wait_seconds=125,no_approval_before_input=True,no_repeated_prompt=True,unapproved_reopen_same_id=True,unapproved_EOF_ordinary_and_no_mutation=True,approved_reopen_no_prompt=True,expired_send_refused=True,original_history=original,offline_history=expired,pending_ids=pending_ids,permission_refs_unchanged_on_decline=True))
        print('125s wait/ownership/EOF/reopen/explicit decline checked',flush=True)
        accepted=[]
        packets=[]
        later_ids={}
        for round in range(3):
            phase=f'public renewal {round+1}'
            markA=left.mark();markB=right.mark();left.write('/renew');p=prompt(left,markA);assert p['id']!=offer['id']
            left.write('/renew-accept')
            # A declined generation is reconsidered only on B's explicit action;
            # first retain the exact new signed peer request in the public queue.
            time.sleep(2)
            right.write('/renew');q=prompt(right,markB);assert q['id']==p['id'];right.write('/renew-accept')
            for h in homes:wait_state(h,lambda s:s.get('pending') is None and s.get('active',{}).get('body',{}).get('id')==p['id'],end,60)
            left.until(lambda e:e['type']=='connection' and e['value'].get('status',{}).get('live_admitted') is True,120,markA)
            right.until(lambda e:e['type']=='connection' and e['value'].get('status',{}).get('live_admitted') is True,120,markB)
            assert [identity(h) for h in homes]==identities
            if round==0:
                for text in pending:right.until(lambda e:e['type']=='message' and e['value']['text']==text,45)
            if round==2:
                for text in later_ids:right.until(lambda e:e['type']=='message' and e['value']['text']==text,45)
            exchange(left,right,f'continuity-after-renewal-{round}-A');exchange(right,left,f'continuity-after-renewal-{round}-B')
            lh=left.history();rh=right.history();assert lh==rh and len(lh)==6+2*round+len(later_ids)
            assert len({r['event_id'] for r in lh})==len(lh)
            assert all(any(r['text']==text and r['event_id']==event for r in lh) for text,event in pending_ids.items())
            accepted.append(dict(id=p['id'],history=lh,previous_refs=[renewal(h)['active']['approvals'][0 if identities[i]['device']<identities[1-i]['device'] else 1]['previous'] for i,h in enumerate(homes)]))
            packets.append(renewal(homes[0])['active'])
            print('accepted public renewal',round+1,'exact history',len(lh),flush=True)
            if round==1:
                # Pending rows from a LATER permission interval must survive
                # live expiry, restart and the NEXT renewal as well as history.
                close(1)
                later=['continuity-later-pending-0','continuity-later-pending-1']
                for text in later:left.send(text)
                queued=left.history();later_ids={r['text']:r['event_id'] for r in queued if r['text'] in later};assert len(later_ids)==2
                expiry=renewal(homes[0])['active']['body']['expires'];mark=left.mark()
                phase='later interval live expiry and restart'
                left.until(lambda e:e['type']=='permission' and e['value'].get('state')=='expired',260,mark)
                live_expired=left.history();assert live_expired==queued
                close(0)
                left=start(0,'A-later-expired-reopened');left.ready();reopened=left.history();assert reopened==queued
                right=start(1,'B-later-expired-reopened');right.ready();assert right.history()==rh
                save(out/'later-interval-pending-live-expiry.json',dict(passed=True,signed_expires=expiry,pending_ids=later_ids,A_before=queued,A_live_expired=live_expired,A_reopened=reopened,B_history_before_return=rh,ordinary_restart_no_invitation=True))
                print('later pending IDs survived actual live expiry and ordinary restart',flush=True)
        # Model the narrow lost FRONTEND acknowledgement after actual durable
        # slot commits. This is a declared control-record fixture, not a process
        # crash claim. Native tests independently interrupt after actual slot0.
        close(0)
        phase='modeled lost frontend acknowledgement'
        setup_path=homes[0]/'setup.json';record=load(setup_path)
        assert record['renewal']['active']==packets[-1]
        record['renewal']['active']=packets[-2]
        own=0 if identities[0]['device']<identities[1]['device'] else 1
        record['renewal']['pending']=dict(packet=packets[-1],baseline=packets[-1]['approvals'][own]['previous'],approved=True,installed=[False,False])
        temp=homes[0]/'.lost-ack-fixture.json';assert not temp.exists();save(temp,record);os.replace(temp,setup_path)
        left=start(0,'A-modeled-lost-ack');left.ready();left.connected()
        assert not any(e['type'] in ('recovery','invitation','renewal','confirm') for _,e in left.events)
        assert renewal(homes[0])['active']==packets[-1] and renewal(homes[0])['pending'] is None
        assert left.history()==right.history()==accepted[-1]['history']
        exchange(left,right,'continuity-after-ack-recovery-A');exchange(right,left,'continuity-after-ack-recovery-B')
        final=left.history();assert final==right.history() and len(final)==14
        assert len({r['event_id'] for r in final})==14
        assert all(any(r['text']==text and r['event_id']==event for r in final) for text,event in {**pending_ids,**later_ids}.items())
        save(out/'modeled-lost-frontend-ack.json',dict(passed=True,modeled_control_record_NOT_process_crash=True,actual_durable_target_packet=packets[-1],previous_frontend_active_id=packets[-2]['body']['id'],reconciled_without_approval_prompt=True,final_history=final))
        values=sorted(s['send_to_visible_ms'] for s in samples)
        save(out/'successive-renewals-history.json',dict(passed=True,accepted=accepted,identities=identities,pending_ids=pending_ids,latency_samples=samples,p95_ms=values[math.ceil(.95*len(values))-1]))
        close(0);close(1)
        phase='complete'
    except Exception as e:
        failure=f'{type(e).__name__}: {e}';raise
    finally:
        for side in range(2):
            node=active[side]
            if node:
                try:close(side)
                except Exception as e:
                    cleanup_errors.append(dict(label=node.label,error=str(e)))
                    if node.process.poll() is None:
                        forced.append(node.label);node.process.kill();node.process.wait(timeout=10)
        save(out/'result.json',dict(passed=failure is None and not forced and not cleanup_errors,failure=failure,phase=phase,ordinary_closed=closed,forced_frontends=forced,cleanup_errors=cleanup_errors,public_path=True,personal_profiles_used=False,local_fixture_NOT_physical_LAN_or_NAT=True,exe_sha256=hashlib.sha256(exe.read_bytes()).hexdigest()))
if __name__=='__main__':main()
