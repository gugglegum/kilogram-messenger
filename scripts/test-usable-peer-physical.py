"""One physical public-path case. Internal SSH only moves test control/evidence;
messages, pairing, signed locators and reconnect use the ordinary product path.
Readiness is established separately before this bounded active driver starts.
"""
import argparse,base64,hashlib,json,math,os,runpy,subprocess,time
from pathlib import Path
Actor=runpy.run_path(str(Path(__file__).with_name('test-usable-peer-chat.py')))['Actor']
def load(p):return json.loads(Path(p).read_text(encoding='utf-8-sig'))
def dump(p,v):Path(p).write_text(json.dumps(v,indent=2,ensure_ascii=False)+'\n',encoding='utf8')
class Laptop:
    def __init__(self,box,connection=None):
        self.box=str(box).rstrip('/\\');self.sequence=0;self.connection=load(connection) if connection else None
        if self.connection:
            c=self.connection;assert c['v']==1 and c['host']=='PAUL_HP_OMEN'
            assert hashlib.sha256(Path(c['known_hosts']).read_bytes()).hexdigest()==c['known_hosts_sha256']
    def ps(self,code,seconds=25):
        c=self.connection
        opts=['-i',c['identity'],'-o','BatchMode=yes','-o','StrictHostKeyChecking=yes','-o','UserKnownHostsFile='+c['known_hosts'],'-o','BindAddress='+c['bind'],'-o','ConnectTimeout=7','-o','ServerAliveInterval=5','-o','ServerAliveCountMax=2']
        code="$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue';[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);"+code
        command=['C:/Windows/System32/OpenSSH/ssh.exe','-T',*opts,c['user']+'@'+c['ip'],'powershell.exe','-NoProfile','-NonInteractive','-OutputFormat','Text','-EncodedCommand',base64.b64encode(code.encode('utf-16le')).decode()]
        for attempt in range(3):
            try:r=subprocess.run(command,capture_output=True,timeout=seconds)
            except subprocess.TimeoutExpired:
                if attempt==2:raise
                continue
            if r.returncode!=255 or attempt==2:break
        if r.returncode:raise RuntimeError(('bounded SSH',r.returncode,r.stderr.decode('utf8',errors='replace')[:1600]))
        return r.stdout.decode('utf-8-sig').strip()
    def read(self,name):
        p=self.box+'/'+name
        if not self.connection:return load(p) if Path(p).exists() else None
        text=self.ps("$p='"+p.replace("'","''")+"';if([IO.File]::Exists($p)){[IO.File]::ReadAllText($p)}else{[Console]::WriteLine('null')}")
        return json.loads(text)
    def write(self,name,value):
        p=self.box+'/'+name;b=json.dumps(value,separators=(',',':'),ensure_ascii=False).encode()
        if not self.connection:
            temp=Path(p+'.pending');temp.write_bytes(b);assert not Path(p).exists();temp.rename(p);return
        self.ps("$p='"+p.replace("'","''")+"';$b=[Convert]::FromBase64String('"+base64.b64encode(b).decode()+"');$expected=[Convert]::ToBase64String($b);if([IO.File]::Exists($p)){if([Convert]::ToBase64String([IO.File]::ReadAllBytes($p)) -cne $expected){throw 'Changed immutable signal'};exit 0};$t=$p+'.pending';if([IO.File]::Exists($t)){if([Convert]::ToBase64String([IO.File]::ReadAllBytes($t)) -cne $expected){throw 'Changed pending signal'}}else{$f=[IO.File]::Open($t,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None);try{$f.Write($b,0,$b.Length);$f.Flush($true)}finally{$f.Dispose()}};[IO.File]::Move($t,$p)")
    def rpc(self,op,seconds=120,**body):
        self.sequence+=1;assert self.sequence<=96
        frame=dict(run=self.ready['run'],token=self.ready['token'],sequence=self.sequence,op=op,**body)
        self.write(f'request-{self.sequence:03}.json',frame);until=time.perf_counter()+seconds
        while time.perf_counter()<until:
            reply=self.read(f'response-{self.sequence:03}.json')
            if reply is not None:
                assert reply['run']==self.ready['run'] and reply['sequence']==self.sequence and reply['ok'];return reply['value']
            failed=self.read('result.json')
            if failed is not None:raise RuntimeError(('Laptop ended before response',failed))
            time.sleep(.25 if not self.connection else .5)
        raise TimeoutError('Laptop operation '+op)
def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--exe',type=Path,required=True);p.add_argument('--evidence',type=Path,required=True);p.add_argument('--mailbox',required=True);p.add_argument('--connection',type=Path);p.add_argument('--samples',type=int,default=20);p.add_argument('--network',choices=['LAN','different-networks','local-fixture'],required=True)
    a=p.parse_args();assert 2<=a.samples<=30 and (a.connection is not None or a.network=='local-fixture')
    out=a.evidence.resolve();assert '.tmp' in out.parts;out.mkdir(parents=True,exist_ok=False)
    laptop=Laptop(a.mailbox,a.connection);ready=laptop.read('ready.json');assert ready and ready['state']=='ready' and ready['network']==a.network
    laptop.ready=ready;ctx=ready['context'];assert ctx['logon_type']==2 and not ctx['administrator'] and ctx['dpapi_roundtrip'] and ctx['windows_session']>0
    assert laptop.read('activate.json') is None,'Readiness already activated; preserve attempt and use fresh case'
    if a.connection:
        assert ctx['host']==laptop.connection['host'] and ctx['sid']==laptop.connection['sid'] and ready['plan_sha256']==laptop.connection['plan_sha256']
        laptop.ps("$p=[Diagnostics.Process]::GetProcessById("+str(ctx['pid'])+");if($p.HasExited -or $p.StartTime.ToFileTimeUtc() -ne "+str(ctx['started'])+"){throw 'Readiness incarnation changed'}")
    token=ready['token'];start=time.perf_counter();end=start+840;actor=None;actors=[];failure=None;cleanup=[];metrics=[];expected=[]
    dump(out/'B-ready.json',ready)
    observed=subprocess.check_output(['C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe','-NoProfile','-NonInteractive','-Command',"[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);$ProgressPreference='SilentlyContinue';. '"+str(Path(__file__).with_name('test-usable-peer-context.ps1')).replace("'","''")+"';@{host=[Environment]::MachineName;interfaces=(Get-PeerNetworkSnapshot)}|ConvertTo-Json -Depth 7 -Compress"],timeout=20)
    (out/'A-network.json').write_bytes(observed)
    try:
        laptop.write('activate.json',dict(run=ready['run'],token=token,ready_started=ctx['started']))
        actor=Actor(a.exe.resolve(),out/'profile',out,'A',end);actors.append(actor)
        _,invite=actor.until(lambda e:e['type']=='invitation',180)
        b_start=laptop.rpc('start',seconds=200,invitation=invite['value']['invitation']);dump(out/'B-start.json',b_start)
        topology=laptop.read('active/network-at-activation.json');assert topology and topology['host']==ctx['host'];dump(out/'B-network-at-activation.json',topology)
        actor.ready();actor.connected();dump(out/'connection.json',dict(seconds=time.perf_counter()-start,scope=a.network,method='PC active driver through first local live admission; readiness excluded'))
        for n in range(a.samples):
            text=f'KGLAN/{token}/sample-{n}';reply=f'KGLAN-REPLY/{token}/sample-{n}';mark=actor.mark();sent,acked,_=actor.send(text)
            received,_=actor.until(lambda e:e['type']=='message' and e['value']['text']==reply,35,mark)
            metrics.append(dict(n=n,round_trip_ms=(received-sent)*1000,local_send_ack_ms=(acked-sent)*1000));expected.extend([text,reply])
        for n in range(2):
            text=f'KGLAN-B/{token}/{n}';mark=actor.mark();laptop.rpc('send',text=text)
            actor.until(lambda e:e['type']=='message' and e['value']['text']==text,30,mark);expected.append(text)
        b_off=laptop.rpc('stop',seconds=65);assert b_off['empty_owned_job'] and b_off['exit']==0 and not b_off['forced'];dump(out/'B-offline.json',b_off)
        pending=[f'KGLAN/{token}/offline-{n}' for n in range(2)]
        for text in pending:actor.send(text)
        before=actor.history();ids={r['text']:r['event_id'] for r in before if r['text'] in pending};assert len(ids)==2
        actor.close();actor=None
        actor=Actor(a.exe.resolve(),out/'profile',out,'A-restarted',end);actors.append(actor);actor.ready();after=actor.history()
        assert {r['text']:r['event_id'] for r in after if r['text'] in pending}==ids
        dump(out/'A-local-recovery-before-Breturn.json',dict(passed=True,ids=ids,before=before,after=after,B_offline=b_off))
        laptop.rpc('start',seconds=120,invitation=None);actor.connected()
        for n,text in enumerate(pending):
            reply=f'KGLAN-REPLY/{token}/offline-{n}';actor.until(lambda e:e['type']=='message' and e['value']['text']==reply,45);expected.extend([text,reply])
        for n in range(2):
            text=f'KGLAN/{token}/online-{n}';reply=f'KGLAN-REPLY/{token}/online-{n}';mark=actor.mark();actor.send(text);actor.until(lambda e:e['type']=='message' and e['value']['text']==reply,35,mark);expected.extend([text,reply])
        left=actor.history();right=laptop.rpc('history')['rows'];assert left==right and len(left)==len(expected) and len({r['event_id'] for r in left})==len(expected) and {r['text'] for r in left}==set(expected)
        dump(out/'exact-history.json',dict(passed=True,A=left,B=right))
        snapshot=laptop.rpc('snapshot');dump(out/'B-observations.json',snapshot)
        a_messages=[e['value'] for node in actors for _,e in node.events if e['type']=='message']
        assert len(a_messages)==len({r['event_id'] for r in a_messages})==a.samples+6
        assert len(snapshot['messages'])==len({r['event_id'] for r in snapshot['messages']})==a.samples+4
        dump(out/'notifications.json',dict(passed=True,A=a_messages,B=snapshot['messages']))
        routes=[e['value'] for node in actors for _,e in node.events if e['type']=='connection'];dump(out/'A-routes.json',routes)
        assert any(r.get('status',{}).get('live_admitted') for r in routes) and any(r['value'].get('status',{}).get('live_admitted') for r in snapshot['routes'])
        b_final=laptop.rpc('stop',seconds=65);actor.close();actor=None;laptop.rpc('finish')
        until=time.perf_counter()+15;b_result=None
        while time.perf_counter()<until:
            b_result=laptop.read('result.json')
            if b_result is not None:break
            time.sleep(.3)
        assert b_result and b_result['passed'] and b_result['empty_owned_job'] and not b_result['forced'];dump(out/'B-result.json',b_result)
        values=sorted(x['round_trip_ms'] for x in metrics)
        dump(out/'result.json',dict(passed=True,network=a.network,physical_network_claim=a.connection is not None,n=len(metrics),p50_round_trip_ms=values[(len(values)-1)//2],p95_round_trip_ms=values[math.ceil(.95*len(values))-1],max_round_trip_ms=max(values),samples=metrics,method='one PC perf_counter input flush -> B authenticated UI -> B echo -> A authenticated UI; RTT never halved; stdout not compositor',one_way_latency_measured=False,p95_each_leg_bounded_below_500ms_by_RTT=values[math.ceil(.95*len(values))-1]<500,history_rows=len(left),offline_pending_ids=ids,both_ordinary_B_stops=[b_off,b_final],exe_sha256=hashlib.sha256(a.exe.read_bytes()).hexdigest(),personal_profiles_used=False))
    except Exception as error:
        failure=str(error);dump(out/'failure.json',dict(error=failure,samples=metrics));raise
    finally:
        if actor is not None:
            try:actor.close()
            except Exception as error:cleanup.append(dict(side='A',error=str(error)))
        if failure is not None:
            try:laptop.write('cancel.json',dict(run=ready['run'],token=token))
            except Exception as error:cleanup.append(dict(side='B-cancel',error=str(error)))
        dump(out/'cleanup.json',dict(errors=cleanup,primary=failure))
        if cleanup and failure is None:raise RuntimeError('Owned cleanup not confirmed')
if __name__=='__main__':main()
