import os,sys,glob,re
MB=1048576
R=sys.argv[1:]  # run tag globs, e.g. r1-go-local
rows=[]
for tag in sorted(glob.glob('runs/r*-*-*')+glob.glob('runs/c*-*-*')+glob.glob('runs/j*-*-*')):
    for d in sorted(glob.glob(tag+'/[0-9]*'), key=lambda p:int(re.search(r'/(\d+)',p.split('/')[-1] and '/'+p.split('/')[-1]).group(1))):
        try:
            m={}
            for l in open(d+'/marks'): k,v=l.split(); m[k]=float(v)
            rs=[l.strip().split(',') for l in open(d+'/mem.csv')][1:]
            rs=[(float(r[0]),int(r[1]),int(r[2]),int(r[3]),int(r[4])) for r in rs if len(r)==5 and r[4].isdigit()]
            ts,th=map(float,open(d+'/host_times').read().split())
            ev=dict(zip(*[iter(open(d+'/events').read().split())]*2))
            cl=open(d+'/client').read().strip()
            run=[r for r in rs if r[0]>=m['exec']]
            ini=[r for r in rs if m['init_start']<=r[0]<m['init_end']]
            rows.append((tag.split('/')[-1],os.path.basename(d),'rust' if 'rust' in cl else 'go',round(th-ts,1),round(m['init_end']-m['init_start'],1),
              rs[-1][4]//MB, max(r[2] for r in rs)//MB, max(r[2] for r in ini)//MB if ini else 0, max(r[2] for r in run)//MB, max(r[3] for r in rs)//MB, ev.get('oom_kill')))
        except Exception as e: rows.append((tag,d,'err',str(e)))
print('%-14s %-5s %-5s %8s %7s %9s %9s %9s %9s %9s %5s'%('run','step','bin','ready_s','init_s','peak_MiB','anon_max','anon_init','anon_run','file_max','oom'))
for r in rows: print('%-14s %-5s %-5s %8s %7s %9s %9s %9s %9s %9s %5s'%r if len(r)==11 else r)
