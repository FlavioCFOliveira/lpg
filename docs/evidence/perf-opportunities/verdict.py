"""verdict.py FILE BASE:CAND...: the registered rule. Per task: change of CAND against BASE in wall time, CPU time, cycles and instructions, Welch's t in brackets;
* gain or ! loss where |t|>4 and the change is larger than between identical binaries (b0 and b0x, this file) for that task and measure; '.' otherwise. Rounds with a throttle event give no wall, CPU or cycles."""
import json,sys,os,statistics as st,collections
f,*pairs=sys.argv[1:]; A=[json.loads(l) for l in open(f)]; hot={d['round'] for d in A if any(d['heat']['throttle'])}
V=collections.defaultdict(lambda:collections.defaultdict(list)); M=['wall','cpu','cycles','instructions']
if os.environ.get('METRICS'): M=os.environ['METRICS'].split()
for d in A:
    if d['rc']: continue
    ok=d['round'] not in hot
    for n,t in d['tasks'].items():
        if ok: V[n,'wall'][d['bin']].append(t[1]/1e6); V[n,'cpu'][d['bin']].append((t[2]+t[3])/1e3)
        for k,v in d['extra'].get(n,{}).items():
            if ok or k!='cycles': V[n,k][d['bin']].append(v)
def cmp(a,b):
    if len(a)<2 or len(b)<2 or not st.mean(a): return None
    m,n=st.mean(a),st.mean(b); se=(st.variance(a)/len(a)+st.variance(b)/len(b))**.5
    return 100*(n/m-1),((n-m)/se if se else (0 if n==m else 999*(1 if n>m else -1)))
minw=float(os.environ.get('MIN','5'))
print('rounds with valid times:',len({d['round'] for d in A}-hot),'of',len({d['round'] for d in A}))
for p in pairs:
    b,c=p.split(':'); print(f'\n### {c} against {b}\n'); print('| Task | '+b+', wall ms | '+' | '.join(M)+' |'); print('|---|---|'+'---|'*len(M)); quiet=0
    for n in sorted({n for n,_ in V},key=lambda n:-st.mean(V[n,'wall'][b0] if (b0:='b0') and V[n,'wall'][b0] else [0])):
        w=V[n,'wall'][b]
        if not w or st.mean(w)<minw: continue
        cells=[]; hit=False
        for m in M:
            r=cmp(V[n,m][b],V[n,m][c]); aa=cmp(V[n,m]['b0'],V[n,m]['b0x'])
            if not r: cells.append('n/a'); continue
            s='.'
            if abs(r[1])>4 and abs(r[0])>abs(aa[0] if aa else 0): s='*' if r[0]<0 else '!'; hit=True
            cells.append(f'{r[0]:+.1f} ({r[1]:+.0f}) {s}')
        if hit: print(f'| {n[:44]} | {st.mean(w):.1f} | '+' | '.join(cells)+' |')
        else: quiet+=1
    print(f'\n{quiet} other tasks: no change by the rule.')
