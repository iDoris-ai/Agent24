import json,time,sys,os,urllib.request
key=json.load(open(os.path.expanduser('~/.omlx/settings.json')))['auth']['api_key']
URL='http://127.0.0.1:8088/v1/chat/completions'
P={'型号':'你现在是什么型号？','算术':'请计算 4873 × 269 + 1157，只给出结果。','短文':'用大约200个汉字介绍清迈的雨季。'}
out=open(sys.argv[1],'a')
def run(model,pname,think,label):
    body={'model':model,'messages':[{'role':'user','content':P[pname]}],'stream':True,'max_tokens':2048,
          'stream_options':{'include_usage':True},'chat_template_kwargs':{'enable_thinking':think}}
    req=urllib.request.Request(URL,json.dumps(body).encode(),{'Authorization':'Bearer '+key,'Content-Type':'application/json'})
    t0=time.time();tf=tc=None;content='';reason='';usage=None;err=None
    try:
        with urllib.request.urlopen(req,timeout=600) as r:
            for line in r:
                line=line.decode('utf-8','replace').strip()
                if not line.startswith('data:'):continue
                d=line[5:].strip()
                if d=='[DONE]':break
                j=json.loads(d)
                if j.get('usage'):usage=j['usage']
                for ch in j.get('choices',[]):
                    dl=ch.get('delta',{})
                    rc=dl.get('reasoning_content') or dl.get('reasoning') or ''
                    c=dl.get('content') or ''
                    if (rc or c) and tf is None: tf=time.time()-t0
                    if c and tc is None: tc=time.time()-t0
                    reason+=rc;content+=c
    except Exception as e: err=repr(e)[:200]
    tot=time.time()-t0
    rec=dict(label=label,model=model,prompt=pname,think=think,first_any=tf and round(tf,2),first_content=tc and round(tc,2),total=round(tot,2),
             out_chars=len(content),reason_chars=len(reason),usage=usage,err=err,answer=content[:80].replace('\n',' '))
    out.write(json.dumps(rec,ensure_ascii=False)+'\n');out.flush();print(json.dumps(rec,ensure_ascii=False),flush=True)
A='Qwen3.6-35B-A3B-MLX-6bit';B='Qwen3.6-27B-MLX-6bit'
for M in (B,A):
    run(M,'型号',False,'first')           # cold if the other model had to be evicted
    for i in range(3):
        for p in P: run(M,p,False,f'warm{i+1}')
    for p in P: run(M,p,True,'think')
