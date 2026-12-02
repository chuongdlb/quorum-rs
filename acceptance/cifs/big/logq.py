#!/usr/bin/env python3
"""logq.py PORT CONTAINER OUTDIR : eth_getLogs battery (timing, result digest) against one node. The results are written to
OUTDIR/results.json ({query: [seconds, count, sha256 of the canonical JSON]}) and OUTDIR/results-full/<query>.json."""
import sys,os,json,time,hashlib,subprocess
sys.path.insert(0,os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from rpc import rpc
port,cont,out=int(sys.argv[1]),sys.argv[2],sys.argv[3]
E1='0xf149e1282c175467a02b109cc206b0af9f4ff3d2'; E2='0x6cb5df98fb2c0c78e1a1476020775b4a83b805ff'
def T(n): return '0x%064x'%n
T0=T(0xbeef)
head=int(rpc(port,'eth_blockNumber')['result'],16)
H=lambda n: hex(n)
Q=[
 ('whole_E1',   {'fromBlock':'0x0','toBlock':'latest','address':E1}),
 ('whole_E2',   {'fromBlock':'0x0','toBlock':'latest','address':E2}),
 ('whole_topic3',{'fromBlock':'0x0','toBlock':'latest','topics':[T0,T(3)]}),
 ('whole_topics_1or5_E1',{'fromBlock':'0x0','toBlock':'latest','address':E1,'topics':[None,[T(1),T(5)]]}),
 ('whole_all',  {'fromBlock':'0x0','toBlock':'latest'}),
 ('narrow_2000001_2000200',{'fromBlock':H(2000001),'toBlock':H(2000200)}),
 ('narrow_E1_2002000_2003000',{'fromBlock':H(2002000),'toBlock':H(2003000),'address':E1}),
 ('cross_E2_2008000_2012500',{'fromBlock':H(2008000),'toBlock':H(2012500),'address':E2}),
 ('cross_topic2_2010000_latest',{'fromBlock':H(2010000),'toBlock':'latest','topics':[T0,T(2)]}),
 ('cross_E1_2020000_latest',{'fromBlock':H(2020000),'toBlock':'latest','address':E1}),
 ('cross_topic5_2012000_2026000',{'fromBlock':H(2012000),'toBlock':H(2026000),'topics':[T0,T(5)]}),
 ('empty_range_1000_5000',{'fromBlock':H(1000),'toBlock':H(5000),'address':E1}),
 ('none_whole_unknown_topic',{'fromBlock':'0x0','toBlock':'latest','topics':[T(0x1234)]}),
]
res={}; os.makedirs(out+'/results-full',exist_ok=True)
def uptime():
    return float(subprocess.run(['docker','exec',cont,'cut','-d',' ','-f1','/proc/uptime'],capture_output=True,text=True).stdout.strip() or 0)
for name,crit in [q for q in Q if q[0] not in os.environ.get('SKIP','').split(',')]:
    u0=uptime(); t=time.time()
    try: r=rpc(port,'eth_getLogs',crit,timeout=900)
    except Exception as e: r={'error':str(e)}
    dt=time.time()-t; u1=uptime()
    body=r.get('result',r)
    canon=json.dumps(body,sort_keys=True)
    open(f'{out}/results-full/{name}.json','w').write(canon)
    n=len(body) if isinstance(body,list) else -1
    res[name]=dict(seconds=round(dt,2),count=n,sha=hashlib.sha256(canon.encode()).hexdigest()[:16],u0=u0,u1=u1,head=head)
    print('%-30s %7.2f s  %5d logs  %s'%(name,dt,n,res[name]['sha']),flush=True)
json.dump(res,open(out+'/results.json','w'),indent=1)
