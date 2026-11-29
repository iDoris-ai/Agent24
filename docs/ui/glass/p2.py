# P2 补齐的页面。由 build.py 用 exec 载入，直接使用 build.py 里的 ic、left、row、item、facts、setrow、SW 等。
# 只画真实代码里有的功能和数据（清单与对照见 PAGES.md）；文字是示例数据。


def crumb(*parts, panel=False):
    """顶栏：从能力中心等处进入时显示面包屑（Breadcrumb.tsx），最后一段是当前页。"""
    segs = ''.join(f'<button data-go="{go}">{t}</button><span aria-hidden="true">›</span>' for t, go in parts[:-1])
    p = f'<button class="tool" data-panel title="显示或隐藏右栏">{ic("panel")}</button>' if panel else ''
    return f'<header class="top"><nav class="crumb">{segs}<b>{parts[-1]}</b></nav><span class="grow"></span><button class="tool" data-theme title="切换主题">{ic("moon")}</button>{p}</header>'


def hd(title, lead='', acts=''):
    return f'<div class="hd"><div><h1>{title}</h1>{f"<p>{lead}</p>" if lead else ""}</div>{f"<div class=btns>{acts}</div>" if acts else ""}</div>'


def sec(title, sub='', acts=''):
    return f'<div class="sec"><div><h2>{title}</h2>{f"<p>{sub}</p>" if sub else ""}</div>{f"<div class=btns>{acts}</div>" if acts else ""}</div>'


def btn(label, kind='', icon='', dis=False):
    i = ic(icon, 14) if icon else ''
    return f'<button class="btn sm {kind}"{" disabled" if dis else ""}>{i}{label}</button>'


def bigbtn(label, kind='', icon=''):
    return f'<button class="btn {kind}">{ic(icon, 15) if icon else ""}{label}</button>'


def tag(t, k=''):
    return f'<em class="tag {k}">{t}</em>'


def lr(title, sub='', acts='', icon='', badges='', cls=''):
    i = ic(icon) if icon else ''
    return f'<div class="lr {cls}">{i}<div class="m"><b>{title}{badges}</b>{sub}</div>{f"<div class=acts>{acts}</div>" if acts else ""}</div>'


def sm(t, wrap=False):
    return f'<small{" class=wrap" if wrap else ""}>{t}</small>'


def chk(on=False):
    return f'<span class="chk{" on" if on else ""}">{ic("check", 11) if on else ""}</span>'


def card(body, cls=''):
    return f'<section class="card {cls}">{body}</section>'


def flat(*rows):
    return f'<section class="card flat">{"".join(rows)}</section>'


def ibtn(icon, label):
    return f'<button class="ibtn" aria-label="{label}" title="{label}">{ic(icon, 15)}</button>'


def page(body, cls='wide'):
    return f'<div class="page {cls}">{body}</div>'


def view(active, header, body, pinned=None):
    return left(active, pinned) + f'<main>{header}{body}</main>'


FULL = ['设计', '知识库', '文档', 'Sin90', '记忆']  # 能力中心页：已固定 5 项，到上限

# ── 能力中心 ──────────────────────────────────────────────────────────────
def cap_row(icon, name, desc, status, stat_k='mute', pin='固定', grants='', iso='', stop=False):
    pin_btn = {'固定': btn('固定', 'ghost pin', 'pin'), '已固定': btn('已固定', 'ghost pin', 'pin'),
               '已达上限': btn('已达上限', 'ghost pin', 'pin', True), '始终显示': btn('始终显示', 'ghost pin', 'pin', True)}[pin]
    sub = sm(desc) + (sm(f'内核能力：{grants}') if grants else '')
    acts = (tag(iso, 'mute') if iso else '') + tag(status, stat_k) + btn('打开') + (btn('停止授权', 'ghost') if stop else '') + pin_btn
    return lr(name, sub, acts, icon)


CAPS = [
    ('办公', '内置在 Agent24 里', [
        cap_row('chat', '助理', '与你的内置 AI 助理对话。', '内置', pin='始终显示'),
        cap_row('doc', '文档', '导入、阅读和处理文档。', '内置', pin='已固定'),
        cap_row('spark', '本地模型', '管理本地 AI 模型与 iDoris。', 'iDoris · 已连接', 'ok', '已达上限'),
        cap_row('mic', '语音', '通过 Agent24 说话和聆听。', '已配对但未连接', 'warn', '已达上限')]),
    ('知识', '独立服务：在这台 Mac 上，或在团队服务器上', [
        cap_row('book', '知识库', '连接独立服务，整理和检索你的知识。', '打开', pin='已固定'),
        cap_row('image', '媒体库', '连接 Immich，整理照片和视频。', '打开', pin='已达上限')]),
    ('创作', '体积大，按需下载', [
        cap_row('grid', '设计', '使用 Open Design 进行设计，需要时再下载。', '已安装', pin='已固定', iso='已隔离'),
        cap_row('video', '创作', '通过按需安装的创作服务制作视频。', '打开', pin='已达上限')]),
    ('领域 OS', 'Sin90 随 Agent24 安装', [
        cap_row('box', 'Sin90', '随 Agent24 安装，用来使用 Sin90 领域 OS。', '打开', pin='已固定', grants='以这个模块的名字发出事件、使用只属于它自己的那一份记忆', iso='已隔离', stop=True),
        cap_row('box', 'Cos72', '使用 Cos72 领域 OS。', '打开', pin='已达上限')]),
    ('工具', '助理和文档可以使用的小操作', [
        cap_row('box', '工具', '管理邮件、翻译、Notion 等工具与集成。', '打开', pin='已达上限')]),
    ('服务', 'Agent24 的后台部分', [
        cap_row('mark', '记忆', '查看和管理助理记住的信息。', '打开', pin='已固定'),
        cap_row('clock', '主动', '助理按时主动做的事；每条日程的结果都在它自己的对话里。', '打开', pin='已达上限'),
        cap_row('mail', '通信', '管理通信服务和联系人。', '运行中', 'ok', '已达上限')]),
]
CAPS_HTML = ''.join(sec(t, s) + flat(*rows) for t, s, rows in CAPS)
CAP_CENTER = view('caps', top('能力中心', '', False), page(
    hd('能力中心', '打开一项能力，或把它固定到侧边栏。')
    + flat(setrow('在侧边栏显示总览', '隐藏后仍可从能力中心进入总览', SW))
    + f'<div class="note-strip info">{ic("pin")}<p>侧边栏固定的能力已达上限。取消固定一项后再固定别的，或在 <button class="btn link" data-go="settings">设置 › 通用</button> 里提高上限。</p></div>'
    + CAPS_HTML + f'<p class="meta" style="text-align:center">技能在本页最下面，见「技能」一页</p>'), FULL)

# ── 能力页外框（领域 OS：安装中 + 内核确认卡；其余状态列在右边） ───────────────
CONSENT = card(f'''<h2>{ic('shield')}Sin90 的内核能力</h2>
<dl class="kv"><dt>签名</dt><dd>签名团队 8Q2X7ABCDE</dd><dt>来源</dt><dd>桌面自带</dd><dt>版本</dt><dd>版本 1.4.0</dd><dt>隔离</dt><dd>已隔离</dd></dl>
<p class="meta" style="margin:10px 0 6px">默认全部勾上，可以勾掉不想给的。系统对话框会逐条列出最终要给的能力，在那里点同意才会写入。</p>
<div class="lr">{chk(True)}<div class="m">以这个模块的名字发出事件</div></div><div class="lr">{chk(True)}<div class="m">让内核替它调用模型</div></div>
<div class="lr">{chk(True)}<div class="m">登记和查看定时任务</div></div><div class="lr">{chk(True)}<div class="m">使用只属于它自己的那一份记忆</div></div>
<div class="lr">{chk(True)}<div class="m">发起审批、查询审批结果</div></div>
<div class="btns"><button class="btn pri">继续</button><button class="btn">以后再说</button></div>''', 'hot')
OTHER_STATES = card('<h2>这一页还会出现的状态</h2>' + ''.join(
    lr(a, sm(b, True)) for a, b in (
        ('正在读取状态…', '刚打开时'), ('已安装 v1.4.0', '有新版本时右上角多一个「更新到 v1.5.0」'),
        ('失败：文件校验失败，请重装可信版本', '错误条，动作是「安装最新版」'),
        ('这个领域 OS 不在安装登记表里，这里不会下载它。', '没有安装按钮（如 Cos72）'),
        ('尚未设置', '占位能力（媒体库、创作）：下一步一句话，例如「先配置 Immich 服务，再连接你的媒体库。」'))))
CAP_PAGE = view('', crumb(('能力中心', 'caps'), 'Sin90'), page(
    hd('Sin90', '随 Agent24 安装，用来使用 Sin90 领域 OS。', btn('安装最新版', '', 'download', True))
    + card(f'<div class="lr">{ic("download")}<div class="m"><b>正在核对下载 {tag("未安装", "mute")}</b>{sm("下载 → 核对 → 解压 → 安装")}</div></div><div class="prog"><i style="width:46%"></i></div>')
    + f'<div class="split">{CONSENT}{OTHER_STATES}</div>'))

# ── 技能（能力中心最下面的区块） ────────────────────────────────────────────
def skill(name, ver, src, deps, cons, ptr, dig, acts, bad=False):
    d = f'<span class="{"bad" if bad else ""}">依赖：{deps}</span>'
    return lr(name, sm(f'{d} · 模式 手动 · 文本一致性检查 {cons} · 评测集相对指针 {ptr} · 内容摘要 <code>{dig}</code>', True), acts, 'spark',
              ' ' + tag(ver, 'mute') + tag(src, 'mute'))


SKILLS = view('caps', top('能力中心', '', False), page(
    hd('能力中心', '打开一项能力，或把它固定到侧边栏。') + f'<p class="meta">……上面是六组能力……</p>'
    + sec('技能', '已安装的技能和它们当前生效的正文、评测。')
    + f'<div class="note-strip info">{ic("checkCircle")}<p>合同要点: 已激活。</p></div>'
    + flat(skill('合同要点', 'v3', '用户', 'documents.get', '3/3', '有变化', 'a1b2c3d4', btn('激活新正文') + btn('激活新评测') + btn('回滚', 'ghost')),
           skill('周报汇总', 'v1', '导入', 'runs.list、memory.search', '—', '无指针', '9f8e7d6c', btn('激活', '', '', True)),
           skill('邮件草稿', 'v2', '导入', 'mail.send（缺失）', '2/3', '无变化', '55aa0e31', btn('激活', '', '', True) + btn('回滚', 'ghost'), True))
    + '<p class="meta">空：「还没有安装技能。」 · 读取失败：错误条「读取技能列表失败。」 · 操作进行中所有按钮禁用</p>'))

# ── 文档：列表 ────────────────────────────────────────────────────────────
def doc_row(on, name, fmt, at, icon='doc'):
    return f'<tr><td>{chk(on)}</td><td><button class="lr" style="padding:0;border:0" data-go="doc-pdf">{ic(icon)}<span class="m"><b>{name}</b></span></button></td><td class="m">{fmt}</td><td class="m">{at}</td><td>{ibtn("trash", "删除")}</td></tr>'


DOC_TABLE = f'''<section class="card" style="padding:4px 18px 8px"><table class="tbl"><thead><tr><th style="width:26px"></th><th>标题</th><th style="width:90px">格式</th><th style="width:150px">导入时间</th><th style="width:40px"></th></tr></thead><tbody>
{doc_row(True, '供应商合同.pdf', 'PDF', '今天 10:12')}{doc_row(True, '供应商合同（旧）.pdf', 'PDF', '11-20 16:40')}{doc_row(False, '采购合同.docx', 'DOCX', '11-26 09:05')}
{doc_row(False, '季度报表.xlsx', 'XLSX', '11-24 14:30')}{doc_row(False, '营业执照扫描.png', 'PNG', '11-18 11:02', 'image')}{doc_row(False, '产品白皮书.pptx', 'PPTX', '11-15 17:48')}</tbody></table>
<div style="text-align:center;padding-top:8px">{btn('加载更多', 'ghost')}</div></section>'''
DOCS_BODY = (hd('文档', '本地单用户：文档只保存在这台电脑上。', bigbtn('导入文件', 'pri', 'upload'))
             + flat(setrow('允许 Agent 使用文档', 'Agent 可使用文档（到 12-06 18:00）', SW))
             + card(f'<div class="lr">{ic("upload")}<div class="m"><b>年度审计报告.pdf {tag("导入中", "run")}</b>{sm("上传 64%")}</div><div class="acts">{btn("取消", "ghost")}</div></div><div class="prog"><i style="width:64%"></i></div>')
             + f'<div class="sec"><div><h2>全部文档</h2><p>PDF、图片、Word、Excel、PPT</p></div><div class="btns"><span class="meta" style="align-self:center">已选 2 份</span>{btn("合并所选（2 份）")}{btn("对比所选的两份")}</div></div>'
             + DOC_TABLE
             + f'<details class="card fold" open><summary class="sec" style="margin:0;list-style:none"><div><h2>最近删除 <span class="meta">7 天内可恢复</span></h2></div>{ic("down")}</summary>'
             + lr('旧版报价单.pdf', sm('删除于 11-27 15:20，可恢复到 12-04 15:20'), btn('恢复'), 'doc') + '</details>')
DOCS = view('docs', top('文档', '', False), page(DOCS_BODY))
DOCS_DEL = view('docs', top('文档', '', False), page(DOCS_BODY)) + f'''<div class="dlg-wrap"><div class="dlg" role="dialog"><header><h2>删除《采购合同.docx》？</h2>{ibtn("close", "关闭")}</header>
<div class="body">7 天内可以在下方「最近删除」里恢复。</div><footer><button class="btn">取消</button><button class="btn danger">删除</button></footer></div></div>'''

# ── 文档：详情（PDF） ─────────────────────────────────────────────────────
PAPER = '<div class="paper"><i class="h"></i>' + ''.join(f'<i style="width:{w}%"></i>' for w in (96, 92, 98, 60, 0, 94, 97, 88, 99, 72, 0, 95, 90, 66)) + '</div>'
CHECK = card(f'''<h2>总结并检查</h2><p class="meta">按合同要素清单检查 · 文档较长，只检查了前面一部分</p>
<h6 style="padding-left:0">当事人</h6>{lr('甲方：示例供应链有限公司', '', btn('第 1 页', 'ghost'))}
<h6 style="padding-left:0">期限</h6>{lr('2026-01-01 至 2027-12-31', '', btn('第 2 页', 'ghost'))}
<h6 style="padding-left:0">可能矛盾</h6>{lr('付款期限前后不一致（30 日 / 45 日）', '', btn('第 3 页', 'ghost'))}
<h6 style="padding-left:0">未找到</h6><p class="meta">违约金上限</p>''')
P2W = card(f'<h2>PDF 转 Word</h2><p class="meta" style="margin-top:4px">已转换为 Word，新文档也在文档列表里。</p><div class="btns">{btn("保存到下载", "", "download")}</div>')
DOC_PDF = view('docs', crumb(('文档', 'docs'), '供应商合同.pdf'), page(
    hd('供应商合同.pdf', 'PDF · 1.2 MB · 第 1 版 · 导入于 今天 10:12',
       bigbtn('在对话里问', 'pri', 'chat') + bigbtn('总结并检查') + f'<span class="pop"><button class="btn" aria-haspopup="menu" aria-expanded="true">更多{ic("down", 13)}</button><span class="menu" role="menu"><button>抽取字段…</button><button>拆分…</button><button>翻译成英文</button><button>翻译成中文</button></span></span>')
    + f'''<div class="split"><div style="display:flex;flex-direction:column;gap:12px;min-width:0"><div class="pager">{btn("上一页", "ghost")}<span>原页面 · 第 3 页</span>{btn("下一页", "ghost")}</div>{PAPER}
<div class="para"><p class="pg">第 3 页</p><p>第七条 付款方式：甲方应于收到发票后 <mark>30 日内</mark>支付货款……</p><p>第八条 付款期限：如遇节假日顺延，最迟不超过 45 日……</p>
<div style="text-align:center;margin-top:10px">{btn("加载更多正文", "ghost")}</div></div></div>
<div style="display:flex;flex-direction:column;gap:12px">{CHECK}{P2W}</div></div>'''))

# ── 文档：详情（Word：工具、版本、对比） ─────────────────────────────────
def ver(on, n, cur, at, kind):
    acts = btn('打开', 'ghost') + ('' if cur else btn('恢复这个版本', 'ghost'))
    return f'<div class="lr" style="align-items:flex-start">{chk(on)}<div class="m"><b>第 {n} 版 {tag("当前") if cur else ""}</b>{sm(at + " · " + kind)}<div class="btns" style="margin-top:6px">{acts}</div></div></div>'


VERS = card('<h2>版本</h2>' + ver(True, 3, True, '今天 10:30', '保存的改动') + ver(True, 2, False, '11-27 16:02', '保存的改动') + ver(False, 1, False, '11-26 09:05', '原件')
            + f'<div class="btns">{btn("对比选中的两版")}</div>')
TOOLS = card(f'''<div class="tabs"><button>填写模板…</button><button class="on">改写段落…</button></div>
<div class="fl" style="margin-top:12px"><label>段落</label><div class="inp val">4. 甲方：示例贸易有限公司，住所地浦东新区示例路 18 号…{ic("down", 13)}</div></div>
<div class="inp area val" style="margin-top:10px">甲方：示例供应链有限公司，住所地闵行区示例大道 266 号，法定代表人李四。</div>
<div class="lr" style="border:0">{chk(True)}<div class="m">以修订方式写入（可在 Word/WPS 里接受或拒绝）</div></div>
<div class="btns" style="margin-top:4px">{btn("生成修订版")}</div>''')
DIFF = card(f'''<div class="sec" style="margin:0 0 6px"><div><h2>第 2 版 与 第 3 版 的对比</h2><p>共 3 处改动：删 0 处、加 1 处、改 2 处、无法对齐 0 处 · 只比较文字</p></div><div class="btns">{btn("关闭对比", "ghost")}</div></div>
<div class="diff"><div>甲方：示例<del>贸易</del><ins>供应链</ins>有限公司<small>原文：第 4 段 · 新版：第 4 段</small></div>
<div>住所地<del>浦东新区示例路 18 号</del><ins>闵行区示例大道 266 号</ins><small>原文：第 5 段 · 新版：第 5 段</small></div>
<div><ins>本合同一式两份，双方各执一份。</ins><small>新版：第 12 段</small></div></div>''')
DOC_DOCX = view('docs', crumb(('文档', 'docs'), '采购合同.docx'), page(
    hd('采购合同.docx', 'DOCX · 86 KB · 第 3 版 · 导入于 11-26 09:05', bigbtn('总结并检查') + bigbtn('抽取字段…') + bigbtn('关闭', 'ghost'))
    + f'<div class="note-strip info">{ic("info")}<p>Word 文档：先转换为 PDF 才能预览和提问。</p>{btn("转换为 PDF")}</div>'
    + f'<div class="split"><div style="display:flex;flex-direction:column;gap:12px;min-width:0">{TOOLS}{DIFF}</div>{VERS}</div>'))

# ── Sin90 ────────────────────────────────────────────────────────────────
def s_head(on):
    seg = '<div class="seg" role="tablist">' + ''.join(
        f'<button class="{"on" if k == on else ""}" data-go="{g}">{k}</button>' for k, g in (('方向', 'sin90-dir'), ('节奏', 'sin90-rhy'), ('今天', 'sin90'))) + '</div>'
    rv = f'<button class="btn sm{" on" if on == "复盘" else ""}" data-go="sin90-rev">{ic("refresh", 14)}复盘</button>'
    return hd('Sin90 · 人生系统', '', seg + rv + btn('数据', '', 'box'))


def q(cls, name, sub, rows):
    return card(f'<h3><i class="qd {cls}"></i>{name}<small>{sub}</small></h3>' + ''.join(
        lr(t, '', tag(s, 'mute') + ibtn('more', '更多'), cls='') .replace('<div class="lr ">', f'<div class="lr"><span class="ring"></span>', 1) for t, s in rows))


QUAD = f'''<div class="quad">{q('q1', '重要 · 紧急', '立即处理', [('回复供应商合同修改意见', '你已归类'), ('提交季度报税材料', '系统判断')])}
{q('q2', '重要 · 不紧急', '留出整块时间', [('写完产品白皮书第三章', '你已归类'), ('体检预约', '系统判断')])}
{q('q3', '不重要 · 紧急', '快速处理或委派', [('确认会议室', '系统判断')])}
{q('q4', '不重要 · 不紧急', '暂时放下', [('整理旧照片', '你已归类')])}</div>'''
SIN_TODAY = view('', crumb(('能力中心', 'caps'), 'Sin90'), page(
    s_head('今天')
    + f'''<div class="cols2">{card(f'<h2>随手记</h2><div style="display:flex;gap:8px;margin-top:8px"><div class="inp grow">想到什么先记下…</div>{btn("记下", "", "", True)}</div>')}
{card(f'<h2>下一段专注</h2><div class="lr" style="border:0;padding:8px 0 0"><div class="m"><b>写完产品白皮书第三章</b>{sm("工作 · 50 分钟 · 本周队列第 2 块")}</div><div class="acts"><button class="btn sm pri">开始专注</button></div></div>')}</div>'''
    + sec('优先级四象限') + f'<div class="stat"><span><b>6</b>四个象限</span><span><b>2</b>未评估</span><span><b>5</b>本周已完成</span></div>' + QUAD
    + f'''<div class="cols2">{card('<h2>未评估</h2>' + lr('续签域名', '', f'<span class="sel" style="height:26px;font-size:12px">请选择{ic("down", 12)}</span>') + lr('给老师回邮件', '', f'<span class="sel" style="height:26px;font-size:12px">请选择{ic("down", 12)}</span>'))}
{card('<h2>已完成 · 本周</h2>' + lr('交付合同审阅', sm('今天 09:40'), '', 'checkCircle') + lr('跑步 5 公里', sm('昨天 07:10'), '', 'checkCircle'))}</div>'''
    + sec('今日概览') + f'''<div class="cols2">{card('<h2>今天先做这三件</h2>' + ''.join(f'<div class="lr"><span class="ring"></span><div class="m"><b>{a}</b>{sm(b)}</div></div>' for a, b in (('回复供应商合同修改意见', '工作'), ('写完产品白皮书第三章', '工作'), ('给老师回邮件', '其他方向'))))}
{card('<h2>本周节奏</h2>' + f'<p class="meta">本周 48 · 进行中</p><p style="margin-top:6px">计划 600 分钟 · 实际 410 · 相差 190</p><h2 style="margin-top:12px">方向</h2>' + lr('工作：产品上线', '') + lr('健康：规律运动', ''))}</div>'''
    + f'<button class="card fold">{ic("doc")}<span><b>全部任务 · 23</b><small>全部状态 · 创建日期 近 30 天</small></span><span class="grow"></span>{ic("down")}</button>'))

DIR_CARD = lambda area, now, want, dirs: card(f'<h2>{area}</h2><dl class="kv" style="margin:6px 0 4px"><dt>现在的状态</dt><dd>{now}</dd><dt>想要的状态</dt><dd>{want}</dd></dl>' + ''.join(
    f'<div class="lr"><div class="m"><b>{t} {tag(w, "mute")}</b>{sm("三年目标：" + g)}<div class="bars">' + ''.join(f'<div>{y}<div class="prog"><i style="width:{p}%"></i></div></div>' for y, p in zip(('今年', '明年', '后年'), ps)) + f'</div></div><div class="acts">{btn("编辑计划", "ghost")}</div></div>' for t, w, g, ps in dirs))
DATA = card(f'''<div class="sec" style="margin:0 0 6px"><div><h2>数据</h2><p>5 个系统 · 8 个方向 · 21 条计划 · 64 个任务 · 个人数据</p></div><div class="btns">{btn("关闭", "ghost")}</div></div>
<div class="btns" style="margin-top:4px">{btn("导出备份", "", "download")}{btn("从文件恢复", "", "upload")}<span class="sel" style="height:26px;font-size:12px">示范语言：中文{ic("down", 12)}</span>{btn("加载示范数据")}{btn("清空成空白", "danger")}</div>
<h6 style="padding-left:0">自动备份</h6>{lr("sin90-2026-11-29.db", sm("今天 03:00 · 2.4 MB"), btn("恢复到这个时间点", "ghost"))}{lr("sin90-2026-11-28.db", sm("昨天 03:00 · 2.3 MB"), btn("恢复到这个时间点", "ghost"))}
<p class="meta" style="margin-top:6px">每个操作都先弹确认卡（确认 / 取消）。</p>''')
SIN_DIR = view('', crumb(('能力中心', 'caps'), 'Sin90'), page(
    s_head('方向') + DATA + sec('人生系统', '工作、学习、健康、关系、财富')
    + f'''<div class="cols2">{DIR_CARD('工作', '项目多线并行，节奏被打断', '每周两块整块时间做产品', [('产品上线', '窗口 2026', '完成 1.0 并有 100 个付费用户', (60, 10, 0))])}
{DIR_CARD('健康', '久坐，运动不规律', '每周三次运动', [('规律运动', '窗口 2026', '跑完一次半马', (35, 0, 0))])}</div>'''))

def rcol(name, rows):
    return card(f'<h2>{name}</h2>' + ''.join(lr(a, sm(b, True)) for a, b in rows))


SIN_RHY = view('', crumb(('能力中心', 'caps'), 'Sin90'), page(
    s_head('节奏') + f'''<div class="cols2">{rcol('年度', [('工作 · 产品上线', '100 次 · 正常'), ('健康 · 规律运动', '150 次 · 落后')])}{rcol('半年', [('工作 · 1.0 发布', '不计数字 · 正常')])}
{rcol('季度', [('健康 · 跑量', '1800 分钟 · 有风险 · 已连续 3 周未达标')])}{rcol('月份', [('工作 · 白皮书', '4 次 · 正常')])}</div>'''
    + card(f'''<div class="sec" style="margin:0 0 6px"><div><h2>本周</h2><p>本周 48 · 进行中 · 计划 600 分钟 · 实际 410 · 相差 190</p></div><div class="btns">{btn("结束本周")}</div></div>
{lr("写完产品白皮书第三章", sm("工作 · 50 分钟"), btn("开始专注") + btn("完成", "ghost") + btn("跳过", "ghost"))}{lr("晨跑", sm("健康 · 30 分钟 · 例行"), btn("暂停", "ghost"))}
<div class="form" style="margin-top:10px"><div class="fl"><label>分钟</label><div class="inp val">50</div></div><div class="fl"><label>归到方向</label><div class="inp val">工作 · 产品上线</div></div><div>{btn("加一块")}</div></div>''')))

SIN_REV = view('', crumb(('能力中心', 'caps'), 'Sin90'), page(
    s_head('复盘') + f'''<div class="cols2"><div style="display:flex;flex-direction:column;gap:12px">{card('<h2>本周完成素材</h2>' + lr('交付合同审阅', sm('工作 · 今天')) + lr('跑步 5 公里', sm('健康 · 昨天')) + '<div class="fl" style="margin-top:8px"><label>完成备注</label><div class="inp">尚无备注，不推断成效。</div></div><div class="btns">' + btn('保存备注') + '</div>')}
{card(f'<div class="sec" style="margin:0 0 6px"><div><h2>最近的复盘</h2></div><div class="btns">{btn("开始本周复盘", "", "", True)}</div></div>' + lr('每周复盘 ' + tag('草稿', 'mute'), sm('第 48 周 · 本周节奏偏松，运动落后。', True), btn('生成复盘建议')) + lr('建议：把晨跑挪到午休 ' + tag('待处理', 'warn'), sm('来源：规则 · 影响：本周', True), btn('采纳') + btn('拒绝', 'ghost')))}</div>
<div style="display:flex;flex-direction:column;gap:12px">{card(f'<h2>自动复盘</h2><div class="lr" style="border:0">{chk(True)}<div class="m">每周自动生成复盘草稿</div></div><div class="form"><div class="fl"><label>频率</label><div class="inp val">每周</div></div><div class="fl"><label>星期</label><div class="inp val">周日</div></div><div class="fl"><label>几点</label><div class="inp val">20:00</div></div></div><div class="btns">{btn("保存")}</div>')}
{card('<h2>复盘会影响到哪里</h2><div class="btns" style="margin-top:6px">' + tag('今天', 'mute') + tag('本周', 'mute') + tag('节奏', 'mute') + '</div>')}</div></div>'''))

# ── 通信 ─────────────────────────────────────────────────────────────────
def thr(av, name, msg, t, on=False, grp=False):
    return f'<div class="thr{" on" if on else ""}"><span class="av">{av}</span><div class="m"><b>{name}{tag("群", "mute") if grp else ""}</b><small>{msg}</small></div><time>{t}</time></div>'


COMM = view('', crumb(('能力中心', 'caps'), '通信'), f'''<div class="comm"><aside><div style="display:flex;gap:8px;align-items:center;padding:2px 4px 8px"><b style="flex:1">消息</b>{ibtn("plus", "添加联系人 / 新建群")}</div>
<div class="search" style="margin:0 2px 8px">{ic('search', 14)}<span>搜索联系人或消息</span></div>
<div style="flex:1;overflow:auto">{thr('林', '林晓', '合同我看过了，周一签。', '10:24', True)}{thr('项', '项目组', '待加入', '昨天', grp=True)}{thr('张', '张工', '收到，谢谢', '11-26')}</div>
<div class="thr" style="border-top:1px solid var(--border);border-radius:0;padding-top:10px"><i class="dot ok"></i><div class="m"><b>我的地址</b><small>npub1q8…7x4k · 已连接</small></div>{ibtn("copy", "复制")}</div></aside>
<div class="conv"><header class="top"><span class="av">林</span><div style="flex:1"><b>林晓</b><small style="display:block">端到端加密</small></div>{ibtn("refresh", "刷新")}{ibtn("more", "改名 / 删除联系人")}{btn("设置", "", "sliders")}</header>
<div class="chat" style="gap:10px"><span class="day">今天</span><div class="bub">合同的甲方信息改好了吗？<small>10:20</small></div><div class="bub mine">改好了，3 处，已经存成第 2 版。<small>10:22</small></div><div class="bub">合同我看过了，周一签。<small>10:24</small></div>
<div class="bub mine">好的<small>发送失败 · <button class="btn link">重试</button> · <button class="btn link">删除</button></small></div></div>
<div class="composer"><div class="box glass-in"><span>发消息…（Enter 发送）</span><div class="bar"><span class="grow"></span><button class="send">{ic("send")}</button></div></div></div></div></div>''')

COMM_SET = view('', crumb(('能力中心', 'caps'), ('通信', 'comm'), '设置'), page(
    hd('通信设置', '', btn('返回对话', 'ghost', 'back'))
    + card(f'''<h2>设置向导</h2><ol class="steps" style="padding:6px 0 0"><li class="done">下载 Hyphae</li><li class="done">创建身份</li><li class="now">连接 relay</li></ol>
<div class="form" style="margin-top:8px"><div class="fl" style="grid-column:span 2"><label>Relay 服务器</label><div class="inp val">Hyphae (AAStar) · wss://relay.aastar.io{ic("down", 13)}</div></div><div><button class="btn pri">连接 relay</button></div></div>''')
    + f'''<div class="cols2">{card('<h2>身份</h2>' + lr('David ' + tag('默认', 'mute'), sm('npub1q8…7x4k · Keystore 已加密'), ibtn('copy', '复制') + ibtn('more', '导出私钥备份 / 从备份恢复')))}
{card('<h2>联系人</h2>' + lr('林晓', sm('npub1z3…k2m0 · 同事')) + lr('张工', sm('npub1a9…p0q1')) + f'<div class="form" style="margin-top:8px"><div class="fl"><label>昵称</label><div class="inp"></div></div><div class="fl"><label>npub 地址</label><div class="inp">npub1…</div></div><div>{btn("添加联系人")}</div></div>')}
{card(f'<h2>Relay</h2><p class="meta">来源：默认 · 已发布到 2 个 relay。</p><div class="inp area val" style="margin-top:8px">wss://relay.aastar.io<br>wss://relay2.aastar.io</div><div class="btns">{btn("保存 Relay")}{btn("探测 Relay", "ghost")}<button class="btn link" style="margin-left:auto">自建 relay（部署指南）</button></div>')}
{card(f'<h2>Hyphae 服务 {tag("数据已刷新", "mute")}</h2>' + facts(('进程', '<i class="dot ok"></i>运行中'), ('配置代次 · 连续失败', '4 · 0'), ('Relay 探测', '成功 · 10:20'), ('补收', '完成')) + f'<div class="btns">{btn("停止服务")}</div>')}</div>'''))

# ── 工具类：主动、记忆、语音、模型、工具（模块管理） ─────────────────────────
SCHED = view('', crumb(('能力中心', 'caps'), '主动'), page(
    hd('主动', '挂钟定时工作流 · cron / 每隔 / 一次性')
    + card(f'''<h2>新建调度</h2><div class="form" style="margin-top:8px"><div class="fl"><label>名称</label><div class="inp">名称，如「每日晨报」</div></div><div class="fl" style="grid-column:span 2"><label>prompt</label><div class="inp">prompt，如「抓取 RSS 并生成摘要」</div></div></div>
<div class="form" style="margin-top:10px"><div class="fl"><label>类型</label><div class="seg"><button class="on">cron</button><button>每隔</button><button>一次性</button></div></div><div class="fl"><label>cron 表达式</label><div class="inp val" style="font-family:ui-monospace,Menlo,monospace">0 8 * * *</div></div><div class="fl"><label>时区</label><div class="inp val">Asia/Shanghai</div></div></div>
<div class="sec"><div><p>下次触发：2026-11-30 08:00:00（近似 · 服务端按所选时区精确计算）</p></div><div class="btns"><button class="btn pri">创建</button></div></div>''')
    + sec('进行中')
    + flat(lr('每日晨报', sm('cron 0 8 * * * @Asia/Shanghai · 下次 明天 08:00 · 上次 今天 08:00'), btn('打开它的对话') + btn('立即运行', 'ghost') + btn('禁用', 'ghost') + ibtn('trash', '删除'), 'clock'),
           lr('周报汇总', sm('每 604800s · 来自模块 sin90 · 由模块 sin90 处理'), btn('立即运行', 'ghost') + btn('禁用', 'ghost') + ibtn('trash', '删除'), 'clock', ' ' + tag('连续失败 2', 'warn')),
           lr('<span style="opacity:.55">月度账单提醒</span>', sm('一次性 2026-12-01 09:00 · （无后续触发）'), btn('启用', 'ghost') + ibtn('trash', '删除'), 'clock', ' ' + tag('已被你暂停', 'mute')))
    + f'<button class="card fold">{ic("checkCircle")}<span><b>已完成 3 条</b><small>展开 · 清理已完成（运行记录会保留）</small></span><span class="grow"></span>{ic("down")}</button>'))

MEMORY = view('mem', crumb(('能力中心', 'caps'), '记忆'), page(
    hd('记忆', 'Agent24 记得的事 · 查看、搜索、撤回')
    + flat(setrow('暂停记忆', '暂停后不再写入新的记忆，也不会在新会话中被想起；已有的记忆保留', '<button class="sw" role="switch" aria-checked="false" aria-label="暂停记忆"><i></i></button>'))
    + f'<div class="search" style="margin:0;border-radius:99px">{ic("search", 14)}<span>搜索记忆…</span></div>'
    + flat(lr('我公司的正式名称是「示例供应链有限公司」，法定代表人李四。', sm('来自会话 供应商合同改动 · 记录于 2026-11-29 10:24'), btn('撤回', 'ghost')),
           '<div class="lr"><div class="m"><b>周报每周五下午发给项目组。</b>' + sm('来自会话 汇总本周进展 · 记录于 2026-11-22 17:02') + f'<div class="note-strip" style="margin-top:8px">{ic("info")}<p>撤回后不会再在新会话中被想起；原始对话仍保留在本机</p>{btn("确认撤回", "danger")}{btn("取消", "ghost")}</div></div></div>',
           lr('喜欢简短的回答，先给结论。', sm('来源未知 · 记录于 2026-11-10 09:15'), btn('撤回', 'ghost')))))

def ev(k, t, kind='mute'):
    return lr(t, '', '', '', '', 'ev').replace('<div class="m">', f'<div class="m" style="display:flex;gap:10px;align-items:center">{tag(k, kind)}', 1)


VOICE = view('', crumb(('能力中心', 'caps'), '语音'), page(
    hd('语音（AgentEar）', '实时展示 · 最近 200 条 · 关闭应用即丢，不落盘', btn('停用') + btn('解除配对', 'danger'))
    + card(f'<div class="lr" style="border:0;padding:0"><i class="dot ok"></i><div class="m"><b>附着状态：已连接</b>{sm("generation 3 · 配对时间 11-28 21:10")}</div><span class="meta">本地 12 次 · 远端 3 次</span></div>')
    + card(f'''<h2>让它说一句</h2><div style="display:flex;gap:8px;margin-top:8px;flex-wrap:wrap"><span class="sel">中文{ic("down", 13)}</span><div class="inp grow val" style="min-width:200px">明天上午十点开会</div><button class="btn pri">让它说</button>{btn("停止播放", "ghost", "stop")}</div>
<p class="meta" style="margin-top:8px">最近命令：<code>agentear say --lang zh</code></p>''')
    + f'''<div class="split"><div style="min-width:0">{sec('事件流')}{flat(ev('转写 · zh', '明天上午十点开会'), ev('轮次', '播报中 · 说完到听到 1.2 秒'), ev('播报', '播放完成'), ev('错误 · mic_busy', '麦克风被其他应用占用', 'bad'), ev('指令', '已在 AgentEar 本地执行'))}</div>
<div>{sec('最近模型调用')}{flat(lr('Qwen3-8B-4bit', sm('本地 · 420 ms')), lr('whisper-large-v3', sm('本地 · 860 ms')), lr('未知模型', sm('远端 · 1300 ms · 失败')))}</div></div>'''))

MODELS = view('', crumb(('能力中心', 'caps'), '本地模型'), page(
    hd('模型管理', '64 GB 统一内存 · oMLX 管理主力 LLM · Ollama 备选')
    + card(f'''<div class="sec" style="margin:0 0 8px"><div><h2>本地模型（iDoris） {tag("运行中", "ok")}</h2><p>版本：0.7.125 · 数据端口：8000 · Admin 端口：8001</p></div><div class="btns">{btn("连接")}{btn("刷新", "ghost", "refresh")}</div></div>
<h6 style="padding-left:0">引擎</h6>{lr("omlx", "", tag("就绪", "ok"))}{lr("whisper", sm("模型还在下载"), tag("启动中", "warn"))}''')
    + sec('oMLX 运行状态') + flat(lr('<code>Qwen3-8B-4bit</code>', '', tag('已加载', 'ok'), '', '').replace('<div class="m">', '<i class="dot ok"></i><div class="m">'),
                                 lr('<code>bge-m3</code>', '', tag('未加载', 'mute')).replace('<div class="m">', '<i class="dot"></i><div class="m">'))
    + sec('推荐模型目录（64 GB Mac）') + flat(*[lr(n, sm(d), f'<span class="meta">{m}</span>', 'spark', ' ' + tag(t, k)) for n, d, t, k, m in (
        ('Qwen3-30B-A3B', 'MoE · 128K · 日常全能', '常驻', 'ok', '32 GB'), ('bge-m3', '多语言嵌入 · RAG 检索', '常驻', 'ok', '1.5 GB'),
        ('ModernBERT-reranker', 'RAG 重排序', '常驻', 'ok', '0.5 GB'), ('Qwen3.6-27B', 'Dense · 代码 · 结构化输出', '按需', '', '35 GB'),
        ('Qwen3-32B', 'Dense 旗舰 · 深度推理', '按需', '', '41 GB'), ('mlx-whisper large-v3', 'ASR · 视频字幕', '用完即卸', 'mute', '~3 GB'),
        ('FLUX.1-schnell', '文生图 · ~20s/张', '用完即卸', 'mute', '16 GB'), ('LTX-2.3 Distilled Q4', '短视频生成', '用完即卸', 'mute', '19 GB'),
        ('CosyVoice2-0.5B', '中文语音克隆 · TTS', '用完即卸', 'mute', '3 GB'))])))

MODULES = view('', crumb(('能力中心', 'caps'), '工具'), page(
    hd('模块管理', '内核挂载的 domain-OS 模块', btn('刷新', 'ghost', 'refresh'))
    + f'<div class="note-strip">{ic("warning")}<p>已安装，daemon 重启后挂载。在菜单栏图标里选「重启 daemon」。</p></div>'
    + sec('OS 模块（内核挂载）')
    + flat(lr('sin90', sm('sin90 · v1.4.0 · 已授予：发出事件、自己的记忆'), btn('停用', 'ghost'), 'box', ' ' + tag('已挂载', 'ok')),
           lr('documents', sm('documents · v0.9.2'), btn('停用', 'ghost') + btn('卸载', 'danger'), 'box', ' ' + tag('已挂载', 'ok')),
           lr('mail', sm('mail · v0.2.0 · 缺少模型：Qwen3-8B-4bit', True), btn('启用', 'ghost'), 'box', ' ' + tag('降级', 'warn')),
           lr('notion', sm('notion · v0.1.0 · 签名不符'), '', 'box', ' ' + tag('被拒绝', 'bad')),
           lr('translate', sm('translate · v0.3.1'), btn('启用', 'ghost'), 'box', ' ' + tag('已停用', 'mute') + tag('需重启', 'warn')))
    + '<h6 style="padding-left:2px">documents 不在列表里时（随包自带，换掉上面那一行）</h6>'
    + lr('documents', sm('未安装。Agent24 自带这个模块，可在这里安装。'), btn('安装'), 'box', '', 'dash')))

# ── 对话卡片 ─────────────────────────────────────────────────────────────
def tcard(st_icon, st_cls, st, time, body, cls=''):
    return card(f'<div class="tc"><div class="st {st_cls}">{ic(st_icon, 14)}{st}<time>{time}</time></div>{body}</div>', cls)


PAYLOAD = '''操作：documents.patch
doc_id: 5f3c…a21e
save_to: original
as_revision: false
patches:
  - para: 4
    text: 甲方：示例供应链有限公司'''
APPROVE = tcard('shield', 'run', '等你确认', '00:42', f'''<p><b>改写《供应商合同》的 3 段，保存到原文件，成为新版本 2</b></p>
<ul class="muted" style="list-style:none">{''.join(f'<li>第 {n} 段：「{a}」→「{b}」</li>' for n, a, b in EDITS)}</ul>
<details open><summary>详情</summary><pre>{PAYLOAD}</pre></details>
<div class="btns"><button class="btn pri">确认</button><button class="btn">拒绝</button><button class="btn ghost">{ic('stop', 14)}停止</button></div>''', 'hot')
REJECT = tcard('shield', 'run', '等你确认', '01:05', f'''<p><b>使用「mail.send」</b></p><div class="inp">拒绝的理由（可不填，会告诉助理）</div>
<div class="btns"><button class="btn danger">拒绝</button><button class="btn ghost">取消</button></div>''')
HINTS = card('<h6>审批卡的提示行（出现时问句和确认按钮按现有逻辑隐藏）</h6>' + ''.join(f'<p class="meta" style="display:flex;gap:6px;align-items:flex-start;margin-top:4px">{ic("info", 14)}{t}</p>' for t in (
    '第 4 段和助手要改的对不上，已让它重新读取文档。', '你没有要求存到原文件，已让助手改为另存为新文档。',
    '没能确认你是否要求存到原文件；如需存到原文件，请拒绝后再说一次。', '这一步不能在这里确认，可以点「停止」结束这个任务。')))
RUNNING = tcard('clock', 'run', '运行中', '00:18', f'<p class="muted">正在检索知识库…</p><div class="btns"><button class="btn ghost">{ic("stop", 14)}停止</button></div>')
DONE = tcard('checkCircle', 'ok', '已完成', '01:12', f'''<p>合同里有 3 处和营业执照不一致，已改好。</p>
<p class="muted" style="display:flex;gap:6px;align-items:center">{ic('doc', 14)}已保存：<button class="btn link">《供应商合同》第 2 版</button>（原文件，之前的版本都保留）</p>
<p class="muted">经知识库检索回答</p><p class="muted" style="display:flex;gap:6px;align-items:flex-start">{ic('warning', 14)}回答里提到的这些来源本次没有读到：kb-12、kb-31</p>''')
FAILED = tcard('error', 'bad', '失败', '00:05', f'<p class="bad" style="display:flex;gap:6px;align-items:center">{ic("warning", 14)}模型没有返回结果，请稍后重试。</p><p class="muted">已停止 / 找不到：只显示状态行</p>')
CHAT_CARDS1 = view('chat', top('对话里的卡片 · 一', '任务卡', False), page(
    f'<div class="cards"><div><h6>审批（等你确认）</h6>{APPROVE}</div><div style="display:flex;flex-direction:column;gap:14px"><div><h6>拒绝时展开理由</h6>{REJECT}</div><div><h6>进行中</h6>{RUNNING}</div></div>'
    f'<div><h6>已完成</h6>{DONE}</div><div style="display:flex;flex-direction:column;gap:14px"><div><h6>失败</h6>{FAILED}</div>{HINTS}</div></div>'))

CITE = card(f'''<h2>{ic('book')}从你的知识库检索到</h2>{lr('公司资料 · 《营业执照 2026》 · 第 2 段命中', '', '', '', '')}{lr('公司资料 · 《公司基本信息》 · 第 1 段命中', '', '', '', '')}
<p class="meta">以上是检索到的内容，不表示回答用了哪一段。</p><div class="btns">{btn('到知识页查看原文')}{btn('复制出处', 'ghost', 'copy')}</div>''')
UPLOAD = card(f'''<h2>{ic('upload')}上传到知识库</h2><p class="meta">支持 .md、.txt，单个不超过 10 MB；PDF、Word 暂不支持，选了也不会上传。</p>
{lr('会议纪要.md', sm('已可检索，摘要还在生成'), '', 'doc')}{lr('项目说明.txt', sm('处理中'), btn('取消', 'ghost'), 'doc')}{lr('报价.pdf', sm('没有上传：PDF 暂不支持'), '', 'doc')}
<div class="btns">{btn('上传文档', '', 'upload')}</div>''')
DELIVER = card(f'''<h2>{ic('shield')}发送前检查</h2><p class="meta">另存一份接受修订、删除批注、清空作者的副本，原文档不动。保存位置由你在系统保存框里选。</p>
<div class="btns">{btn('存成 Word 副本…')}{btn('存成 PDF…')}{tag('建议', 'mute')}</div>''')
DELETE = tcard('shield', 'run', '等你确认', '00:09', f'''<p><b>删除文档《采购合同》（共 12 页，导入于 11-26 09:05）。7 天内可以在文档页「最近删除」里恢复。</b></p>
<p class="muted" style="display:flex;gap:6px;align-items:center">{ic('warning', 14)}注意：库里还有 1 份同名文档</p>
<div class="btns"><button class="btn pri">确认</button><button class="btn">拒绝</button><button class="btn ghost">{ic('stop', 14)}停止</button></div>''', 'hot')
CHOICE = card(f'''<h2>{ic('trash')}要删除哪一份？</h2>{lr('1. 《采购合同》', sm('导入于 11-26 09:05 · 共 12 页'), btn('删除这一份', 'danger'))}{lr('2. 《采购合同》', sm('导入于 11-12 14:20 · 共 11 页'), btn('删除这一份', 'danger'))}''')
RESTORE = card(f'''<h2>{ic('refresh')}恢复版本</h2><p>《供应商合同》现在是第 3 版。要把第 1 版（保存于 11-26 09:05）恢复为当前版本吗？恢复会把第 1 版的内容另存为第 4 版，所有版本都保留。</p><div class="btns">{btn('恢复第 1 版')}</div>''')
COMPARE = card(f'''<h2>{ic('copy')}第 2 版与第 3 版</h2><div class="btns" style="flex-wrap:wrap">{btn('甲方名称', 'ghost')}{btn('住所地', 'ghost')}{btn('新增一句', 'ghost')}{btn('打开对比视图')}</div>''')
EXTRACT = card(f'''<h2>{ic('doc')}抽取结果 · 《供应商合同》</h2><table class="tbl"><thead><tr><th>字段</th><th>值 · 出处</th></tr></thead><tbody>
<tr><td>甲方</td><td>示例供应链有限公司 {btn('第 1 页', 'ghost')}</td></tr><tr><td>金额</td><td>文档里有 2 种写法，未替你选：12 万元 / 120,000 元</td></tr><tr><td>期限</td><td class="m">文档里没找到</td></tr></tbody></table>
<div class="btns">{btn('不是要抽取？让助手回答', 'ghost')}</div>''')
CHAT_CARDS2 = view('chat', top('对话里的卡片 · 二', '引用、上传、交付、删除、版本', False), page(
    f'<div class="cards"><div><h6>删除确认（审批卡）</h6>{DELETE}</div><div><h6>删除选哪一份</h6>{CHOICE}</div><div><h6>引用</h6>{CITE}</div><div><h6>上传</h6>{UPLOAD}</div>'
    f'<div><h6>交付</h6>{DELIVER}</div><div><h6>版本（恢复）</h6>{RESTORE}</div><div><h6>对比</h6>{COMPARE}</div><div><h6>抽取</h6>{EXTRACT}</div></div>'))

# ── 空态、错误条、加载态 ───────────────────────────────────────────────────
EMPTY = card(f'<div class="empty">{ic("doc", 28)}<p>还没有文档。</p>{btn("导入文件", "", "upload")}</div>')
ERR = f'<div class="err">{ic("warning")}<p>Sin90 加载失败。</p>{btn("重试")}<details><summary>详情</summary>connect ECONNREFUSED 127.0.0.1:8421</details></div>'
LOAD = card('<div class="loading"><span class="spin"></span>正在读取状态…</div><div style="margin-top:14px"><span class="sk" style="width:70%"></span><span class="sk" style="width:92%"></span><span class="sk" style="width:55%"></span></div>')
NOCOMM = card(f'<h2>{ic("mail")}通信尚未配置</h2><p class="meta">这台电脑上还没有 Hyphae 身份。按三步设置，或在命令行运行 <code>agent24 comm identity create 昵称 --default</code>。</p><div class="btns">{btn("下载并设置")}</div>')
NOEAR = card(f'<h2>{ic("mic")}连接 AgentEar</h2><ol class="steps" style="padding:4px 0 0"><li class="now">下载 AgentEar</li><li>在 AgentEar 菜单栏里点「与 Agent24 配对」</li><li>在 Agent24 弹出的确认框里选允许</li></ol><div class="btns">{btn("下载 AgentEar", "", "download")}</div>')
STATES = view('', top('状态示例', '空态 · 错误条 · 加载 · 未配置', False), page(
    f'<div class="demo3"><div><h6>空态（文档）</h6>{EMPTY}</div><div><h6>错误条（Sin90）</h6>{ERR}</div><div><h6>加载态（能力页）</h6>{LOAD}</div></div>'
    f'<div class="cols2"><div><h6>未配置（通信）</h6>{NOCOMM}</div><div><h6>未配对（语音）</h6>{NOEAR}</div></div>'
    f'<div><h6>模块提示（文档模块未安装 / 待重启 / 已停用）</h6><div class="note-strip">{ic("warning")}<p>文档模块未安装。到「模块管理」页安装…</p></div></div>'))

# 每页：(id, 切换按钮文字, 分组, html, 和现在比改了什么)
P2_VIEWS = [
    ('caps', '能力中心', '能力', CAP_CENTER, '六组能力改成分区标题加一张行卡片，每行右侧只留状态标签、描边「打开」和「固定」；「在侧边栏显示总览」从复选框换成开关；上限提示从金色弱底改成中性提示条。'),
    ('cap', '能力页', '能力', CAP_PAGE, '能力页统一成页头（名称、说明、安装按钮）加状态卡；安装进度从一行文字变成阶段加进度条；内核确认卡从裸按钮、无样式改成有分组的卡片，内容不变。'),
    ('skills', '技能', '能力', SKILLS, '八列表格改成行卡片：名称、版本、来源一行，依赖等五项并成一行说明；「激活」从金色实心改成描边，依赖缺失整行不再泛红，只把依赖那段标红。'),
    ('docs', '文档', '文档', DOCS, '工具条拆开：「导入文件」进页头、Agent 授权变成开关行、导入进度单独一张卡、合并和对比只在勾选后出现在列表标题旁；表格去掉行内样式；最近删除收进可折叠的卡片。'),
    ('docs-del', '删除确认', '文档', DOCS_DEL, '删除从浏览器原生 confirm 换成基础件 Dialog，危险按钮描边红色，不用金色。'),
    ('doc-pdf', '详情 · PDF', '文档', DOC_PDF, '详情从列表上方展开的小卡改成独立一页：页头放主要动作，抽取、拆分、翻译收进「更多」；左边原页面加正文，右边是检查结果和 PDF 转 Word；高亮改用金色弱底变量。'),
    ('doc-docx', '详情 · Word', '文档', DOC_DOCX, 'Word 文档的转换提示变成提示条；Word 工具两个入口改成分区标签；版本列表移到右栏，「当前」用标签；对比结果用红删、绿增，不再借用金色底。'),
    ('sin90', 'Sin90 · 今天', 'Sin90', SIN_TODAY, '四象限去掉整块彩底和顶部色条，改成中性卡片加小色块；整页不再强制浅色和玫瑰、薄荷隔行；金色实心只留「开始专注」；复盘、记下、更多这几处的字符图标换成线性图标。'),
    ('sin90-dir', 'Sin90 · 方向', 'Sin90', SIN_DIR, '方向卡片统一成卡片加三格进度；数据面板改成一张卡，危险操作「清空成空白」用红色描边。'),
    ('sin90-rhy', 'Sin90 · 节奏', 'Sin90', SIN_RHY, '五列横排改成两列网格加一张「本周」卡，窄窗不挤；风险说明并进计划的说明行。'),
    ('sin90-rev', 'Sin90 · 复盘', 'Sin90', SIN_REV, '复盘、提案和自动复盘设置分成左右两列卡片；「采纳」不再是金色实心。'),
    ('comm', '通信', '通信', COMM, '会话列表和消息区放进同一张实底面板，头像从橙色实心改成中性圆；自己的气泡用表面二加细边，和助理对话一致；失败消息的重试、删除放在气泡下面。'),
    ('comm-set', '通信 · 设置', '通信', COMM_SET, '向导三步用步骤线表示（不再用勾号字符）；身份、联系人、Relay、服务四张卡两列排；提示条改成基础件错误条和提示条。'),
    ('sched', '主动', '工具', SCHED, '行内样式全部换成基础件：新建表单分两行，类型用分段控件；列表行把规格和时间并成说明行，状态（暂停、连续失败）用标签。'),
    ('mem', '记忆', '工具', MEMORY, '暂停从按钮改成开关行；撤回确认在行内展开，「确认撤回」从金色改成红色描边。'),
    ('voice', '语音', '工具', VOICE, '状态、说话、事件流、模型调用分成卡片；事件类型用标签；解除配对用红色描边。'),
    ('models', '模型', '工具', MODELS, 'iDoris 面板、运行状态、推荐目录统一成行卡片；硬编码的绿、灰点换成状态色变量；去掉没有绑定动作的「+ 下载模型」（待定，见 PAGES.md）。'),
    ('modules', '工具（模块）', '工具', MODULES, '硬编码颜色和行内样式换成状态标签；「需重启」从金色改成警告色标签；↻ 换成刷新图标；随包自带模块用虚线行卡。'),
    ('cards1', '卡片 · 任务', '卡片', CHAT_CARDS1, '任务卡：状态用图标加文字，计时靠右；审批卡内容和来源一项不少，按钮改成胶囊；拒绝确认从金色改成红色描边；原来的警告 emoji 全部换成线性警告图标加文字。'),
    ('cards2', '卡片 · 其他', '卡片', CHAT_CARDS2, '各卡统一成卡片加图标标题；交付卡的建议项不再用金色，改成「建议」标签；对比卡「打开对比视图」改描边，金色只留给审批卡。'),
    ('states', '空 / 错 / 加载', '状态', STATES, '空态、错误条、加载、未配置各示范一次：都用 P1 的基础件写法（EmptyState、ErrorNotice）；加载用细圈加骨架条。'),
]
