#!/usr/bin/env python3
"""chunks.py PORT CONTAINER OUTDIR : eth_getLogs over the whole chain with no address/topic filter in 50,000-block chunks (Go's HTTP server closes a response
that takes longer than 30 s), concatenated; same results.json shape as logq.py."""
import sys,os,json,time,hashlib,subprocess
sys.path.insert(0,os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from rpc import rpc
port,cont,out=int(sys.argv[1]),sys.argv[2],sys.argv[3]
head=int(rpc(port,'eth_blockNumber')['result'],16)
def uptime(): return float(subprocess.run(['docker','exec',cont,'cut','-d',' ','-f1','/proc/uptime'],capture_output=True,text=True).stdout.strip() or 0)
os.makedirs(out+'/results-full',exist_ok=True)
u0=uptime(); t=time.time(); allr=[]; step=int(os.environ.get('STEP','10000')); slow=0
for a in range(0,head+1,step):
    t1=time.time()
    try: r=rpc(port,'eth_getLogs',{'fromBlock':hex(a),'toBlock':hex(min(a+step-1,head))},timeout=600)
    except Exception as e: print('chunk',a,'FAILED after %.1f s: %s'%(time.time()-t1,e),flush=True); raise
    allr+=r['result']; slow=max(slow,time.time()-t1)
    if time.time()-t1>5: print('chunk',a,'%.1f s'%(time.time()-t1),flush=True)
dt=time.time()-t; u1=uptime(); canon=json.dumps(allr,sort_keys=True)
open(out+'/results-full/whole_all_chunked.json','w').write(canon)
res={'whole_all_chunked':dict(seconds=round(dt,2),count=len(allr),sha=hashlib.sha256(canon.encode()).hexdigest()[:16],u0=u0,u1=u1,head=head)}
print('%-30s %7.2f s  %5d logs  %s  (slowest chunk %.1f s)'%('whole_all_chunked',dt,len(allr),res['whole_all_chunked']['sha'],slow))
json.dump(res,open(out+'/results.json','w'))
