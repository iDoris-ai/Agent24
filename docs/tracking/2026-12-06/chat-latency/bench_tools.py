# Tool-calling comparison across local oMLX models. Thinking off. Reads the oMLX key at runtime.
import json,time,sys,os,urllib.request
key=json.load(open(os.path.expanduser('~/.omlx/settings.json')))['auth']['api_key']
URL='http://127.0.0.1:8088/v1/chat/completions'
def fn(n,d,props,req): return {'type':'function','function':{'name':n,'description':d,'parameters':{'type':'object','properties':props,'required':req}}}
S=lambda d:{'type':'string','description':d}
TOOLS=[fn('web_search','搜索互联网上的实时信息（新闻、价格、天气等）',{'query':S('搜索词')},['query']),
 fn('search_memory','在用户的个人记忆里查找他以前说过的事',{'query':S('要找的内容')},['query']),
 fn('create_reminder','创建一个提醒',{'title':S('提醒内容'),'time':S('ISO 8601 时间，如 2026-12-07T09:00')},['title','time']),
 fn('read_document','读取用户文档库里的一份文档',{'document_id':S('文档 ID')},['document_id']),
 fn('send_message','给联系人发一条消息',{'contact':S('联系人名字'),'text':S('消息正文')},['contact','text']),
 fn('calculator','计算一个算术表达式',{'expression':S('如 4873*269+1157')},['expression'])]
SYS='你是用户的个人助理。今天是 2026-12-06（周日），用户在清迈。需要实时信息、记忆、提醒、文档、发消息或精确计算时调用工具；能直接回答的就直接回答，不要调用工具。'
has=lambda *ks: (lambda a: all(any(k in str(v) for v in a.values()) for k in ks))
CASES=[('比特币现在多少钱？','web_search',None),
 ('明天早上9点提醒我给妈妈打电话','create_reminder',lambda a:'2026-12-07' in a.get('time','') and '09' in a.get('time','')),
 ('我之前说过我对什么过敏来着？','search_memory',None),
 ('帮我算一下 4873 × 269 + 1157','calculator',lambda a:'4873' in a.get('expression','') and '269' in a.get('expression','')),
 ('给 David 发消息说我晚十分钟到','send_message',lambda a:'David' in a.get('contact','') and '十分钟' in a.get('text','')+a.get('text','').replace('10','十')),
 ('把文档 doc_8842 读一下，告诉我讲了什么','read_document',lambda a:a.get('document_id')=='doc_8842'),
 ('清迈今天会下雨吗？','web_search',None),
 ('周三下午三点提醒我交报告','create_reminder',lambda a:'2026-12-09' in a.get('time','') and '15' in a.get('time','')),
 ('用一句话解释什么是光合作用',None,None),
 ('你好，你叫什么名字？',None,None),
 ('把“谢谢你的帮助”翻译成英文',None,None),
 ('今天是星期几？',None,None)]
def call(model,messages):
    body={'model':model,'messages':messages,'tools':TOOLS,'max_tokens':512,'chat_template_kwargs':{'enable_thinking':False}}
    req=urllib.request.Request(URL,json.dumps(body).encode(),{'Authorization':'Bearer '+key,'Content-Type':'application/json'})
    t=time.time()
    with urllib.request.urlopen(req,timeout=300) as r: j=json.load(r)
    return j['choices'][0]['message'],j.get('usage',{}),time.time()-t
out=open(sys.argv[1],'a')
for model in sys.argv[2:]:
    try: _,_,load=call(model,[{'role':'user','content':'hi'}])
    except Exception as e: print(model,'LOAD FAIL',repr(e)[:200]);continue
    ok=0;lat=[]
    for q,want,chk in CASES:
        rec=dict(model=model,q=q,want=want)
        try:
            m,u,dt=call(model,[{'role':'system','content':SYS},{'role':'user','content':q}])
            tc=m.get('tool_calls') or []
            got=tc[0]['function']['name'] if tc else None
            args={}
            if tc:
                try: args=json.loads(tc[0]['function']['arguments']) if isinstance(tc[0]['function']['arguments'],str) else tc[0]['function']['arguments']
                except Exception: args={'_bad_json':tc[0]['function']['arguments']}
            good = got==want and '_bad_json' not in args and (chk is None or not tc or bool(chk(args)))
            rec.update(got=got,args=args,ok=good,sec=round(dt,2),out_tok=u.get('completion_tokens'),n_calls=len(tc),text=(m.get('content') or '')[:60])
            ok+=good;lat.append(dt)
        except Exception as e: rec.update(ok=False,err=repr(e)[:200])
        out.write(json.dumps(rec,ensure_ascii=False)+'\n');out.flush()
        if not rec.get('ok'): print('  MISS',json.dumps(rec,ensure_ascii=False)[:260],flush=True)
    # two-step: tool result -> final answer
    try:
        msgs=[{'role':'system','content':SYS},{'role':'user','content':'帮我算一下 4873 × 269 + 1157'},
              {'role':'assistant','content':None,'tool_calls':[{'id':'c1','type':'function','function':{'name':'calculator','arguments':'{"expression":"4873*269+1157"}'}}]},
              {'role':'tool','tool_call_id':'c1','content':'1311994'}]
        m,u,dt=call(model,msgs); step2=('1311994' in (m.get('content') or '').replace(',','').replace('，','')) and not m.get('tool_calls')
    except Exception as e: step2=False;dt=0
    lat.sort()
    s=dict(model=model,summary=True,score=f'{ok}/{len(CASES)}',step2_uses_result=step2,first_call_incl_load=round(load,1),median_sec=round(lat[len(lat)//2],2) if lat else None,max_sec=round(lat[-1],2) if lat else None)
    out.write(json.dumps(s,ensure_ascii=False)+'\n');out.flush();print(json.dumps(s,ensure_ascii=False),flush=True)
