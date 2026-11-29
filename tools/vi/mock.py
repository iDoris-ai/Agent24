# Agent24 VI —— 关键页面的界面示例（实现示例）。结构对照 ab/ui 的总览、助理、能力中心、设置。
from lib import *

W, H = 1140, 672

I = {
    'home': '<path d="M4 11l8-7 8 7v8a1 1 0 0 1-1 1h-4v-6h-6v6H5a1 1 0 0 1-1-1z"/>',
    'chat': '<path d="M5 5h14a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-8l-4 4v-4H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z"/>',
    'grid': '<rect x="4" y="4" width="7" height="7" rx="1"/><rect x="13" y="4" width="7" height="7" rx="1"/><rect x="4" y="13" width="7" height="7" rx="1"/><rect x="13" y="13" width="7" height="7" rx="1"/>',
    'book': '<path d="M5 17V7a3 3 0 0 1 3-3h11v16H8a3 3 0 0 1-3-3zm0 0a3 3 0 0 1 3-3h11"/>',
    'doc': '<path d="M7 3h7l5 5v12a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1z"/><path d="M14 3v5h5M9 13h6M9 17h6"/>',
    'plug': '<path d="M9 3v5M15 3v5M7 8h10v3a5 5 0 0 1-10 0zM12 16v5"/>',
    'clock': '<circle cx="12" cy="12" r="8"/><path d="M12 8v4l3 2"/>',
    'search': '<circle cx="11" cy="11" r="6"/><path d="M16 16l4 4"/>',
    'sliders': '<path d="M4 7h9M19 7h1M4 17h1M11 17h9"/><circle cx="16" cy="7" r="2.4"/><circle cx="8" cy="17" r="2.4"/>',
    'moon': '<path d="M20 14.5A8 8 0 0 1 9.5 4a7 7 0 1 0 10.5 10.5z"/>',
    'sun': '<circle cx="12" cy="12" r="4"/><path d="M12 3v2M12 19v2M3 12h2M19 12h2M5.6 5.6l1.4 1.4M17 17l1.4 1.4M5.6 18.4L7 17M17 7l1.4-1.4"/>',
    'pin': '<path d="M9 4h6l-1 6 3 3H7l3-3zM12 13v7"/>',
    'clip': '<path d="M19 11.5l-7 7a4.5 4.5 0 0 1-6.4-6.4l7.5-7.5a3 3 0 0 1 4.3 4.3l-7.4 7.4a1.5 1.5 0 0 1-2.1-2.1l6.6-6.6"/>',
    'send': '<path d="M12 19V5M6 11l6-6 6 6"/>',
    'shield': '<path d="M12 3l7 3v5c0 4.5-3 8-7 10-4-2-7-5.5-7-10V6z"/><path d="M12 9v4M12 16v.5"/>',
    'pulse': '<path d="M3 12h4l2-5 4 10 2-5h6"/>',
    'box': '<path d="M4 8l8-4 8 4v8l-8 4-8-4zM4 8l8 4 8-4M12 12v8"/>',
    'spark': '<path d="M12 4l1.8 5.2L19 11l-5.2 1.8L12 18l-1.8-5.2L5 11l5.2-1.8z"/>',
    'info': '<circle cx="12" cy="12" r="8"/><path d="M12 11v5M12 8v.5"/>',
    'down': '<path d="M6 9l6 6 6-6"/>',
    'left': '<path d="M14 6l-6 6 6 6"/>',
    'right': '<path d="M5 12h14M13 6l6 6-6 6"/>',
    'mic': '<path d="M12 4a3 3 0 0 1 3 3v4a3 3 0 0 1-6 0V7a3 3 0 0 1 3-3zM6 11a6 6 0 0 0 12 0M12 17v3"/>',
    'mark': '<path d="M7 4h10v16l-5-4-5 4z"/>',
    'image': '<rect x="4" y="5" width="16" height="14" rx="1.5"/><circle cx="9" cy="10" r="1.6"/><path d="M4 16l5-4 4 3 3-2 4 3"/>',
    'video': '<rect x="4" y="6" width="11" height="12" rx="1.5"/><path d="M15 10l5-3v10l-5-3z"/>',
    'mail': '<rect x="4" y="6" width="16" height="12" rx="1.5"/><path d="M4 8l8 5 8-5"/>',
    'up': '<path d="M12 18V6M7 11l5-5 5 5"/>',
    'dn': '<path d="M12 6v12M7 13l5 5 5-5"/>',
    'minus': '<path d="M6 12h12"/>',
    'plus': '<path d="M12 6v12M6 12h12"/>',
    'check': '<path d="M5 12.5l4.5 4.5L19 7.5"/>',
}


def ic(name, s=17, sw=1.5, fill='none'):
    return (f'<svg class="mk-ic" viewBox="0 0 24 24" width="{s}" height="{s}" fill="{fill}" stroke="currentColor" '
            f'stroke-width="{sw}" stroke-linecap="round" stroke-linejoin="round">{I[name]}</svg>')


def _sym(theme, h, colors=None):
    return svg(mark(theme, False, colors), vb_of(False), h=h, extra='style="display:block;flex:none"')


def _brand(theme):
    inner, vb = lockup_h(theme, TH[theme]['text'])
    return svg(inner, vb, h=24, extra='style="display:block"')


def _icon(h):
    return svg(icon_body(), '0 0 100 100', h, h, extra='style="display:block"')


def side(theme, active, history=False, badge=0):
    def nav(key, label, icon, b=0):
        return (f'<div class="mk-nav{" on" if key == active else ""}">{ic(icon)}<span>{label}</span>'
                + (f'<em>{b}</em>' if b else '') + '</div>')
    hist = ''
    if history:
        rows = [('供应商合同改动', True), ('汇总本周进展', False), ('导入项目资料', False)]
        hist = '<div class="mk-hist">' + ''.join(f'<div class="{"on" if on else ""}"><i></i>{t}</div>' for t, on in rows) + '</div>'
    return f'''<aside class="mk-side">
  <div class="mk-lights"><i></i><i></i><i></i></div>
  <div class="mk-brand">{_brand(theme)}<small>v0.7.0</small></div>
  <div class="mk-sec">主导航</div>{nav('home', '总览', 'home')}{nav('assistant', '助理', 'chat', badge)}{hist}
  <div class="mk-sec">已固定</div>{nav('design', '设计', 'grid')}{nav('kb', '知识库', 'book')}{nav('docs', '文档', 'doc')}
  <div class="mk-bottom"><div class="mk-sec">系统</div>{nav('caps', '能力中心', 'plug')}{nav('settings', '设置', 'sliders')}
  <div class="mk-status"><i></i>后端服务运行中 :8421</div></div>
</aside>'''


def top(title, pill=''):
    return (f'<div class="mk-top"><b>{title}</b>' + (f'<span class="mk-pill">{pill}</span>' if pill else '')
            + f'<span class="mk-grow"></span>{ic("search")}{ic("moon")}</div>')


def window(theme, body, marks=''):
    return f'<div class="mk {theme}" style="width:{W}px;height:{H}px">{body}{marks}</div>'


def marks(pts):
    return ''.join(f'<i class="mk-mark" style="left:{x}px;top:{y}px">{n}</i>' for n, (x, y) in enumerate(pts, 1))


# ───────────────────────── 总览 ─────────────────────────
def home(theme='dark', pts=()):
    acts = [('doc', '提取合同要点', '助理 · 今天 10:20', 'ok', '已完成'), ('clock', '汇总本周进展', '主动 · 今天 10:00', 'run', '进行中'),
            ('book', '导入项目资料', '知识库 · 今天 09:42', 'bad', '未完成'), ('doc', '翻译产品白皮书', '文档 · 昨天 18:05', 'ok', '已完成')]
    body = side(theme, 'home', badge=1) + f'''<main class="mk-main">{top('总览')}
<div class="mk-page">
  <h2>Agent24 总览</h2><p class="mk-sub">查看可用状态、需要你确认的操作和最近任务。</p>
  <div class="mk-strip">
    <div><span class="mk-tile ok">{ic('pulse')}</span><div><small>Agent24 内核</small><b class="ok">运行中</b></div></div>
    <div><span class="mk-tile">{ic('box')}</span><div><small>已加载模块</small><b>2 个</b></div></div>
    <div><span class="mk-tile">{ic('spark')}</span><div><small>默认模型</small><b>Qwen3-8B-4bit</b></div></div>
  </div>
  <div class="mk-2col">
    <section class="mk-card"><h3>需要你确认<em class="mk-count">1</em></h3><p class="mk-sub">确认之前，助理不会执行这项操作。</p>
      <div class="mk-task"><span class="mk-tile warn">{ic('shield')}</span><div><b>将修改保存为文档新版本</b>
        <p>《供应商合同》有 3 处改动，确认后保存为 v2，原版本保留。</p>
        <div class="mk-btns"><span class="mk-btn pri">查看并确认</span><span class="mk-btn">稍后</span></div></div></div>
      <div class="mk-foot">来自助理 · 今天 10:24</div></section>
    <section class="mk-card"><h3>最近活动<a>查看全部 →</a></h3><p class="mk-sub">任务的执行结果与当前进度。</p>
      <div class="mk-acts">{''.join(f'<div><span class="mk-tile">{ic(i)}</span><div><b>{t}</b><small>{s}</small></div><em class="mk-tag {c}">{l}</em></div>' for i, t, s, c, l in acts)}</div></section>
  </div>
  <section class="mk-card mk-how"><span class="mk-tile">{ic('info')}</span><div><b>了解 Agent24 如何工作</b><small>流程演示 · 不代表后台任务</small></div><span class="mk-grow"></span>{ic('down')}</section>
</div></main>'''
    return window(theme, body, marks(pts))


# ───────────────────────── 助理 · 对话 ─────────────────────────
def chat(theme='dark', pts=()):
    diffs = [('甲方名称', '示例贸易有限公司', '示例供应链有限公司'), ('注册地址', '浦东新区示例路 18 号', '闵行区示例大道 266 号'), ('法定代表人', '张三', '李四')]
    body = side(theme, 'assistant', history=True, badge=1) + f'''<main class="mk-main">{top('助理', 'Qwen3-8B-4bit')}
<div class="mk-chat">
  <div class="mk-msg me"><div class="mk-bub">把《供应商合同》里的甲方信息按最新的营业执照改一下，改完存成新版本。</div></div>
  <div class="mk-msg"><span class="mk-ava">{_sym(theme, 20)}</span><div class="mk-col">
    <div class="mk-bub">我核对了营业执照，合同里有 3 处和它不一致。改动列在下面，确认后我会存为 v2，原版本保留。
      <div class="mk-cites"><span><i>1</i>营业执照 2026.pdf</span><span><i>2</i>供应商合同 v1.docx</span></div></div>
    <div class="mk-confirm"><div class="mk-confirm-h">{ic('shield', 16)}<b>需要你确认</b><span>保存为文档新版本</span></div>
      <table>{''.join(f'<tr><td>{k}</td><td><s>{a}</s></td><td>{ic("right", 13)}</td><td>{b}</td></tr>' for k, a, b in diffs)}</table>
      <div class="mk-btns"><span class="mk-btn pri">确认执行</span><span class="mk-btn">先看看改了什么</span><span class="mk-btn ghost">不执行</span></div></div>
    <div class="mk-meta">Qwen3-8B-4bit · 首字 0.8 秒 · 引用 2 条</div>
  </div></div>
</div>
<div class="mk-composer"><div class="mk-input">{ic('clip')}<span>接着说，或者直接确认上面的操作…</span><span class="mk-sendbtn">{ic('send', 16, 1.8)}</span></div></div>
</main>'''
    return window(theme, body, marks(pts))


# ───────────────────────── 能力中心 ─────────────────────────
def caps(theme='dark', pts=()):
    def card(icon, name, desc, tag, pin):
        cls = {'已固定': ' pinned', '始终显示': ' fixed'}.get(pin, '')
        return (f'<div class="mk-cap"><div class="mk-cap-h"><span class="mk-tile">{ic(icon)}</span><b>{name}</b><em class="mk-tag">{tag}</em></div>'
                f'<p>{desc}</p><div class="mk-cap-f"><span class="mk-pin{cls}">{ic("pin", 14, 1.5, "currentColor" if cls == " pinned" else "none")}{pin}</span><a>打开</a></div></div>')
    groups = [
        ('办公', '内置在 Agent24 里', [('chat', '助理', '与你的内置 AI 助理对话。', '内置', '始终显示'), ('doc', '文档', '导入、阅读和处理文档。', '内置', '已固定'),
                                 ('clock', '主动', '助理按时主动做的事。', '内置', '固定'), ('mark', '记忆', '查看和管理助理记住的信息。', '内置', '固定')]),
        ('知识与创作', '独立服务，或体积大、按需下载', [('book', '知识库', '整理和检索你的知识。', '已连接', '已固定'), ('image', '媒体库', '连接 Immich，整理照片和视频。', '尚未设置', '固定'),
                                        ('grid', '设计', '使用 Open Design 进行设计。', '已安装', '已固定'), ('video', '创作', '按需安装的视频创作服务。', '未安装', '固定')]),
        ('服务', 'Agent24 的后台部分', [('spark', '本地模型', '管理本地 AI 模型与 iDoris。', '运行中', '固定'), ('mic', '语音', '通过 Agent24 说话和聆听。', '尚未设置', '固定'),
                                  ('mail', '通信', '管理通信服务和联系人。', '尚未设置', '固定'), ('box', '工具', '邮件、翻译、Notion 等集成。', '3 个可用', '固定')]),
    ]
    body = side(theme, 'caps') + f'''<main class="mk-main">{top('能力中心')}
<div class="mk-page">
  <h2>能力中心</h2><p class="mk-sub">打开一项能力，或把它固定到侧边栏。已固定 3 项，最多 5 项。</p>
  {''.join(f'<div class="mk-group"><b>{g}</b><small>{blurb}</small></div><div class="mk-caps">{"".join(card(*c) for c in cards)}</div>' for g, blurb, cards in groups)}
</div></main>'''
    return window(theme, body, marks(pts))


# ───────────────────────── 设置 ─────────────────────────
TABS = ['通用', '模型', '语音', '活动', '命令行工具', '连接', '高级', '关于']


def _settings_head(tab):
    return (f'''<h2>设置</h2><p class="mk-sub">配置 AI 模型服务、后端守护进程和应用偏好</p>
  <div class="mk-tabs">{''.join(f'<span class="{"on" if t == tab else ""}">{t}</span>' for t in TABS)}</div>''')


def settings(theme='dark', pts=()):
    order = [('grid', '设计'), ('book', '知识库'), ('doc', '文档')]
    body = side(theme, 'settings') + f'''<main class="mk-main">{top('设置')}
<div class="mk-page">
  {_settings_head('通用')}
  <div class="mk-2col">
    <div><div class="mk-group"><b>外观</b></div>
      <section class="mk-card mk-rows">
        <div><div><b>暗色模式</b><small>使用深色界面主题</small></div><span class="mk-sw{" on" if theme == "dark" else ""}"><i></i></span></div>
        <div><div><b>语言</b><small>立即应用到整个应用</small></div><span class="mk-sel">简体中文{ic('down', 14)}</span></div>
        <div><div><b>在侧边栏显示总览</b><small>隐藏后仍可从能力中心进入总览</small></div><span class="mk-sw on"><i></i></span></div>
      </section>
      <div class="mk-group"><b>AI 模型服务</b></div>
      <section class="mk-card mk-rows">
        <div><div><b>本机模型服务</b><small>由 iDoris 管理</small></div><em class="mk-tag ok">已连接</em></div>
        <div><div><b>默认对话模型</b><small>适合内存为 16–48 GiB 的设备</small></div><span class="mk-sel">Qwen3-8B-4bit{ic('down', 14)}</span></div>
      </section></div>
    <div><div class="mk-group"><b>侧边栏</b></div>
      <section class="mk-card mk-rows">
        <div><div><b>固定上限</b><small>已固定 3 项，最多 5 项。</small></div><span class="mk-step"><i>{ic('minus', 14)}</i><b>5</b><i>{ic('plus', 14)}</i></span></div>
        <div class="mk-order-h"><div><b>固定顺序</b><small>列表顶部是侧边栏里的第一项</small></div></div>
        {''.join(f'<div class="mk-order"><span class="mk-tile">{ic(i)}</span><b>{n}</b><span class="mk-grow"></span><span class="mk-mini">{ic("up", 14)}</span><span class="mk-mini">{ic("dn", 14)}</span><a>取消固定</a></div>' for i, n in order)}
        <div><a class="mk-link">去能力中心选择要固定的能力 →</a></div>
      </section></div>
  </div>
</div></main>'''
    return window(theme, body, marks(pts))


def _mascot(h):
    # iDoris 像素小人（待机），素材见 docs/design/assets/idoris-mascot/
    src = open(HERE + '/../../docs/design/assets/idoris-mascot/idle.svg').read()
    src = src[src.index('<svg'):]
    return src.replace('width="48" height="66"', f'width="{h * 48 / 66:.0f}" height="{h}" style="display:block"', 1)


def about(theme='dark', pts=()):
    cap = 21; s = cap / 1490.0
    wm, ww = wordmark(0, cap, cap, TH[theme]['text'])
    name = svg(wm, (0, 0, ww, cap + 432 * s), h=f(cap + 432 * s), extra='style="display:block"')
    body = side(theme, 'settings') + f'''<main class="mk-main">{top('设置')}
<div class="mk-page">
  {_settings_head('关于')}
  <div class="mk-2col" style="grid-template-columns:1fr 1fr">
    <div><div class="mk-group"><b>这个应用</b></div>
      <section class="mk-card mk-rows">
        <div class="mk-about-id">{_icon(64)}<div>{name}<small>版本 0.7.0</small></div></div>
        <div><div><b>开源许可</b><small>Apache-2.0</small></div><a class="mk-link">查看</a></div>
        <div><div><b>第三方许可</b><small>随应用附带的组件和字体</small></div><a class="mk-link">查看</a></div>
        <div><div><b>源代码</b><small>github.com/iDoris-ai/Agent24</small></div><a class="mk-link">打开</a></div>
      </section></div>
    <div><div class="mk-group"><b>出自 iDoris</b></div>
      <section class="mk-card mk-idoris">
        <span class="mk-girl">{_mascot(132)}</span>
        <div><b class="mk-idoris-name">iDoris</b><p class="mk-slogan">AI Native</p>
          <p>Agent24 是 iDoris 的开源项目。</p>
          <a class="mk-link">idoris.ai →</a></div>
      </section></div>
  </div>
</div></main>'''
    return window(theme, body, marks(pts))


def scaled(html, k):
    return (f'<div style="width:{W * k:.0f}px;height:{H * k:.0f}px;flex:none"><div style="transform:scale({k});transform-origin:0 0;width:{W}px">{html}</div></div>')
