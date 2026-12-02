import json,sys,time,os
sys.path.insert(0,os.path.dirname(os.path.abspath(__file__)))
from rpc import rpc
V1='0xcbad4513dd85131c804fc2b0d494b29aa0073ac4'
def head(p):
    try: return int(rpc(p,'eth_blockNumber',timeout=3)['result'],16)
    except Exception: return -1
def blk(p,n):
    return rpc(p,'eth_getBlockByNumber',hex(n),False,timeout=10)['result']
def sealed_by_v1(p,a,b):
    return [n for n in range(a,b+1) if (blk(p,n) or {}).get('miner','').lower()==V1]
if __name__=='__main__':
    c=sys.argv[1]
    if c=='head': print(head(int(sys.argv[2])))
    if c=='wait':   # wait <port> <netport> <timeout>: until port head >= netport head - 1
        t0=time.time(); p=int(sys.argv[2]); q=int(sys.argv[3]); to=int(sys.argv[4])
        while time.time()-t0<to:
            h,n=head(p),head(q)
            if h>=0 and n>=0 and h>=n-1: print(f'synced head={h} net={n} after {time.time()-t0:.1f}s'); break
            time.sleep(1)
        else: print(f'NOT synced after {to}s head={head(p)} net={head(q)}')
    if c=='sealed':  # sealed <port> <from> <to>
        s=sealed_by_v1(int(sys.argv[2]),int(sys.argv[3]),int(sys.argv[4])); print(len(s),s[:10])
    if c=='same':    # same <portA> <portB> : hash at min(head)-5 equal?
        a,b=int(sys.argv[2]),int(sys.argv[3]); n=min(head(a),head(b))-3
        print('n',n,'same-hash',blk(a,n)['hash']==blk(b,n)['hash'])
