import re,sys,glob,collections,datetime as dt
ts=lambda s: dt.datetime.strptime(s[:23],'%Y-%m-%d %H:%M:%S,%f')
comp=[];loads=[];ev=[];pend={}
for f in sorted(glob.glob(sys.argv[1]+'/server.log*')):
    for l in open(f,errors='replace'):
        m=re.search(r'Chat completion: model=(\S+), (\d+) tokens in ([\d.]+)s \(([\d.]+) tok/s\), prompt: (\d+), finish_reason=(\w+)',l)
        if m: comp.append((ts(l),m[1],int(m[2]),float(m[3]),float(m[4]),int(m[5]),m[6]));continue
        m=re.search(r'engine_pool.* Loading model: (\S+)',l)
        if m: pend[m[1]]=ts(l);continue
        m=re.search(r'engine_pool.* Loaded model: (\S+) \(actual: ([\d.]+)GB',l)
        if m and m[1] in pend: loads.append((pend[m[1]],m[1],(ts(l)-pend.pop(m[1])).total_seconds(),float(m[2])));continue
        m=re.search(r"Evicting '(\S+)' to fit '(\S+)'.*\(([\d.]+)GB > ([\d.]+)GB\)",l)
        if m: ev.append((ts(l),m[1],m[2],m[3],m[4]))
print('completions',len(comp),'range',comp[0][0],comp[-1][0])
by=collections.defaultdict(list)
for c in comp: by[c[1]].append(c)
for k,v in by.items():
    gen=[c for c in v if c[2]>=30]
    tps=sorted(c[4] for c in gen); d=sorted(c[3] for c in v)
    q=lambda a,p: a[min(len(a)-1,int(len(a)*p))] if a else None
    print(f'{k}: n={len(v)} dur p50={q(d,.5)} p90={q(d,.9)} max={d[-1]} | tok/s(>=30tok) p50={q(tps,.5)} min={tps[0] if tps else None} | >15s: {sum(1 for x in d if x>15)}')
print('\nloads:');
bl=collections.defaultdict(list)
for l in loads: bl[l[1]].append(l[2])
for k,v in bl.items(): print(f'  {k}: n={len(v)} load s min={min(v):.1f} med={sorted(v)[len(v)//2]:.1f} max={max(v):.1f}')
print('\nevictions',len(ev));
pc=collections.Counter((e[1],e[2]) for e in ev)
for k,v in pc.most_common(8): print('  ',v,k[0],'->',k[1])
print('\nslow completions (>15s):')
for c in comp:
    if c[3]>15: print('  ',c[0].strftime('%m-%d %H:%M'),c[1],f'{c[2]}tok {c[3]}s {c[4]}tok/s prompt={c[5]} {c[6]}')
