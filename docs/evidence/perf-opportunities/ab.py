#!/usr/bin/env python3
"""ab.py OUT ALG ROUNDS START BIN...: interleaved runs, the order rotated each round; one JSON line per task name and run in OUT/ab.jsonl"""
import json,os,subprocess,sys,glob,shutil,collections,threading,time
out,alg,rounds,start,*bins=sys.argv[1:]; R=os.path.expanduser('~/lpg'); os.makedirs(out,exist_ok=True)
COOL,WAIT=int(os.environ.get('COOL','55')),int(os.environ.get('WAIT','150'))
def temp():
    for h in glob.glob('/sys/class/hwmon/hwmon*'):
        if open(h+'/name').read().strip()=='coretemp': return int(open(h+'/temp1_input').read())//1000
def throttle(): # package events and time, then the events and time of every core; per CPU, cumulative since boot
    d='/sys/devices/system/cpu/cpu%d/thermal_throttle/'; n=range(os.cpu_count())
    r=lambda f:[int(open(d%i+f).read()) for i in n]
    return [max(r('package_throttle_count')),max(r('package_throttle_total_time_ms')),sum(r('core_throttle_count')),sum(r('core_throttle_total_time_ms'))]
def cool():
    t0=time.time()
    while temp()>COOL:
        if time.time()-t0>WAIT: return None
        time.sleep(1)
    return round(time.time()-t0)
sets=os.environ.get('SETS','cpu.affinity=0-6 alloc.count=false').split()
for r in range(int(start),int(start)+int(rounds)):
    k=r%len(bins)
    for b in bins[k:]+bins[:k]:
        res=f'{out}/res'; shutil.rmtree(res,ignore_errors=True); os.makedirs(res); shutil.rmtree(R+'/perf-work',ignore_errors=True); os.makedirs(R+'/perf-work')
        e=dict(os.environ,LPG_BENCH_RESULTS_DIR=res,LPG_BENCH_WORK_DIR=R+'/perf-work',TZDIR=R+'/zoneinfo',LPG_BENCH_SEED='20261223',LPG_DATASETS_DIR=os.environ.get('DS',R+'/datasets'),XDG_RUNTIME_DIR=f'/run/user/{os.getuid()}')
        c=['systemd-run','--user','--slice=lpgwork.slice','--scope','-q','-p','MemoryMax=8G','-p','MemorySwapMax=0','timeout','600',f'{R}/perf-bin/{b}','run',alg]+[x for s in sets for x in('--set',s)]
        w=cool()
        if w is None: print(r,b,'NOT COOL after',WAIT,'s:',temp(),'C; round ended',flush=True); sys.exit(3)
        th0,t0,top,stop=throttle(),temp(),[0],threading.Event()
        def watch():
            while not stop.wait(1): top[0]=max(top[0],temp())
        th=threading.Thread(target=watch); th.start()
        with open(f'{out}/{b}-{r}.log','w') as f: rc=subprocess.run(c,cwd=R+'/perf-algs',env=e,stdout=f,stderr=subprocess.STDOUT).returncode
        stop.set(); th.join(); th1=throttle(); H={'cool_wait_s':w,'start_c':t0,'end_c':temp(),'max_c':top[0],'throttle':[b_-a_ for a_,b_ in zip(th0,th1)],'throttle_abs':th1[0]}
        T=collections.defaultdict(lambda:[0,0,0,0,0,0]); X=collections.defaultdict(lambda:collections.defaultdict(int)); chk=[]
        for p in glob.glob(res+'/*/results.jsonl'):
            for l in open(p):
                d=json.loads(l)
                if d['type']=='task_stat':
                    t=T[d['name']]; t[0]+=1; t[1]+=d['elapsed_ns']; c=(d.get('resources') or {}).get('cpu') or {}
                    t[2]+=c.get('user_us',0); t[3]+=c.get('sys_us',0); t[4]+=d['records']; t[5]+=d['failed']
                    rs=d.get('resources') or {}; x=X[d['name']]; k=(rs.get('storage') or {}).get('kinds') or {}
                    for kind in('data','wal'):
                        for f_ in('read_bytes','write_bytes','sync_data'): x[kind+'.'+f_]+=(k.get(kind) or {}).get(f_,0)
                    for h_ in('instructions','cycles'): x[h_]+=((rs.get('hw') or {}).get(h_) or {}).get('count',0)
                    al=rs.get('alloc') or {}
                    for h_,v in al.items():
                        if isinstance(v,int): x['alloc.'+h_]+=v
                    x['hwm_kib']=max(x['hwm_kib'],(rs.get('memory') or {}).get('hwm_kib',0) or 0)
                    g=((rs.get('metrics') or {}).get('store.size.database') or {}).get('gauge'); x['db_bytes']=max(x['db_bytes'],g or 0)
                elif d['type'] in('read_checks','check','result_check'): chk.append({k:v for k,v in d.items() if k!='type'})
        with open(out+'/ab.jsonl','a') as f:
            f.write(json.dumps({'bin':b,'round':r,'rc':rc,'checks':chk,'tasks':T,'extra':X,'heat':H})+'\n')
        print(r,b,rc,H,flush=True)
shutil.rmtree(R+'/perf-work',ignore_errors=True)
