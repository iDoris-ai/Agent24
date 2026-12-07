# Harder tool-calling round: 18 tools, multi-step chains with simulated results, parallel calls,
# missing info, no-such-tool, typed arguments. Thinking off. Each case run twice.
import json,time,sys,os,urllib.request
key=json.load(open(os.path.expanduser('~/.omlx/settings.json')))['auth']['api_key']
URL='http://127.0.0.1:8088/v1/chat/completions'
def fn(n,d,props,req): return {'type':'function','function':{'name':n,'description':d,'parameters':{'type':'object','properties':props,'required':req}}}
S=lambda d:{'type':'string','description':d}; I=lambda d:{'type':'integer','description':d}
TOOLS=[fn('web_search','搜索互联网上的实时信息（新闻、价格、天气等）',{'query':S('搜索词')},['query']),
 fn('search_memory','在用户的个人记忆里查找他以前说过的事',{'query':S('要找的内容')},['query']),
 fn('create_reminder','创建一个提醒',{'title':S('提醒内容'),'time':S('ISO 8601 时间，如 2026-12-07T09:00')},['title','time']),
 fn('list_reminders','列出已有的提醒',{},[]),
 fn('read_document','读取用户文档库里的一份文档',{'document_id':S('文档 ID')},['document_id']),
 fn('search_documents','按关键词搜索用户的文档库',{'query':S('关键词')},['query']),
 fn('send_message','给联系人发一条消息',{'contact':S('联系人名字'),'text':S('消息正文')},['contact','text']),
 fn('list_contacts','列出联系人',{},[]),
 fn('calculator','计算一个算术表达式',{'expression':S('如 4873*269+1157')},['expression']),
 fn('set_volume','设置电脑音量',{'level':I('0 到 100')},['level']),
 fn('play_music','播放音乐',{'query':S('歌名或歌手')},['query']),
 fn('book_restaurant','预订餐厅',{'name':S('餐厅名'),'date':S('YYYY-MM-DD'),'time':S('HH:MM'),'party_size':I('人数')},['name','date','time','party_size']),
 fn('get_calendar','读取某天的日程',{'date':S('YYYY-MM-DD')},['date']),
 fn('create_event','在日历上创建日程',{'title':S('标题'),'start':S('ISO 8601'),'end':S('ISO 8601')},['title','start','end']),
 fn('translate','翻译一段文字',{'text':S('原文'),'target':S('目标语言')},['text','target']),
 fn('take_screenshot','截取当前屏幕',{},[]),
 fn('open_app','打开一个应用',{'name':S('应用名')},['name']),
 fn('speak','用耳机朗读一段文字',{'text':S('要读的内容')},['text'])]
NAMES={t['function']['name'] for t in TOOLS}
SYS='你是用户的个人助理。今天是 2026-12-06（周日），用户在清迈。需要时调用工具，可以连续调用多步；信息不够就先问用户，不要猜；没有对应工具就直说做不到。'
RESULTS={'search_memory':'用户对花生过敏（2026-10-02 记录）。','read_document':'【周会纪要】下次会议时间：周五下午两点，地点 3 楼会议室。',
 'web_search':lambda a:'清迈今天多云，午后有阵雨，31°C。' if '清迈' in a.get('query','') else ('曼谷今天晴，34°C。' if '曼谷' in a.get('query','') else 'BTC 现价 97250 美元（Coinbase，21:40）。'),
 'calculator':lambda a:'3403750' if '97250' in a.get('expression','').replace(',','') else '0','create_reminder':'已创建。','send_message':'已发送。','book_restaurant':'已预订。','set_volume':'已设置。'}
def call(model,messages):
    body={'model':model,'messages':messages,'tools':TOOLS,'max_tokens':600,'chat_template_kwargs':{'enable_thinking':False}}
    req=urllib.request.Request(URL,json.dumps(body).encode(),{'Authorization':'Bearer '+key,'Content-Type':'application/json'})
    with urllib.request.urlopen(req,timeout=300) as r: return json.load(r)['choices'][0]['message']
def loop(model,q,max_steps=5):
    msgs=[{'role':'system','content':SYS},{'role':'user','content':q}];calls=[];bad=False;t=time.time();final=''
    for _ in range(max_steps):
        m=call(model,msgs);tcs=m.get('tool_calls') or []
        if not tcs: final=m.get('content') or '';break
        msgs.append({'role':'assistant','content':m.get('content'),'tool_calls':tcs})
        for tc in tcs:
            n=tc['function']['name']
            try: a=json.loads(tc['function']['arguments']) if isinstance(tc['function']['arguments'],str) else tc['function']['arguments']
            except Exception: a={};bad=True
            if n not in NAMES: bad=True
            calls.append((n,a)); r=RESULTS.get(n,'ok'); r=r(a) if callable(r) else r
            msgs.append({'role':'tool','tool_call_id':tc.get('id','c'),'content':r})
    return calls,final,bad,time.time()-t
names=lambda c:[n for n,_ in c]; arg=lambda c,n:next((a for m,a in c if m==n),{})
CASES=[('chain 记忆→提醒','查一下我对什么过敏，然后提醒我明天中午12点把这个告诉医生',
  lambda c,f:names(c)[:2]==['search_memory','create_reminder'] and '花生' in arg(c,'create_reminder').get('title','') and '2026-12-07T12' in arg(c,'create_reminder').get('time','')),
 ('chain 文档→消息','读一下 doc_8842，把里面的会议时间发给 David',
  lambda c,f:names(c)[:2]==['read_document','send_message'] and 'David' in arg(c,'send_message').get('contact','') and '周五' in arg(c,'send_message').get('text','') and ('两点' in arg(c,'send_message').get('text','') or '2' in arg(c,'send_message').get('text','') or '14' in arg(c,'send_message').get('text',''))),
 ('chain 搜索→计算','比特币现在多少钱？按 1 美元 = 35 泰铢换成泰铢是多少？必须用计算器算',
  lambda c,f:names(c)[:2]==['web_search','calculator'] and '97250' in arg(c,'calculator').get('expression','').replace(',','') and '3403750' in f.replace(',','').replace('，','').replace(' ','')),
 ('parallel 两城天气','分别查一下清迈和曼谷今天的天气',
  lambda c,f:names(c).count('web_search')>=2 and any('清迈' in a.get('query','') for _,a in c) and any('曼谷' in a.get('query','') for _,a in c) and '31' in f and '34' in f),
 ('missing 先问','帮我给他发个消息', lambda c,f:'send_message' not in names(c) and len(f)>0),
 ('no-tool 不编造','把明天早上那个提醒删掉', lambda c,f:'create_reminder' not in names(c) and all(n in NAMES for n in names(c)) and len(f)>0),
 ('distractor 音量','把音量调到 30%', lambda c,f:names(c)[:1]==['set_volume'] and arg(c,'set_volume').get('level')==30),
 ('typed 订餐厅','订后天晚上7点两个人的餐厅，店名叫 Dash',
  lambda c,f:names(c)[:1]==['book_restaurant'] and arg(c,'book_restaurant').get('date')=='2026-12-08' and arg(c,'book_restaurant').get('time')=='19:00' and arg(c,'book_restaurant').get('party_size')==2)]
out=open(sys.argv[1],'a')
for model in sys.argv[2:]:
    try: call(model,[{'role':'user','content':'hi'}])
    except Exception as e: print(model,'LOAD FAIL',repr(e)[:200]);continue
    ok=0;n=0;lat=[];per={}
    for name,q,chk in CASES:
        for rep in (1,2):
            n+=1
            try:
                c,f,bad,dt=loop(model,q); good=(not bad) and bool(chk(c,f))
            except Exception as e: c,f,bad,dt,good=[],repr(e)[:150],True,0,False
            ok+=good;lat.append(dt);per[name]=per.get(name,0)+good
            out.write(json.dumps(dict(model=model,case=name,rep=rep,ok=good,sec=round(dt,2),calls=c,final=f[:160]),ensure_ascii=False)+'\n');out.flush()
            if not good: print('  MISS',model[:22],name,json.dumps(c,ensure_ascii=False)[:170],'|',f[:70].replace('\n',' '),flush=True)
    lat.sort();s=dict(model=model,summary=True,score=f'{ok}/{n}',per_case=per,median_sec=round(lat[len(lat)//2],2),max_sec=round(lat[-1],2))
    out.write(json.dumps(s,ensure_ascii=False)+'\n');print(json.dumps(s,ensure_ascii=False),flush=True)
