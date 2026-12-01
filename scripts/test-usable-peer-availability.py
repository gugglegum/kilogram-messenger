"""Actual public local-first opening; owned unavailable HTTPS relay and UDP bind.

No Windows/network changes. Run inside the existing finite native Job guard.
"""
import argparse,hashlib,json,os,runpy,socket,subprocess,threading,time
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1]
Base=runpy.run_path(str(ROOT/'scripts/test-usable-peer-chat.py'))['Actor']
def load(p):return json.loads(p.read_text(encoding='utf-8-sig'))
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
def save(p,v):p.write_text(json.dumps(v,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')

class Actor(Base):
    def __init__(self,exe,home,out,label,deadline,join=None,relay=None,bind=None):
        self.hold_accept=False;self.label=label;self.deadline=deadline;self.events=[]
        self.condition=threading.Condition();self.input_lock=threading.Lock();self.launched=time.perf_counter()
        argv=[str(exe),'--profile',str(home),'--jsonl']
        if join:argv+=['--join',join]
        if relay:argv+=['--relay',relay]
        env=os.environ.copy()
        if bind:env['KILOGRAM_TEST_PEER_BIND_ADDRESS']=bind
        self.log=(out/(label+'.jsonl')).open('x',encoding='utf-8');self.err=(out/(label+'.stderr.bin')).open('xb')
        self.process=subprocess.Popen(argv,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=self.err,env=env,
            creationflags=subprocess.CREATE_NO_WINDOW|subprocess.BELOW_NORMAL_PRIORITY_CLASS)
        self.reader=threading.Thread(target=self.read,daemon=True);self.reader.start()
    def information(self):
        mark=self.mark();self.write('/status');_,status=self.until(lambda e:e['type'] in ('lifecycle','permission') or (e['type']=='result' and 'status' in e['value']),10,mark)
        mark=self.mark();self.write('/help');_,help_event=self.until(lambda e:e['type']=='help',10,mark)
        return dict(status=status,help=help_event)
    def failed_exit(self):
        code=self.process.wait(timeout=20);self.reader.join(2)
        assert code!=0 and not self.reader.is_alive()
        self.log.close();self.err.close();return code

class UnavailableRelay:
    def __init__(self):
        self.socket=socket.socket();self.socket.bind(('127.0.0.1',0));self.socket.listen();self.socket.settimeout(.2)
        self.url=f'https://127.0.0.1:{self.socket.getsockname()[1]}/';self.stopped=threading.Event();self.accepted=0
        self.thread=threading.Thread(target=self.run,daemon=True);self.thread.start()
    def run(self):
        while not self.stopped.is_set():
            try:conn,_=self.socket.accept()
            except socket.timeout:continue
            except OSError:return
            self.accepted+=1;conn.close() # No valid TLS/relay service is available here.
    def close(self):
        self.stopped.set();self.socket.close();self.thread.join(2);assert not self.thread.is_alive()

def held_udp():
    s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET,socket.SO_EXCLUSIVEADDRUSE,1);s.bind(('127.0.0.1',0))
    return s,f'127.0.0.1:{s.getsockname()[1]}'

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--exe',required=True,type=Path);p.add_argument('--evidence',required=True,type=Path);p.add_argument('--baseline',action='store_true');p.add_argument('--rendezvous-only',action='store_true');a=p.parse_args()
    assert not (a.baseline and a.rendezvous_only)
    out=a.evidence.resolve();out.mkdir(parents=True,exist_ok=False);assert ROOT in out.parents and '.tmp' in out.parts
    exe=a.exe.resolve();start=time.perf_counter();end=start+840;actors=[];failure=None;forced=[];sock=None;relay=UnavailableRelay();expected=[];facts={}
    os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='120'
    def actor(label,side,**kwargs):
        x=Actor(exe,out/side/'profile',out,label,end,**kwargs);actors.append(x);return x
    def send(x,y,text):
        mark=y.mark();x.send(text);y.until(lambda e:e['type']=='message' and e['value']['text']==text,45,mark);expected.append(text)
    def refused(x,text,code):
        mark=x.mark();x.write(text);_,e=x.until(lambda e:e['type']=='operation_error',10,mark);assert e['value']['code']==code,e;return e
    try:
        A=actor('A','A',relay=relay.url if a.baseline or a.rendezvous_only else None);_,invite=A.until(lambda e:e['type']=='invitation',60)
        B=actor('B','B',join=invite['value']['invitation']);A.ready();B.ready();A.connected();B.connected()
        send(A,B,'availability-online-A');send(B,A,'availability-online-B')
        mark=A.mark();closing=time.perf_counter();B.close()
        observed,_=A.until(lambda e:e['type']=='connection' and e['value']['status']['live_admitted'] is False,15,mark)
        facts['recipient_offline_observation']=dict(mark_before_close=mark,close_started=closing,observed=observed)
        queued=['availability-pending-0','availability-pending-1'];acks=[]
        for text in queued:acks.append(A.send(text)[2]);expected.append(text)
        before=A.history();pending={r['text']:r['event_id'] for r in before if r['text'] in queued};assert len(pending)==2
        facts['offline_peer']=dict(queued_acknowledgements=acks,original_pending=pending,history=before,relay_unavailable=relay.url if a.baseline or a.rendezvous_only else None)
        A.close();home=out/'A/profile';original={n:sha(home/n) for n in ('setup.json','peer-network.sealed')}
        selected=load(home/'setup.json');identity={k:selected[k] for k in ('local_id','contexts','public')}
        if a.rendezvous_only:
            A=actor('A-unavailable-relay-open','A');A.ready();assert A.history()==before
            extra='availability-queued-after-unavailable-relay-open';A.send(extra)
            local=A.history();assert len(local)==5 and {r['text']:r['event_id'] for r in local if r['text'] in queued}==pending
            A.close();A=actor('A-unavailable-relay-open-again','A');A.ready();assert A.history()==local;A.close()
            assert relay.accepted>0
            facts['unavailable_rendezvous_reopening']=dict(passed=True,history=local,original_pending=pending,queued_new_text=extra,TLS_attempts=relay.accepted,delivery_after_relay_return_NOT_tested=True)
            save(out/'facts.json',facts);return
        sock,address=held_udp();A=actor('A-bind-unavailable','A',bind=address)
        if a.baseline:
            code=A.failed_exit();assert not any(e['type'] in ('ready','history') for _,e in A.events)
            assert original=={n:sha(home/n) for n in original}
            facts['baseline']=dict(observed_gap=True,exit=code,no_local_history_UI=True,profile_unchanged=True,real_exclusive_UDP_bind=True)
            save(out/'facts.json',facts);return
        tick,local=A.until(lambda e:e['type']=='ready' and e['value'].get('local_only') is True,30)
        facts['first_local_ms']=(tick-A.launched)*1000
        assert A.history()==before;facts['local_information']=A.information()
        refused(A,'availability-not-accepted','network_unavailable');assert A.history()==before
        renewal=refused(A,'/renew','network_unavailable');assert renewal['value']['operation']=='renew'
        assert original=={n:sha(home/n) for n in original}
        duplicate=subprocess.run([str(exe),'--profile',str(home),'--jsonl'],input=b'/quit\n',capture_output=True,timeout=10,
            creationflags=subprocess.CREATE_NO_WINDOW|subprocess.BELOW_NORMAL_PRIORITY_CLASS)
        assert duplicate.returncode and not duplicate.stdout and b'Close the existing account window' in duplicate.stderr
        facts['locked_during_local_only']=dict(exit=duplicate.returncode,stdout_empty=True)
        A.close();A=actor('A-bind-unavailable-restarted','A',bind=address)
        A.until(lambda e:e['type']=='ready' and e['value'].get('local_only') is True,30);assert A.history()==before
        assert original=={n:sha(home/n) for n in original}
        facts['two_local_proofs_before_B_return']=dict(pending=pending,exact_history=True)
        restored=time.perf_counter();sock.close();sock=None
        A.until(lambda e:e['type']=='ready' and 'runtime_instance' in e['value'],90)
        facts['release_to_runtime_ms']=(time.perf_counter()-restored)*1000
        assert {r['text']:r['event_id'] for r in A.history() if r['text'] in queued}==pending
        B=actor('B-restarted','B');B.ready();A.connected();B.connected()
        facts['recovery_to_live_ms']=(time.perf_counter()-restored)*1000
        for text in queued:B.until(lambda e:e['type']=='message' and e['value']['text']==text,45)
        send(A,B,'availability-return-A');send(B,A,'availability-return-B')
        left=A.history();right=B.history();assert left==right and len(left)==len(expected)==6
        assert len({r['event_id'] for r in left})==6 and {r['text'] for r in left}==set(expected)
        assert {r['text']:r['event_id'] for r in left if r['text'] in queued}==pending
        notices=[e['value'] for node in actors for _,e in node.events if e['type']=='message']
        assert len(notices)==6 and {r['text'] for r in notices}==set(expected) and len({r['event_id'] for r in notices})==6
        save(out/'history.json',dict(A=left,B=right,pending=pending));save(out/'notifications.json',notices)
        A.close();B.close()
        selected=load(home/'setup.json');assert identity=={k:selected[k] for k in identity};facts['identity_and_contexts_unchanged']=identity
        sock,address=held_udp();negative=[]
        setup=load(home/'setup.json');proof=home/'consent'/setup['consent']['final_artifact']['name']
        for path in [home/'peer-network.sealed',proof]:
            raw=path.read_bytes();changed=bytearray(raw);changed[-1]^=1;path.write_bytes(changed)
            try:
                node=actor('negative-'+path.suffix.lstrip('.'),'A',bind=address);code=node.failed_exit()
                assert not any(e['type'] in ('network_unavailable','ready') for _,e in node.events)
                negative.append(dict(file=path.relative_to(home).as_posix(),exit=code,no_offline_reclassification=True))
            finally:path.write_bytes(raw)
        facts['authority_and_DPAPI_negatives']=negative
        # Actual expiry uses a short signed disposable interval, never changed clocks.
        node=actor('A-expired-local','A',bind=address)
        node.until(lambda e:e['type']=='ready' and e['value'].get('local_only'),30)
        node.until(lambda e:e['type']=='permission' and e['value'].get('state')=='expired',160)
        info=node.information();assert info['status']['value']['state']=='expired'
        assert node.history()==left;refused(node,'availability-expired-not-accepted','permission_required')
        node.process.stdin.close();assert node.process.wait(timeout=20)==0;node.close()
        facts['expired_history_EOF']=dict(exact=True,not_accepted=True,exit=0,information=info)
        statuses=[e['value']['status'] for n in actors for _,e in n.events if e['type']=='connection' and e['value']['status']['live_admitted']]
        assert statuses
        facts['recovered_routes']=sorted({tuple(s['selected_routes']) for s in statuses})
        save(out/'facts.json',facts)
    except Exception as e:
        failure=f'{type(e).__name__}: {e}';raise
    finally:
        if sock:sock.close()
        for node in actors:
            if node.process.poll() is None:
                try:node.close()
                except Exception:
                    forced.append(node.label);node.process.kill();node.process.wait(timeout=5)
        relay.close()
        save(out/'result.json',dict(passed=failure is None and not forced,baseline=a.baseline,rendezvous_only=a.rendezvous_only,failure=failure,forced=forced,
            elapsed=time.perf_counter()-start,exe_sha256=sha(exe),physical_network=False,Windows_settings_changed=False))
if __name__=='__main__':main()
