#!/usr/bin/env python3
"""killrep.py : SIGKILL v1 (on the CIFS production-option mount) and restart it, repeatedly, per combination
FROM->TO in {rs,go} and per kill moment (own = right after v1's own block, pre = right after v4's block, so v1 proposes next).
Per run: seconds from `docker run` returning to first peer / 4 peers / first block imported after the local head was read / v1's first own block,
late blocks (>2 s gap) from the kill on, web3_clientVersion of the restarted binary, logs saved."""
import sys,os,json,time,subprocess
sys.path.insert(0,os.path.dirname(os.path.abspath(__file__)))
from rpc import rpc
from tools import head,blk
D=os.path.dirname(os.path.abspath(__file__))
V1='0xcbad4513dd85131c804fc2b0d494b29aa0073ac4'; V4='0xf1a36915d27fd41e2d9d7c0eb40d0da5824dfb5a'
GO='quorumengineering/quorum:24.4'
RSBIN=os.environ.get('RSBIN',D+'/bin-rel/geth')
RS=f'--user 0 -v {RSBIN}:/usr/local/bin/geth:ro quorum-rs-evmcifs:80959f3'
VOL=os.environ.get('VOL','evmcifs-a')
OUT=os.environ.get('OUT',D+'/killrep'); os.makedirs(OUT,exist_ok=True)
def sh(c,**k): return subprocess.run(c,shell=True,capture_output=True,text=True,**k)
def start(impl):
    sh(f'cd {D}; ./net.sh start 1 "{GO if impl=="go" else RS}" {VOL}')
def cv():
    try: return rpc(18545,'web3_clientVersion',timeout=2)['result']
    except Exception: return None
def peers():
    try: return len(rpc(18545,'admin_peers',timeout=2)['result'])
    except Exception: return -1
def netblock(n):
    try: return blk(18546,n)
    except Exception: return None
def ensure(impl):
    c=sh('docker inspect evmc-v1 --format "{{.State.Running}} {{.Config.Image}}"').stdout.split()
    img=GO if impl=='go' else 'quorum-rs-evmcifs:80959f3'
    if not(c and c[0]=='true' and c[1]==img):
        sh(f'cd {D}; ./net.sh stop 1; ./net.sh rm 1'); start(impl)
    t=time.time()
    while time.time()-t<200:
        h,n=head(18545),head(18546)
        if h>=0 and n>=0 and h>=n-1 and peers()>=4: break
        time.sleep(1)
    time.sleep(25)   # settle (v1 sealed at least once since start)
def one(frm,to,when,rep):
    ensure(frm)
    last=head(18546)
    while True:
        h=head(18546)
        if h>last:
            m=(blk(18546,h) or {}).get('miner','').lower()
            if (when=='own' and m==V1) or (when=='pre' and m==V4): break
            last=h
        time.sleep(0.05)
    sh('docker kill evmc-v1'); tk=time.time(); hk=h
    sh(f'cd {D}; ./net.sh rm 1'); start(to); ts=time.time()
    r=dict(frm=frm,to=to,when=when,rep=rep,kill_head=hk)
    h0=None;seal=None
    while time.time()-ts<150:
        t=time.time()-ts
        p=peers()
        if p>=1 and 'first_peer' not in r: r['first_peer']=round(t,2)
        if p>=4 and 'all_peers' not in r: r['all_peers']=round(t,2)
        hh=head(18545)
        if hh>=0:
            if h0 is None: h0=hh; r['http_up']=round(t,2); r['head_at_http']=hh; r['net_head_at_http']=head(18546); r['client']=cv()
            elif hh>h0 and 'first_import' not in r: r['first_import']=round(t,2)
        n=head(18546)
        if seal is None and n>hk:
            for b in range(max(hk+1,n-3),n+1):
                bb=netblock(b)
                if bb and bb['miner'].lower()==V1: seal=b; r['first_seal']=round(time.time()-ts,2); r['first_seal_block']=b; break
        if seal is not None and 'all_peers' in r and t>r['first_seal']+3: break
        time.sleep(0.25)
    # late blocks from kill
    n=head(18546); late=[]; prev=None
    for b in range(hk,n+1):
        bb=netblock(b)
        if not bb: continue
        tt=int(bb['timestamp'],16)
        if prev is not None and tt-prev>2: late.append((b,tt-prev,{V1:'v1'}.get(bb['miner'].lower(),bb['miner'][2:6])))
        prev=tt
    r['late']=late
    log=sh('docker logs -t evmc-v1').stdout+sh('docker logs -t evmc-v1').stderr
    open(f'{OUT}/{frm}-{to}-{when}-{rep}.log','w').write(log)
    open(f'{OUT}/results.jsonl','a').write(json.dumps(r)+'\n'); print(json.dumps(r),flush=True)
if __name__=='__main__':
    combos=[c.split('-') for c in (sys.argv[1] if len(sys.argv)>1 else 'rs-rs,rs-go,go-go,go-rs').split(',')]
    reps=int(sys.argv[2]) if len(sys.argv)>2 else 5
    for when in (sys.argv[3].split(',') if len(sys.argv)>3 else ['own','pre']):
        for frm,to in combos:
            for i in range(1,reps+1): one(frm,to,when,i)
