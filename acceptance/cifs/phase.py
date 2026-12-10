import sys,subprocess,time,datetime
sys.path.insert(0,'.')
from tools import *
names={'0x0de0a6c48d0b7cf36828c46c4d5c4568e30104b9':'v5','0x856428ab8702445ee2eacb81ed6e3c8b02c13c51':'v2','0xa32df58c7c5e24540c42a44755818c69564916e1':'v3','0xcbad4513dd85131c804fc2b0d494b29aa0073ac4':'v1','0xf1a36915d27fd41e2d9d7c0eb40d0da5824dfb5a':'v4'}
STRING_ORDER=['v5','v2','v3','v4','v1']
def evaluate(label,since_iso,from_block,port=18546,skip=0):
    h=head(port)
    seq=[];prev=None
    for n in range(from_block,h+1):
        b=blk(port,n);t=int(b['timestamp'],16)
        seq.append((n,names[b['miner']],(t-prev) if prev else 1));prev=t
    # rotation check after the first v1 block
    idx=[i for i,s in enumerate(seq) if s[1]=='v1']
    rot_ok=True;late=[s for s in seq[skip:] if s[2]>2]
    for i in range(skip,len(seq)-1):
        a=STRING_ORDER.index(seq[i][1]);b2=STRING_ORDER.index(seq[i+1][1])
        if (a+1)%5!=b2: rot_ok=False
    v1n=sum(1 for s in seq[skip:] if s[1]=='v1')
    errs={}
    for c in ['evmc-v1','evmc-v2','evmc-v3','evmc-v4','evmc-v5']:
        out=subprocess.run(['docker','logs','--since',since_iso,c],capture_output=True,text=True)
        txt=out.stdout+out.stderr
        errs[c]=sum(txt.count(p) for p in ['invalid PREPARE message digest','non proposer','justification'])
    print(f'[{label}] blocks {seq[0][0]}..{seq[-1][0]} ({len(seq)}), v1 sealed {v1n} (cycles ~{len(seq[skip:])/5:.1f}), rotation=string order: {rot_ok}, +>2s blocks: {[(n,d,m) for n,m,d in late]}, error-lines since start {errs}')
if __name__=='__main__':
    evaluate(sys.argv[1],sys.argv[2],int(sys.argv[3]),skip=int(sys.argv[4]) if len(sys.argv)>4 else 0)
