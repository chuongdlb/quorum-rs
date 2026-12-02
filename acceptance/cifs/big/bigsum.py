import sys,re,datetime,os
L=sys.argv[1]
marks={}
for l in open(f'{L}/marks'):
    k,v=l.split(); marks[k]=float(v)
rows=[l.strip().split(',') for l in open(f'{L}/mem.csv')][1:]
rows=[(float(r[0]),int(r[1]),int(r[2]),int(r[3]),int(r[4])) for r in rows if len(r)==5 and r[4].isdigit()]
MB=1048576
def ph(a,b):
    s=[r for r in rows if a<=r[0]<b]
    if not s: return 'n/a'
    return 'cur %.0f anon %.0f file %.0f MiB'%(max(x[1] for x in s)/MB,max(x[2] for x in s)/MB,max(x[3] for x in s)/MB)
t0=marks['init_start']; ti=marks.get('init_end',rows[-1][0]); te=marks.get('exec',rows[-1][0]); tend=rows[-1][0]
print(f"init {ti-t0:.1f}s (max {ph(t0,ti)}); cp steps {te-ti:.1f}s; geth run (max {ph(te,tend+1)})")
print(f"cgroup memory.peak {rows[-1][4]/MB:.0f} MiB; max anon {max(r[2] for r in rows)/MB:.0f} MiB; max file(page cache) {max(r[3] for r in rows)/MB:.0f} MiB; final anon {rows[-1][2]/MB:.0f} MiB")
ev=open(f'{L}/events').read().split() if os.path.exists(f'{L}/events') else []
d=dict(zip(ev[::2],ev[1::2])); print('oom_kill',d.get('oom_kill'),'oom',d.get('oom'),'high',d.get('high'),'max',d.get('max'))
log=[l for l in open(f'{L}/log.txt')]
def ts(l):
    m=re.match(r'(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)',l); 
    return datetime.datetime.fromisoformat(m.group(1)[:26]).timestamp() if m else None
first=ts(log[0])
pats=['Successfully wrote genesis state','Starting peer-to-peer','Initialising Ethereum protocol','Loaded most recent local header','Allocated cache','Opened ancient database','Unclean shutdown','Rewinding','Recover','Regenerat','Persisted trie','Starting mining','Commit new','Started P2P','HTTP server started','HTTP endpoint opened','Block synchronisation started','Imported new chain segment','Imported new block headers','Fast sync','Sync','Etherbase','Mining','sealing']
seen=set()
for l in log:
    for p in pats:
        if p in l and p not in seen:
            seen.add(p); t=ts(l)
            print(f"  +{t-first:6.1f}s {l[l.index(' ')+1:][:150].rstrip()}"); break
