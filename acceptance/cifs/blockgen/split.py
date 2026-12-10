#!/usr/bin/env python3
# split.py IN K OUT1 OUT2 : copy the first K blocks of an RLP block stream to OUT1 and the rest to OUT2
import sys
inp,K,o1,o2=sys.argv[1],int(sys.argv[2]),sys.argv[3],sys.argv[4]
f=open(inp,'rb'); n=0; off=0
while n<K:
    h=f.read(1); b=h[0]
    if b>=0xf8:
        ll=b-0xf7; l=int.from_bytes(f.read(ll),'big'); hl=1+ll
    elif b>=0xc0: l=b-0xc0; hl=1
    else: raise SystemExit('not a list at %d'%off)
    f.seek(l,1); off+=hl+l; n+=1
print('offset after',n,'blocks:',off)
f.close()
import subprocess,os
subprocess.check_call(['sh','-c','head -c %d "%s" > "%s"; tail -c +%d "%s" > "%s"'%(off,inp,o1,off+1,inp,o2)])
print(os.path.getsize(o1),os.path.getsize(o2))
