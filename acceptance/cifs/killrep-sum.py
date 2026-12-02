import json,sys,statistics as st,collections
rs=[json.loads(l) for l in open(sys.argv[1]+'/results.jsonl')]
g=collections.defaultdict(list)
for r in rs: g[(r['when'],r['frm'],r['to'])].append(r)
def f(v): return ' '.join('%5.1f'%x for x in v) if v else '-'
for k,v in sorted(g.items()):
    print(k,'n=%d'%len(v))
    for m in ['http_up','first_peer','all_peers','first_import','first_seal']:
        xs=[r[m] for r in v if m in r]; print('   %-13s %s | median %s'%(m,f(xs),'%.1f'%st.median(xs) if xs else '-'))
    print('   late blocks (n,gap,miner):',[r['late'] for r in v])
