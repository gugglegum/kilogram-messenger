"""Cold saved-peer public path, stale control ports fenced, no external lookup.

Same-PC multicast fixture, not physical LAN/NAT. Uses existing public actors.
"""
import argparse,hashlib,ipaddress,json,os,runpy,socket,time
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1]
support=runpy.run_path(str(ROOT/'scripts/test-usable-peer-availability.py'))
Actor=support['Actor'];UnavailableRelay=support['UnavailableRelay']
def load(p):return json.loads(p.read_text(encoding='utf-8-sig'))
def save(p,v):p.write_text(json.dumps(v,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
def ports(event):
    result=set()
    for raw in event['value']['addresses']:
        ip,sep,port=raw.rpartition(':');assert sep
        ipaddress.ip_address(ip.strip('[]').split('%')[0]);result.add(int(port))
    assert result;return result
def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--exe',type=Path,required=True);p.add_argument('--evidence',type=Path,required=True);p.add_argument('--baseline',action='store_true');a=p.parse_args()
    out=a.evidence.resolve();out.mkdir(parents=True,exist_ok=False);assert ROOT in out.parents and '.tmp' in out.parts
    exe=a.exe.resolve();start=time.perf_counter();end=start+840;actors=[];fences=[];forced=[];failure=None;facts={};relay=UnavailableRelay()
    os.environ['KILOGRAM_PEER_PERMISSION_SECONDS']='300';os.environ['KILOGRAM_TEST_PEER_NO_EXTERNAL_LOOKUP']='1'
    def node(label,side,**kwargs):
        x=Actor(exe,out/side/'profile',out,label,end,**kwargs);actors.append(x);return x
    def endpoint(x):return x.until(lambda e:e['type']=='control_endpoint' and bool(e['value']['addresses']),15)[1]
    try:
        A=node('A','A',relay=relay.url);_,invite=A.until(lambda e:e['type']=='invitation',60)
        B=node('B','B',join=invite['value']['invitation']);A.ready();B.ready();A.connected();B.connected()
        old={side:endpoint(x) for side,x in [('A',A),('B',B)]};expected=[]
        for side,sender,receiver in [('A',A,B),('B',B,A)]:
            text='discovery-before-'+side;mark=receiver.mark();sender.send(text);receiver.until(lambda e:e['type']=='message' and e['value']['text']==text,30,mark);expected.append(text)
        mark=A.mark();B.close();A.until(lambda e:e['type']=='connection' and not e['value']['status']['live_admitted'],15,mark)
        queued=['discovery-original-pending-0','discovery-original-pending-1']
        for text in queued:A.send(text);expected.append(text)
        before=A.history();pending={r['text']:r['event_id'] for r in before if r['text'] in queued};assert len(pending)==2
        A.close();assert A.process.returncode==B.process.returncode==0 and not A.reader.is_alive() and not B.reader.is_alive()
        closed=time.perf_counter();occupied=ports(old['A'])|ports(old['B'])
        for port in occupied:
            for family,bind in [(socket.AF_INET,('0.0.0.0',port)),(socket.AF_INET6,('::',port))]:
                s=socket.socket(family,socket.SOCK_DGRAM)
                try:
                    s.setsockopt(socket.SOL_SOCKET,socket.SO_EXCLUSIVEADDRUSE,1)
                    if family==socket.AF_INET6:s.setsockopt(socket.IPPROTO_IPV6,socket.IPV6_V6ONLY,1)
                    s.bind(bind);fences.append(s)
                except Exception:s.close();raise
        facts['cold_boundary']=dict(old=old,old_processes=[dict(label=x.label,pid=x.process.pid,exit=x.process.returncode,stdout_EOF=not x.reader.is_alive()) for x in actors],closed_tick=closed,fenced_UDP_ports=sorted(occupied),external_lookup=False,relay_unavailable=relay.url)
        A=node('A-cold','A');A.ready();assert {r['text']:r['event_id'] for r in A.history() if r['text'] in queued}==pending
        B=node('B-cold','B');B.ready();new={side:endpoint(x) for side,x in [('A',A),('B',B)]}
        for side in ['A','B']:
            assert new[side]['value']['endpoint_id']==old[side]['value']['endpoint_id']
            assert not (ports(new[side])&occupied)
        facts['new_endpoints']=new
        if a.baseline:
            until=time.perf_counter()+12
            while time.perf_counter()<until:
                assert A.process.poll() is None and B.process.poll() is None;time.sleep(.1)
            assert all(not e['value']['status']['live_admitted'] for x in [A,B] for _,e in x.events if e['type']=='connection')
            facts['verdict']='OBSERVED_COLD_REOPEN_NO_LIVE_WITH_STALE_ADDRESSES';facts['product_PASS']=False
        else:
            A.connected();B.connected()
            for text in queued:B.until(lambda e:e['type']=='message' and e['value']['text']==text,40)
            for side,sender,receiver in [('A',A,B),('B',B,A)]:
                text='discovery-after-'+side;mark=receiver.mark();sender.send(text);receiver.until(lambda e:e['type']=='message' and e['value']['text']==text,30,mark);expected.append(text)
            left=A.history();right=B.history();assert left==right and len(left)==6 and len({r['event_id'] for r in left})==6
            assert {r['text']:r['event_id'] for r in left if r['text'] in queued}==pending
            notices=[e['value'] for x in actors for _,e in x.events if e['type']=='message']
            assert len(notices)==6 and {r['text'] for r in notices}==set(expected) and len({r['event_id'] for r in notices})==6
            facts['verdict']='PASS_CONTROLLED_COLD_LOCAL_DISCOVERY';save(out/'history.json',dict(A=left,B=right,pending=pending));save(out/'notifications.json',notices)
        facts['relay_TLS_attempts']=relay.accepted;assert relay.accepted>0
        A.close();B.close();save(out/'facts.json',facts)
    except Exception as e:failure=f'{type(e).__name__}: {e}';raise
    finally:
        for x in actors:
            if x.process.poll() is None:
                try:x.close()
                except Exception:forced.append(x.label);x.process.kill();x.process.wait(timeout=5)
        for s in fences:s.close()
        relay.close();save(out/'result.json',dict(passed=failure is None and not forced,baseline=a.baseline,failure=failure,forced=forced,
            elapsed=time.perf_counter()-start,exe_sha256=hashlib.sha256(exe.read_bytes()).hexdigest(),physical_LAN=False,physical_NAT=False))
if __name__=='__main__':main()
