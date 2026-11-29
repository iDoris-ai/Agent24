#!/usr/bin/env python3
# Agent24 VI —— 生成 docs/design/vi/index.html 与 assets/*.svg（含 README 头图、社交预览图的矢量稿）
# 用法（仓库根目录）：python3 tools/vi/build_vi.py [输出目录]   只用标准库
import sys, os, base64, math
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import *
import mock

OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.normpath(HERE + '/../../docs/design/vi')
# 文档内嵌的 Inter 拉丁子集（OFL，许可见 fonts/）
INTER = {w: base64.b64encode(open(f'{HERE}/fonts/inter-{w}.ttf', 'rb').read()).decode() for w in (400, 500, 600, 700)}
os.makedirs(OUT + '/assets', exist_ok=True)

# ───────────────────────── 资产 ─────────────────────────
def asset(name, inner, vb, w=None, h=None, defs='', extra=''):
    open(f'{OUT}/assets/{name}', 'w').write(svg(inner, vb, w, h, extra=extra, defs=defs) + '\n')

asset('agent24-icon.svg', icon_body(), '0 0 100 100', 1024, 1024, icon_defs())
asset('agent24-icon-small.svg', icon_body(full=False), '0 0 100 100', 64, 64, icon_defs())
for th in ('dark', 'light'):
    asset(f'agent24-symbol-{th}.svg', mark(th, True), vb_of(True, 2), h=256)
    asset(f'agent24-symbol-small-{th}.svg', mark(th, False), vb_of(False, 2), h=64)
    inner, vb = lockup_h(th); asset(f'agent24-lockup-{th}.svg', inner, vb, h=96)
    inner, vb = lockup_v(th); asset(f'agent24-lockup-vertical-{th}.svg', inner, vb, h=408, defs=icon_defs())
MONO_C = dict(core='currentColor', node='currentColor', link='currentColor')
asset('agent24-symbol-mono.svg', mark('dark', False, MONO_C, geo=MONO, link_opacity=.55), vb_of(False, 2, geo=MONO), h=64, extra='color="#000"')
wm, ww = wordmark(0, 1490 * .02, 1490 * .02, 'currentColor')
asset('agent24-wordmark.svg', wm, (0, -1, ww, 1490 * .02 + 432 * .02 + 2), h=64, extra='color="#000"')

# README 头图与 GitHub 社交预览图（FU-321）：横版组合在左，节点网格在右、往组合一侧疏到没有。
# 网格里不放金色节点：画面里的金色只有标志的核心。不写口号（还没定）。
BANNER_BG = {'dark': ('#0B0B0A', '#22221F'), 'light': ('#F4F4EF', '#DDDDD8')}
def banner(theme, W, H, lock_h, L, seed, rx=0, left=None):
    inner, (x0, y0, w, h) = lockup_h(theme)
    k = lock_h / h; left = left if left is not None else H * .3
    bg, line = BANNER_BG[theme]
    lat = lattice(W, H, L=L, seed=seed, theme=theme, node_r=L * .055, lw=L * .026, ox=W * .82, oy=H * .5,
                  p=lambda x, y: 0 if x < .5 else min(.86, (x - .47) * 2.1))
    frame = f'<rect x=".5" y=".5" width="{W - 1}" height="{H - 1}" rx="{rx}" fill="{bg}" stroke="{line}"/>' if rx else f'<rect width="{W}" height="{H}" fill="{bg}"/>'
    clip = f'<clipPath id="bc"><rect width="{W}" height="{H}" rx="{rx}"/></clipPath>'
    body = (frame + f'<g clip-path="url(#bc)">{lat}</g>'
            + f'<g transform="translate({f(left)} {f((H - lock_h) / 2)}) scale({k:.5f}) translate({f(-x0)} {f(-y0)})">{inner}</g>')
    return body, clip

for th in ('dark', 'light'):
    inner, clip = banner(th, 1280, 320, 92, 40, 4, rx=16, left=88)
    asset(f'agent24-readme-{th}.svg', inner, (0, 0, 1280, 320), 1280, 320, defs=clip)
inner, clip = banner('dark', 1280, 640, 124, 52, 11, left=112)
asset('agent24-social-preview.svg', inner, (0, 0, 1280, 640), 1280, 640, defs=clip)

# ───────────────────────── 小工具 ─────────────────────────
def sym(theme='dark', full=True, h=64, colors=None, style=''):
    return svg(mark(theme, full, colors), vb_of(full), h=h, extra=f'style="display:block;{style}"')

def icon(h=128, full=True, style=''):
    return svg(icon_body(full=full), '0 0 100 100', h, h, extra=f'style="display:block;{style}"')

def lock(theme='dark', h=48, wm=None, style=''):
    inner, vb = lockup_h(theme, wm)
    return svg(inner, vb, h=h, extra=f'style="display:block;{style}"')

def lockv(theme='dark', h=200):
    inner, vb = lockup_v(theme)
    return svg(inner, vb, h=h, extra='style="display:block"')

def word(cap=40, fill='currentColor', style=''):
    s = cap / 1490.0; inner, w = wordmark(0, cap, cap, fill)
    return svg(inner, (0, 0, w, cap + 432 * s), h=f(cap + 432 * s), extra=f'style="display:block;{style}"')

def mono(h=18, color='currentColor'):
    return svg(mark('dark', False, MONO_C, geo=MONO, link_opacity=.55), vb_of(False, geo=MONO), h=h, extra=f'style="display:block;color:{color}"')

PAGES = []
def page(html, cls='', kicker=None):
    PAGES.append((cls, kicker, html))

def head(no, kicker, title, lede=''):
    return (f'<div class="kicker"><b>{no}</b>{kicker}</div><h1>{title}</h1>'
            + (f'<p class="lede">{lede}</p>' if lede else ''))

D_, L_ = TH['dark'], TH['light']

# ───────────────────────── 01 封面 ─────────────────────────
cover_lat = lattice(1600, 900, L=58, seed=11, p=lambda x, y: 0 if x < .47 else min(.92, (x - .44) * 1.9), theme='dark', ox=1150 - 58 * 0, oy=450)
page(f'''
<svg class="bleed" viewBox="0 0 1600 900">{cover_lat}<circle cx="1150" cy="450" r="330" fill="#0B0B0A" opacity=".0"/></svg>
<div class="cover-icon">{icon(400)}</div>
<div class="cover-top">{lock('dark', 30)}</div>
<div class="cover-title">
  {word(104, D_['text'])}
  <div class="cover-zh">视觉识别规范</div>
  <div class="cover-en">Visual Identity Guidelines</div>
</div>
<div class="cover-foot"><span>V1.0</span><span>2026 年 11 月</span><span>基于定稿标志与现有界面主题色</span></div>
''', 'cover')

# ───────────────────────── 02 释义 ─────────────────────────
DIM = '#33332D'
def part(which):
    c = dict(core=DIM, node=DIM, link='#262622', ink='#262622')
    if which == 'core': c.update(core=D_['core'], ink=D_['ink'])
    if which == 'node': c.update(node=D_['node'])
    if which == 'link': c.update(link='#8E8A6C')
    return svg(mark('dark', True, c), vb_of(True, 3), h=92, extra='style="display:block"')

page(head('01', '标志 · 释义', '一个核心，三个连接。', '标志已定稿，本规范不改动它，只规定怎么用。它由三样东西组成，整套视觉都从这三样东西里长出来。') + f'''
<div class="row" style="gap:72px;margin-top:40px;align-items:stretch">
  <div style="flex:none">{icon(440)}</div>
  <div class="defs">
    <div class="def">{part('core')}<div><h3>金色核心 · 24</h3><p>Agent24 本身：一个全天在线的内核，一天 24 小时都在。金色只属于它，所以整套视觉里，金色永远只标出「最要紧的那一处」。</p></div></div>
    <div class="def">{part('node')}<div><h3>三个节点</h3><p>核心连出去的东西：模型、能力模块、外壳，或者另一个 agent。数量固定为三，不对应具体功能，也不随版本增减。</p></div></div>
    <div class="def">{part('link')}<div><h3>连线</h3><p>菌丝。Agent24 属于 Mycelium Protocol 生态，连线说的是「关系」，所以永远比节点弱一级，不抢核心的亮度。</p></div></div>
  </div>
</div>
<div class="princ">
  <div><b>1</b><h4>金色只亮一处</h4><p>一个画面里，实心的金色只有一处：核心，或唯一的主要按钮。</p></div>
  <div><b>2</b><h4>暗底为先</h4><p>炭黑是主场；浅色主题等价可用，换沉金。</p></div>
  <div><b>3</b><h4>用节点和连线说话</h4><p>需要图形时用节点网格，不另加装饰元素。</p></div>
</div>
''')

# ───────────────────────── 03 构造 ─────────────────────────
def construction():
    s = '<g stroke="#22221F" stroke-width=".25">' + ''.join(f'<path d="M{i} 0V100M0 {i}H100"/>' for i in range(0, 101, 10)) + '</g>'
    s += f'<rect x=".3" y=".3" width="99.4" height="99.4" rx="{PLATE_RX}" fill="none" stroke="#4A4A42" stroke-width=".5"/>'
    s += f'<circle cx="50" cy="50" r="{D}" fill="none" stroke="#6B6853" stroke-width=".35" stroke-dasharray="1.2 1.2"/>'
    s += f'<circle cx="50" cy="50" r="{GLOW_R[True]}" fill="none" stroke="#6B6853" stroke-width=".25" stroke-dasharray=".6 1"/>'
    for a in ANG:
        x = 50 + 47 * math.cos(math.radians(a)); y = 50 - 47 * math.sin(math.radians(a))
        s += f'<path d="M50 50L{f(x)} {f(y)}" stroke="#6B6853" stroke-width=".3"/>'
    s += f'<g opacity=".92">{mark("dark", True)}</g>'
    g = D_['core']
    def dim(x1, y1, x2, y2, label, lx, ly, anchor='middle'):
        return (f'<path d="M{x1} {y1}L{x2} {y2}" stroke="{g}" stroke-width=".4"/>'
                f'<circle cx="{x1}" cy="{y1}" r=".7" fill="{g}"/><circle cx="{x2}" cy="{y2}" r=".7" fill="{g}"/>'
                f'<text x="{lx}" y="{ly}" text-anchor="{anchor}" font-size="2.7" font-weight="600" fill="{g}">{label}</text>')
    # 核心半径
    s += dim(50, 50 + 21.5, 67, 50 + 21.5, '17', 58.5, 76)
    s += f'<path d="M50 50V72.5M67 50V72.5" stroke="{g}" stroke-width=".2" stroke-dasharray=".8 .8"/>'
    # 节点中心距
    s += dim(50, 91, 50 + D, 91, '32', 66, 95.3)
    s += f'<path d="M50 67V92M{f(50 + D)} 55.6V92" stroke="{g}" stroke-width=".2" stroke-dasharray=".8 .8"/>'
    # 节点半径
    nx, ny = NODES[0]
    s += dim(nx, ny - 9, nx + FULL['rn'], ny - 9, '5.6', nx + 2.8, ny - 11)
    s += f'<path d="M{f(nx)} {f(ny)}V{f(ny - 10)}M{f(nx + 5.6)} {f(ny)}V{f(ny - 10)}" stroke="{g}" stroke-width=".2" stroke-dasharray=".8 .8"/>'
    # 夹角
    r = 9.5
    ax, ay = 50 + r, 50
    bx, by = 50 + r * math.cos(math.radians(120)), 50 - r * math.sin(math.radians(120))
    s += f'<path d="M{f(50 + 23)} 50 A23 23 0 0 0 {f(50 + 23 * math.cos(math.radians(120)))} {f(50 - 23 * math.sin(math.radians(120)))}" fill="none" stroke="{g}" stroke-width=".4"/>'
    s += f'<text x="63" y="28" font-size="2.7" font-weight="600" fill="{g}">120°</text>'
    # 连线宽
    lx, ly = 50 + 25 * math.cos(math.radians(240)), 50 - 25 * math.sin(math.radians(240))
    s += f'<text x="{f(lx + 5)}" y="{f(ly + 1)}" font-size="2.7" font-weight="600" fill="{g}">3.6</text><path d="M{f(lx + 1.2)} {f(ly + .7)}L{f(lx + 4.3)} {f(ly + .3)}" stroke="{g}" stroke-width=".3"/>'
    # 圆角
    s += f'<text x="5" y="8.5" font-size="2.7" font-weight="600" fill="{g}">R 22.5</text>'
    s += '<text x="2" y="98.2" font-size="2.2" fill="#8A8A80">0</text><text x="94.5" y="98.2" font-size="2.2" fill="#8A8A80">100</text>'
    return svg(s, '-1 -1 102 102', 600, 600, extra='style="display:block"')

spec_rows = [
    ('底板', '边长 100，圆角 22.5', '炭黑渐变 #24241F → #0B0B0A，内侧一圈 #3A3A33 细描边'),
    ('核心', '半径 17，居中', '信号金 #E8C547'),
    ('数字 24', '字号 18.2（字高 13.5），居中', '墨 #16160F，等宽粗体，已转曲'),
    ('节点 × 3', '半径 5.6，中心距 32', '暖白 #F0F0E8'),
    ('方向', '0° / 120° / 240°', '一个节点朝正右，不旋转'),
    ('连线', '宽 3.6，圆头', '底板上 #5A5A50；不带底板时 #8A8A80'),
    ('光晕', '外径 27.9', '信号金从中心 50% 渐隐到 0，只在底板上用'),
]
page(head('02', '标志 · 构造', '所有尺寸都从边长算。', '把应用图标的边长当作 100 个单位。数值取自标志原稿的生成脚本，重画时按下表，不凭目测。') + f'''
<div class="row" style="gap:72px;margin-top:28px;align-items:center">
  <div style="flex:none">{construction()}</div>
  <div style="flex:1">
    <table class="spec"><thead><tr><th>部件</th><th>几何</th><th>颜色</th></tr></thead><tbody>
    {''.join(f'<tr><td>{a}</td><td class="num">{b}</td><td>{c}</td></tr>' for a, b, c in spec_rows)}
    </tbody></table>
    <p class="note" style="margin-top:22px">macOS 图标按系统模板留边：1024 画布里底板占 824。Windows 与 Linux 用满版底板。</p>
  </div>
</div>
''')

# ───────────────────────── 04 家族与尺寸 ─────────────────────────
fam = [
    ('A', '应用图标', icon(170), '带底板和光晕。Dock、安装包、应用商店、GitHub 头像。', 'dark'),
    ('B', '标准符号', sym('dark', True, 170), '不带底板，带 24。单独出现在深色或浅色底上，高度不小于 64 px。', 'dark'),
    ('C', '简化符号', sym('dark', False, 150), '不带 24，节点加大。小于 64 px 时，或者和字标并排时用。', 'dark'),
    ('D', '单色符号', f'<div class="row" style="gap:28px;align-items:center">{mono(104, "#F0F0E8")}</div>', '只有一种颜色。菜单栏、托盘、单色印刷、刻印。', 'dark'),
]
ladder_full = [(128, True), (96, True), (64, True)]
ladder_small = [(48, False), (32, False), (24, False), (16, False)]
page(head('03', '标志 · 家族与尺寸', '四个版本，按场合选一个。') + f'''
<div class="grid4" style="margin-top:36px">
{''.join(f'<div class="card"><div class="stage">{g}</div><div class="tag"><b>{k}</b>{n}</div><p>{d}</p></div>' for k, n, g, d, _ in fam)}
</div>
<div class="ladder">
  <div class="lad-group"><div class="lad-items">{''.join(f'<div class="lad">{icon(s, fu)}<span>{s}</span></div>' for s, fu in ladder_full)}</div><div class="lad-cap"><b>≥ 64 px</b>带 24 的版本</div></div>
  <div class="lad-sep"></div>
  <div class="lad-group"><div class="lad-items">{''.join(f'<div class="lad">{icon(s, fu)}<span>{s}</span></div>' for s, fu in ladder_small)}</div><div class="lad-cap"><b>&lt; 64 px</b>简化版本，24 看不清就不放</div></div>
  <div class="lad-sep"></div>
  <div class="lad-rule"><h4>最小尺寸</h4><p>应用图标 16 px　·　简化符号 12 px　·　横版组合高 16 px</p><p>印刷：符号高不小于 5 mm。</p></div>
</div>
''')

# ───────────────────────── 05 字标与组合 ─────────────────────────
def clearspace():
    inner, vb = lockup_h('dark')
    x, y, w, h = vb; u = SMALL['rc']
    s = (f'<rect x="{f(x - u)}" y="{f(y - u)}" width="{f(w + 2 * u)}" height="{f(h + 2 * u)}" fill="none" stroke="#E8C547" stroke-width=".7" stroke-dasharray="3 3"/>'
         f'<rect x="{f(x)}" y="{f(y)}" width="{f(w)}" height="{f(h)}" fill="none" stroke="#4A4A42" stroke-width=".5"/>' + inner)
    for (cx, cy) in ((x - u / 2, y + h / 2), (x + w + u / 2, y + h / 2)):
        s += f'<text x="{f(cx)}" y="{f(cy + 3.5)}" text-anchor="middle" font-size="10" font-weight="700" fill="#E8C547">x</text>'
    for (cx, cy) in ((x + w / 2, y - u / 2), (x + w / 2, y + h + u / 2)):
        s += f'<text x="{f(cx)}" y="{f(cy + 3.5)}" text-anchor="middle" font-size="10" font-weight="700" fill="#E8C547">x</text>'
    return svg(s, (x - u - 2, y - u - 2, w + 2 * u + 4, h + 2 * u + 4), h=118, extra='style="display:block"')

page(head('04', '字标与组合', '符号在左，名字在右。') + f'''
<div class="grid2" style="margin-top:30px">
  <div class="pn dark" style="height:210px">{lock('dark', 92)}<span class="pn-cap">横版 · 深色底（主用）</span></div>
  <div class="pn light" style="height:210px">{lock('light', 92)}<span class="pn-cap">横版 · 浅色底</span></div>
</div>
<div class="grid4" style="margin-top:20px">
  <div class="pn dark" style="height:250px">{lockv('dark', 180)}<span class="pn-cap">竖版 · 深色底</span></div>
  <div class="pn light" style="height:250px">{lockv('light', 180)}<span class="pn-cap">竖版 · 浅色底</span></div>
  <div class="pn dark" style="height:250px">{clearspace()}<span class="pn-cap">安全空间 x = 核心半径</span></div>
  <div class="pn split" style="height:250px"><div class="half d">{lock('dark', 40, D_['text'])}</div><div class="half l">{lock('light', 40, L_['text'])}</div><span class="pn-cap">中性色字标 · 产品界面内用这个</span></div>
</div>
<div class="cols3" style="margin-top:26px">
  <div><h4>字标</h4><p>Inter Bold，字距 −2.5%，已转成轮廓，不要重新打字。写法固定为 <b>Agent24</b>：A 大写，中间不空格、不换行。</p></div>
  <div><h4>横版比例</h4><p>和字标并排时用简化符号，避免出现两个 24。字高是符号高的一半，间距是符号高的 0.42。</p></div>
  <div><h4>竖版</h4><p>应用图标在上，字标在下，用中性色。用于启动页、关于页、安装窗口这类居中构图。</p></div>
</div>
''')

# ───────────────────────── 06 错误用法 ─────────────────────────
def wrong(inner_svg, cap, bg=''):
    return f'<div class="wrong"><div class="stage" style="{bg}">{inner_svg}<i>✕</i></div><p>{cap}</p></div>'

five = [(50 + D * math.cos(math.radians(a)), 50 - D * math.sin(math.radians(a))) for a in (0, 72, 144, 216, 288)]
w_items = [
    wrong(sym('dark', True, 130, dict(core='#4F8EF7')), '改核心的颜色'),
    wrong(svg(f'<g transform="rotate(38 50 50)">{mark("dark", True)}</g>', '8 8 84 84', h=140), '旋转或镜像'),
    wrong(svg(mark('dark', True, nodes=five), '8 8 84 84', h=140), '增减节点'),
    wrong(svg(f'<g transform="translate(50 50) scale(1.45 .78) translate(-50 -50)">{mark("dark", True)}</g>', '-2 18 110 64', h=96), '拉伸变形'),
    wrong(svg(f'<g filter="url(#ws)" stroke="#fff" stroke-width="1.6">{mark("dark", True)}</g>', vb_of(True, 8), h=140), '加描边、投影、渐变'),
    wrong(svg(mark('dark', True, dict(ink=None)) + '<text x="50" y="55.4" text-anchor="middle" font-size="15" font-weight="800" fill="#17150D">AI</text>', vb_of(True), h=130), '把 24 换成别的字'),
    wrong(sym('dark', True, 130), '放在金色或杂乱的底上', 'background:#E8C547'),
    wrong(svg(mark('dark', False) + '<text x="118" y="64" font-family="Georgia,serif" font-size="40" font-weight="700" fill="#F0F0E8">Agent<tspan fill="#E8C547" dx="6">24</tspan></text>', '26 14 262 72', h=64), '字标换字体、拆色、加空格'),
]
page(head('05', '错误用法', '这八件事不要做。', '标志的任何一处被改动，它就不再是 Agent24 的标志。') + f'''
<svg width="0" height="0" style="position:absolute"><defs><filter id="ws" x="-30%" y="-30%" width="160%" height="160%"><feDropShadow dx="2" dy="4" stdDeviation="2.5" flood-color="#E8C547" flood-opacity=".8"/></filter></defs></svg>
<div class="grid4 wrongs" style="margin-top:34px">{''.join(w_items)}</div>
''')

# ───────────────────────── 07 色彩 ─────────────────────────
def chip(name, hx, tok='', light=False, wide=False):
    fg = '#17150D' if lum(hx) > .35 else '#F0F0E8'
    return (f'<div class="chip{" wide" if wide else ""}" style="background:{hx};color:{fg};{"border:1px solid #DDDDD8;" if light and lum(hx) > .8 else ""}{"border:1px solid #2C2B26;" if (not light) and lum(hx) < .02 else ""}">'
            f'<span>{name}</span><code>{hx.upper()}</code>' + (f'<em>{tok}</em>' if tok else '') + '</div>')

dark_tok = [('背景', '#0B0B0A', '--bg'), ('表面', '#131311', '--surface'), ('表面二', '#161614', '--surface2'), ('边框', '#2C2B26', '--border-strong'),
            ('弱文字', '#8A8A80', '--weak'), ('次文字', '#A8A89E', '--muted'), ('正文', '#F0F0E8', '--text'), ('信号金', '#E8C547', '--accent')]
light_tok = [('背景', '#F4F4EF', '--bg'), ('表面', '#FFFFFF', '--surface'), ('表面二', '#ECECE7', '--surface2'), ('边框', '#C9C9C1', '--border-strong'),
             ('弱文字', '#6B6B65', '--weak'), ('次文字', '#6A6A6A', '--muted'), ('正文', '#1A1A16', '--text'), ('沉金', '#B89A10', '--accent')]
sem = [('成功', '#5FBF7A', '#247A43'), ('警告', '#E0A35A', '#995D16'), ('错误', '#E07A6A', '#B74436')]
cr = lambda a, b: f'{contrast(a, b):.1f} : 1'
page(head('06', '色彩', '炭黑做底，金色只点一处。', '色值全部取自现有界面主题，不新增颜色。深色与浅色两套等价。') + f'''
<div class="row" style="gap:28px;margin-top:30px;align-items:stretch">
  <div class="hero-sw" style="background:#E8C547;color:#17150D"><h3>信号金</h3><code>#E8C547</code><p>RGB 232 197 71</p><p class="use">深色主题的强调色。核心、主要按钮、当前项。</p></div>
  <div class="hero-sw" style="background:#B89A10;color:#17150D"><h3>沉金</h3><code>#B89A10</code><p>RGB 184 154 16</p><p class="use">浅色主题的强调色。同一个角色，压暗以保证对比。</p></div>
  <div class="hero-sw" style="background:#0B0B0A;color:#F0F0E8;border:1px solid #2C2B26"><h3>炭黑</h3><code>#0B0B0A</code><p>RGB 11 11 10</p><p class="use">深色主题的底。带一点暖，不用纯黑。</p></div>
  <div class="hero-sw" style="background:#F0F0E8;color:#1A1A16"><h3>暖白</h3><code>#F0F0E8</code><p>RGB 240 240 232</p><p class="use">深色底上的正文，也是标志节点的颜色。不用纯白。</p></div>
</div>
<div class="row" style="gap:28px;margin-top:22px;align-items:flex-start">
  <div style="flex:1">
    <div class="tok-h">深色主题</div><div class="chips">{''.join(chip(n, h, t) for n, h, t in dark_tok)}</div>
    <div class="tok-h" style="margin-top:16px">浅色主题</div><div class="chips">{''.join(chip(n, h, t, True) for n, h, t in light_tok)}</div>
  </div>
  <div style="width:404px;flex:none">
    <div class="tok-h">状态色（深 / 浅）</div>
    <div class="sem">{''.join(f'<div><i style="background:{d}"></i><i style="background:{l}"></i><span>{n}</span><code>{d} / {l}</code></div>' for n, d, l in sem)}</div>
    <div class="tok-h" style="margin-top:18px">用量</div>
    <div class="ratio"><i style="flex:86;background:#131311;border:1px solid #2C2B26"></i><i style="flex:10;background:#F0F0E8"></i><i style="flex:4;background:#E8C547"></i></div>
    <div class="ratio-cap"><span>底与表面 约 86%</span><span>文字 约 10%</span><span>金 ≤ 4%</span></div>
    <div class="tok-h" style="margin-top:18px">对比度</div>
    <p class="note">金底墨字 {cr('#17150D', '#E8C547')}　·　深底正文 {cr('#F0F0E8', '#131311')}<br>浅底正文 {cr('#1A1A16', '#F4F4EF')}　·　沉金底墨字 {cr('#17150D', '#B89A10')}</p>
  </div>
</div>
''')

# ───────────────────────── 08 字体 ─────────────────────────
scale = [('22 / 700', '页面标题', 22, 700, 'Agent24 总览'), ('16 / 600', '卡片标题', 16, 600, '需要你确认'), ('14 / 600', '强调正文', 14, 600, '默认模型 Qwen3-8B'),
         ('13 / 400', '正文', 13, 400, '确认之前，助理不会执行这项操作。'), ('12 / 400', '辅助说明', 12, 400, '任务的执行结果与当前进度'), ('11 / 600', '分组标签', 11, 600, '主导航 · 已固定 · 系统')]
page(head('07', '字体', '界面用系统字体，名字用 Inter。') + f'''
<div class="row" style="gap:28px;margin-top:34px;align-items:stretch">
  <div class="pn dark typ" style="flex:1.05">
    <div class="tok-h">字标</div>
    {word(84, D_['text'], 'margin:26px 0 22px')}
    <p class="note">Inter Bold · 字距 −2.5% · 已转曲<br>「24」和「Agent」同字体、同颜色、同字重。</p>
    <div class="tok-h" style="margin-top:34px">标志里的 24</div>
    <div class="row" style="gap:22px;align-items:center;margin-top:14px">{svg('<circle cx="50" cy="50" r="17" fill="#E8C547"/>' + num24(), '33 33 34 34', h=84)}<p class="note" style="margin:0">等宽粗体数字。原稿是 Menlo Bold，这里用同源的<br>DejaVu Sans Mono Bold 转曲。只在核心里出现。</p></div>
    <div class="tok-h" style="margin-top:34px">字标的三种颜色</div>
    <div class="wm3"><div style="background:#0B0B0A">{word(22, D_['core'])}</div><div style="background:#0B0B0A">{word(22, D_['text'])}</div><div style="background:#F4F4EF">{word(22, L_['text'])}</div></div>
  </div>
  <div class="pn dark typ" style="flex:1">
    <div class="tok-h">西文与数字</div>
    <div class="spec-latin">Aa Gg 0123456789</div>
    <p class="note">界面：系统字体（macOS 为 SF Pro，Windows 为 Segoe UI）。<br>对外物料：Inter。等宽：ui-monospace / SF Mono / Menlo。</p>
    <div class="tok-h" style="margin-top:30px">中文</div>
    <div class="spec-cjk">全天在线的个人助理</div>
    <p class="note">苹方（PingFang SC）。没有苹方的平台用思源黑体。<br>字重只用 400 / 600 / 700 三档。</p>
    <div class="tok-h" style="margin-top:30px">排在一起</div>
    <div class="sample"><h5>需要你确认</h5><p>助理准备把 3 份合同的甲方信息填进模板。确认之前，它不会执行这项操作。</p><div><b>确认执行</b><span>先看看改了什么</span></div></div>
  </div>
  <div class="pn dark typ" style="flex:1.1">
    <div class="tok-h">界面字号（现有界面在用的六档）</div>
    <div class="scale">{''.join(f'<div><code>{a}</code><span style="font-size:{s}px;font-weight:{w}">{t}</span><em>{b}</em></div>' for a, b, s, w, t in scale)}</div>
    <p class="note" style="margin-top:18px">行高：标题 1.25，正文 1.5。<br>标题与正文之间靠字号和字重区分，不靠颜色。</p>
    <div class="tok-h" style="margin-top:30px">中西文混排</div>
    <ul class="rules" style="margin-top:12px"><li>中文和英文、数字之间留一个空格：<b>Agent24 总览</b>。</li><li>产品名永远写 <b>Agent24</b>，不译成中文，不写全大写。</li><li>中文用全角标点，引号用「」。</li></ul>
  </div>
</div>
''')

# ───────────────────────── 09 辅助图形 ─────────────────────────
big_lat = lattice(880, 520, L=44, seed=5, p=lambda x, y: .16 + .62 * x, theme='dark', gold=(600, 250), ox=600, oy=250)
def dens(p, seed):
    return f'<svg viewBox="0 0 190 120" width="160" height="101" style="display:block;border-radius:8px;background:#131311;border:1px solid #22221F">{lattice(190, 120, L=22, seed=seed, p=lambda x, y: p, node_r=1.6, lw=1)}</svg>'
rel = (lambda: (
    '<svg viewBox="0 0 300 210" width="300" height="210" style="display:block">'
    + ''.join(f'<path d="M150 105L{x} {y}" stroke="#6B6853" stroke-width="3"/>' for x, y in ((240, 105), (105, 27), (105, 183)))
    + ''.join(f'<circle cx="{x}" cy="{y}" r="9" fill="#F0F0E8"/><text x="{tx}" y="{ty}" font-size="13" fill="#A8A89E" text-anchor="{an}">{t}</text>' for x, y, tx, ty, an, t in ((240, 105, 256, 110, 'start', '模型'), (105, 27, 88, 32, 'end', '能力模块'), (105, 183, 88, 188, 'end', '外壳')))
    + '<circle cx="150" cy="105" r="24" fill="#E8C547"/><text x="150" y="110" font-size="13" font-weight="700" fill="#17150D" text-anchor="middle">内核</text></svg>'))()
page(head('08', '辅助图形', '节点网格：把标志铺开。', '网格的每个节点都正好有三条连线、互成 120°，和标志是同一个结构。它是唯一的辅助图形。') + f'''
<div class="row" style="gap:36px;margin-top:28px;align-items:flex-start">
  <div style="flex:none"><svg viewBox="0 0 880 520" width="880" height="520" style="display:block;border-radius:14px;background:#0E0E0D;border:1px solid #22221F">{big_lat}</svg></div>
  <div style="flex:1">
    <ul class="rules">
      <li><b>一个画面最多一个金色节点。</b>它就是这个画面的核心。</li>
      <li><b>连线比节点暗。</b>线宽不超过节点直径的四分之一。</li>
      <li><b>有疏有密。</b>靠近主体的一侧密，靠近文字的一侧疏到没有。</li>
      <li><b>不压文字。</b>正文下面不铺网格。</li>
    </ul>
    <div class="tok-h" style="margin-top:22px">密度三档</div>
    <div class="row" style="gap:10px;margin-top:10px">{dens(.14, 3)}{dens(.4, 4)}{dens(.8, 6)}</div>
    <div class="tok-h" style="margin-top:20px">画关系图也用同一套画法</div>
    <div style="margin-top:2px">{rel}</div>
  </div>
</div>
''')

# ───────────────────────── 10 图标与状态 ─────────────────────────
ICONS = [
    ('总览', '<path d="M4 11l8-7 8 7v8a1 1 0 0 1-1 1h-4v-6h-6v6H5a1 1 0 0 1-1-1z"/>'),
    ('助理', '<path d="M5 5h14a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-8l-4 4v-4H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z"/>'),
    ('设计', '<rect x="4" y="4" width="7" height="7" rx="1"/><rect x="13" y="4" width="7" height="7" rx="1"/><rect x="4" y="13" width="7" height="7" rx="1"/><rect x="13" y="13" width="7" height="7" rx="1"/>'),
    ('知识库', '<path d="M5 17V7a3 3 0 0 1 3-3h11v16H8a3 3 0 0 1-3-3zm0 0a3 3 0 0 1 3-3h11"/>'),
    ('文档', '<path d="M7 3h7l5 5v12a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1z"/><path d="M14 3v5h5M9 13h6M9 17h6"/>'),
    ('能力', '<path d="M9 3v5M15 3v5M7 8h10v3a5 5 0 0 1-10 0zM12 16v5"/>'),
    ('定时', '<circle cx="12" cy="12" r="8"/><path d="M12 8v4l3 2"/>'),
    ('确认', '<circle cx="12" cy="12" r="8"/><path d="M8.5 12l2.5 2.5 4.5-5"/>'),
    ('搜索', '<circle cx="11" cy="11" r="6"/><path d="M16 16l4 4"/>'),
    ('设置', '<path d="M4 7h9M19 7h1M4 17h1M11 17h9"/><circle cx="16" cy="7" r="2.4"/><circle cx="8" cy="17" r="2.4"/>'),
]
def ico(d, s=24, col='currentColor', sw=1.5):
    return f'<svg viewBox="0 0 24 24" width="{s}" height="{s}" fill="none" stroke="{col}" stroke-width="{sw}" stroke-linecap="round" stroke-linejoin="round" style="display:block">{d}</svg>'
states = [
    ('运行中', '内核在线', dict(), '#5FBF7A'),
    ('等你确认', '有操作需要你点头', dict(), '#E8C547'),
    ('已停止', '内核没有运行', dict(core='#5A5A52', node='#5A5A52', link='#33332D'), '#8A8A80'),
    ('出错', '内核启动失败或断开', dict(core='#E07A6A'), '#E07A6A'),
]
page(head('09', '图标与状态', '线条图标，状态看核心。') + f'''
<div class="row" style="gap:36px;margin-top:34px;align-items:stretch">
  <div class="pn dark typ" style="flex:1.25">
    <div class="tok-h">界面图标</div>
    <div class="icons">{''.join(f'<div>{ico(d, 34)}<span>{n}</span></div>' for n, d in ICONS)}</div>
    <div class="cols3" style="margin-top:26px;gap:22px">
      <div><h4>画法</h4><p>24 格，线宽 1.5，圆头圆角，不填充。</p></div>
      <div><h4>颜色</h4><p>跟随文字色。只有当前项用金色。</p></div>
      <div><h4>不用</h4><p>不用 emoji，不用彩色或立体图标。</p></div>
    </div>
    <div class="row" style="gap:14px;margin-top:26px;align-items:center">
      <div class="navdemo"><span class="on">{ico(ICONS[0][1], 18)}总览</span><span>{ico(ICONS[1][1], 18)}助理</span><span>{ico(ICONS[3][1], 18)}知识库</span></div>
      <p class="note" style="margin:0">当前项：金色图标与文字、金色弱底、左侧一道金条。</p>
    </div>
  </div>
  <div class="pn dark typ" style="flex:1">
    <div class="tok-h">运行状态</div>
    <div class="states">{''.join(f'<div>{sym("dark", False, 46, c)}<div><h4><i style="background:{dot}"></i>{n}</h4><p>{d}</p></div></div>' for n, d, c, dot in states)}</div>
    <p class="note" style="margin-top:8px">只在界面内的状态位使用，不当标志用。状态旁边必须有文字。</p>
    <div class="tok-h" style="margin-top:24px">菜单栏与托盘</div>
    <div class="row" style="gap:14px;margin-top:12px">
      <div class="tray l">{mono(17, '#1A1A16')}<span>运行中</span></div>
      <div class="tray d">{mono(17, '#F0F0E8')}<span>运行中</span></div>
      <p class="note" style="margin:0;align-self:center">单色符号，跟随系统明暗。</p>
    </div>
  </div>
</div>
''')

# ───────────────────────── 11 应用 · 产品 ─────────────────────────
nav = [('主导航', [('总览', 0, False), ('助理', 1, True)]), ('已固定', [('设计', 2, False), ('知识库', 3, False), ('文档', 4, False)])]
def window(theme='dark', w=980, h=590):
    t = TH[theme]
    side = ''.join(f'<div class="w-sec">{sec}</div>' + ''.join(f'<div class="w-nav{" on" if on else ""}">{ico(ICONS[i][1], 17)}{n}</div>' for n, i, on in items) for sec, items in nav)
    return f'''<div class="win {theme}" style="width:{w}px;height:{h}px">
  <div class="w-side"><div class="w-lights"><i></i><i></i><i></i></div>
    <div class="w-brand">{lock(theme, 26, TH[theme]['text'])}<small>v0.7.0</small></div>{side}
    <div class="w-foot"><div class="w-nav">{ico(ICONS[5][1], 17)}能力中心</div><div class="w-nav">{ico(ICONS[9][1], 17)}设置</div><div class="w-status"><i></i>后端服务运行中</div></div></div>
  <div class="w-main"><div class="w-top"><span>助理</span><span class="w-pill">Qwen3-8B</span></div>
    <div class="w-hero">{icon(92)}<h2>今天要办什么？</h2><p>直接说要办的事。需要你确认的操作，我会先问你。</p>
      <div class="w-input"><span>把这份合同里的甲方信息填进模板…</span><b>发送</b></div>
      <div class="w-sugg"><span>整理本周的文档</span><span>查一下知识库</span><span>定一个每天 9 点的任务</span></div></div></div></div>'''
dock_others = ['#3B82F6,#1D4ED8', '#F3F4F6,#D1D5DB', '#34D399,#059669', '#F87171,#DC2626', '#A78BFA,#6D28D9']
page(head('10', '应用 · 产品界面', '进了产品，标志退到角落。', '界面里金色留给「下一步该点哪里」。标志只出现在侧栏顶部、欢迎页和系统层。') + f'''
<div class="row" style="gap:32px;margin-top:22px;align-items:flex-start">
  <div style="flex:none">{window('dark', 980, 560)}</div>
  <div style="flex:1">
    <div class="tok-h">Dock</div>
    <div class="dock">{''.join(f'<i style="background:linear-gradient({c})"></i>' for c in dock_others[:2])}<div class="dock-me">{icon(52)}<b></b></div>{''.join(f'<i style="background:linear-gradient({c})"></i>' for c in dock_others[2:4])}</div>
    <div class="tok-h" style="margin-top:22px">菜单栏</div>
    <div class="menubar"><span></span>{mono(15, '#1A1A16')}<em></em><em style="width:20px"></em><b>周六 10:24</b></div>
    <div class="tok-h" style="margin-top:22px">浅色主题的侧栏</div>
    <div class="side-l"><div class="w-brand">{lock('light', 26, L_['text'])}<small>v0.7.0</small></div><div class="w-nav on">{ico(ICONS[1][1], 17)}助理</div><div class="w-nav">{ico(ICONS[3][1], 17)}知识库</div></div>
    <p class="note" style="margin-top:16px">示意图，不是本次的界面改动。</p>
  </div>
</div>
''')

# ───────────────────────── 12 应用 · 对外 ─────────────────────────
soc_lat = lattice(640, 320, L=34, seed=21, p=lambda x, y: max(0, (x - .42) * 1.5), node_r=1.9, lw=1, gold=(500, 160), ox=500, oy=160)
slide_lat = lattice(480, 270, L=30, seed=8, p=lambda x, y: max(0, (x - .5) * 1.5), node_r=1.6, lw=.9, ox=400, oy=135)
readme_lat = lattice(480, 150, L=24, seed=4, p=lambda x, y: 0 if x < .62 else (x - .5) * 1.5, theme='light', node_r=1.4, lw=.8, gold=(410, 75), ox=410, oy=75)
page(head('11', '应用 · 对外物料', '出了产品，网格和标志一起上场。') + f'''
<div class="row" style="gap:28px;margin-top:30px;align-items:flex-start">
  <div style="flex:none">
    <div class="mat" style="width:640px;height:320px;background:#0B0B0A;border:1px solid #22221F"><svg class="bleed" viewBox="0 0 640 320">{soc_lat}</svg>
      <div style="position:absolute;left:44px;top:44px">{lock('dark', 34)}</div>
      <div style="position:absolute;left:44px;bottom:44px"><div style="font-size:34px;font-weight:700;letter-spacing:-.02em;line-height:1.2;color:#F0F0E8">全天在线的<br>个人 AI 助理框架</div><div style="margin-top:12px;font-size:13px;color:#8A8A80">github.com/iDoris-ai/Agent24</div></div></div>
    <div class="mat-cap">GitHub 社交预览图 · 1280 × 640</div>
    <div class="row" style="gap:20px;margin-top:20px">
      <div><div class="mat" style="width:310px;height:150px;background:#F4F4EF;border:1px solid #DDDDD8"><svg class="bleed" viewBox="0 0 480 150" preserveAspectRatio="xMaxYMid slice">{readme_lat}</svg><div style="position:absolute;left:24px;top:50%;transform:translateY(-50%)">{lock('light', 40)}</div></div><div class="mat-cap">README 头图 · 浅色</div></div>
      <div><div class="mat" style="width:310px;height:150px;background:#131311;border:1px solid #22221F;display:flex;align-items:center;justify-content:center;gap:26px">{icon(84)}{icon(48)}{icon(32, False)}{icon(16, False)}</div><div class="mat-cap">头像与网站图标</div></div>
    </div>
  </div>
  <div style="flex:1">
    <div class="mat" style="width:100%;aspect-ratio:16/9;background:#0B0B0A;border:1px solid #22221F"><svg class="bleed" viewBox="0 0 480 270">{slide_lat}</svg>
      <div style="position:absolute;left:36px;top:32px">{lock('dark', 24)}</div>
      <div style="position:absolute;left:36px;bottom:36px"><div style="font-size:12px;font-weight:600;letter-spacing:.08em;color:#E8C547">2026 · 路线图</div><div style="font-size:36px;font-weight:700;letter-spacing:-.02em;line-height:1.2;color:#F0F0E8;margin-top:8px">从会回答，<br>到会办事。</div></div></div>
    <div class="mat-cap">演示文稿封面 · 16 : 9</div>
    <div class="row" style="gap:20px;margin-top:20px">
      <div style="flex:1"><div class="mat dmg"><div class="dmg-bar"><i></i><i></i><i></i><span>Agent24</span></div><div class="dmg-body">{icon(74)}<svg viewBox="0 0 60 20" width="60" height="20"><path d="M4 10h46M42 3l8 7-8 7" fill="none" stroke="#8A8A80" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg><div class="dmg-app"></div></div></div><div class="mat-cap">安装窗口</div></div>
      <div style="flex:none"><div class="mat" style="width:150px;height:150px;border-radius:50%;background:#E8C547;display:flex;align-items:center;justify-content:center">{mono(84, '#17150D')}</div><div class="mat-cap">单色贴纸</div></div>
    </div>
  </div>
</div>
''')

# ───────────────────────── 12 实现示例（V1.1 毛玻璃三栏）─────────────────────────
# 标注点的位置（窗口内的像素坐标），对着生成的页面校过
PTS = dict(home=[(236, 330), (222, 126), (457, 278), (842, 401)], chat=[(222, 246), (447, 68), (258, 146), (845, 241), (874, 178)],
           caps=[(986, 186), (1126, 330), (820, 317), (1066, 258)], settings=[(222, 191), (1022, 283), (1010, 337), (972, 492)],
           about=[(302, 170), (716, 174), (946, 216), (1090, 160)])
def example(name, title, win, notes):
    lis = ''.join(f'<li><i>{n}</i><b>{a}</b>{b}</li>' for n, (a, b) in enumerate(notes, 1))
    page(f'<div class="kicker"><b>12</b>实现示例 · {name} · V1.1</div><h1 class="h1s">{title}</h1>'
         f'<div class="ex"><div style="flex:none">{win}</div><ol class="ex-notes">{lis}</ol></div>')

example('总览', '一屏只有一个实心金色。', mock.home('dark', PTS['home']), [
    ('左右两栏是毛玻璃，中栏实底', '左栏 236 放导航和对话列表，右栏 268 只放真实数据、可收起。macOS 用系统的侧栏材质，别的平台和「减弱透明度」时是实色。'),
    ('当前项是玻璃胶囊', '正文色文字加金色图标，取代原来的金色弱底和左侧金条。它是定位，不算实心金色。'),
    ('实心金色只有一处', '「查看待确认操作」是这一屏唯一的实心金色块。按钮都是胶囊形，卡片圆角仍是 12。'),
    ('状态用状态色', '已完成是绿色，运行中是橙色，失败是红色，旁边都有文字。不拿金色表示状态。'),
])
example('助理 · 对话', '金色留给要你点的那一下。', mock.chat('dark', PTS['chat']), [
    ('胶囊落在打开的对话上', '一次只有一颗胶囊：打开了某个对话时，它在对话列表里，不在「助理」上。'),
    ('用户消息是表面二加细边', '不用金色实心气泡。'),
    ('助理消息不带气泡', '只有文字，头像是简化符号。引用是中性小标签，不用金色。'),
    ('待确认卡片', '金色细边加弱底，逐项列出要改什么。按钮组里只有一个主要按钮。'),
    ('右栏只放真实数据', '对话的概况、任务和操作。确认按钮只在对话里，不放进右栏。'),
])
example('能力中心', '没有主要操作，就不加金色。', mock.caps('dark', PTS['caps']), [
    ('「打开」是描边胶囊', '这一页是用来挑选的，没有唯一的下一步，所以不放金色按钮。'),
    ('没有右栏', '右栏只在总览和助理页出现，别的页面中栏占满。'),
    ('状态标签用中性色', '「内置」「已连接」都是中性标签。只有出问题才上状态色。'),
    ('已固定用正文色', '实心图钉表示已固定，空心表示可固定，不用金色。'),
])
example('设置', '分区在左栏，开关不用金色。', mock.settings('dark', PTS['settings']), [
    ('设置分区放在左栏', '进入设置后左栏换成分区列表，当前分区同样是玻璃胶囊，取代页内的标签。'),
    ('开关的开启态用正文色', '一页里会有很多开关，都用金色就没有重点了。'),
    ('危险操作用错误色描边', '「卸载」是错误色描边胶囊，不是实心。'),
    ('步进器与选择框', '圆形加减键、胶囊选择框，数字用等宽数字，宽度不跳。'),
])
example('关于', '她是出处，不是标志。', mock.about('dark', PTS['about']), [
    ('先是 Agent24 自己', '应用图标、正文色字标、版本号。标志位永远是 Agent24 的标志。'),
    ('像素小人只在这里出现', '她是 iDoris 的角色，表示这个应用出自哪里。按像素网格的整数倍放大，不缩成模糊的小图。'),
    ('口号用 iDoris 的原文', '口号和官网链接跟在她旁边。链接用正文色加下划线，不用金色。'),
    ('她的橙色留在这张卡片里', '橙色是 iDoris 的颜色，不进 Agent24 的色板，别的页面不用。'),
])
light_notes = [
    ('同一套结构，只换变量', '背景换暖白、表面换纯白、强调换沉金；玻璃换成浅色的半透明，布局和组件一处不改。'),
    ('沉金不做小字', '沉金压在白底上对比度不够。当前项的文字用正文色，沉金只做图标和按钮底。'),
    ('主要按钮', '沉金底、墨色字，对比度 6.7 : 1。一屏仍然只有一个。'),
    ('标志换浅色底版本', '核心沉金、节点墨色。开关的开启态换成墨色。'),
]
page('<div class="kicker"><b>12</b>实现示例 · 浅色主题</div><h1 class="h1s">浅色主题：换变量，不换结构。</h1>'
     f'<div class="ex-row" style="margin-top:30px">{mock.scaled(mock.home("light"), .62)}{mock.scaled(mock.chat("light"), .62)}</div>'
     '<div class="ex-cols" style="margin-top:40px"><ol class="ex-notes">' + ''.join(f'<li><i>{n}</i><b>{a}</b>{b}</li>' for n, (a, b) in enumerate(light_notes, 1)) + '</ol></div>')

# ───────────────────────── 13 资产与落地 ─────────────────────────
files = [
    ('agent24-icon.svg', '应用图标（带 24）'), ('agent24-icon-small.svg', '应用图标，48 px 及以下'),
    ('agent24-symbol-dark.svg / -light.svg', '标准符号，深色底 / 浅色底'), ('agent24-symbol-small-dark.svg / -light.svg', '简化符号'),
    ('agent24-symbol-mono.svg', '单色符号（currentColor）'), ('agent24-lockup-dark.svg / -light.svg', '横版组合'),
    ('agent24-lockup-vertical-dark.svg / -light.svg', '竖版组合'), ('agent24-wordmark.svg', '字标（currentColor）'),
    ('agent24-readme-dark.svg / -light.svg', 'README 头图'), ('agent24-social-preview.svg / .png', 'GitHub 社交预览图，1280 × 640'),
]
todo = [
    ('社交预览图', 'agent24-social-preview.png', '文件已出，要仓库管理员在 Settings 里上传'),
    ('真机验收', 'Windows / Linux 托盘', '图和选择已做，要在真机任务栏上看一眼'),
]
page(head('13', '资产与落地', '文件在这里，界面已按它改了第一批。', '规范已确认，新老页面都按它来。标志、图标、三个平台的托盘、README 头图、全部页面已经落地，下表是还剩的两件。') + f'''
<div class="row" style="gap:40px;margin-top:30px;align-items:flex-start">
  <div style="flex:1">
    <div class="tok-h">资产 · docs/design/vi/assets/</div>
    <table class="spec files tight"><tbody>{''.join(f'<tr><td><code>{a}</code></td><td>{b}</td></tr>' for a, b in files)}</tbody></table>
  </div>
  <div style="flex:1.05">
    <div class="tok-h">还没落地</div>
    <table class="spec tight"><tbody>{''.join(f'<tr><td>{a}</td><td><code>{b}</code></td><td>{c}</td></tr>' for a, b, c in todo)}</tbody></table>
    <div class="tok-h" style="margin-top:20px">已定与待定</div>
    <ul class="rules">
      <li><b>像素女孩（已定）。</b>她是 iDoris 的角色，不是 Agent24 的标志。标志位全部换成新标志；她和口号、官网链接一起放在「关于」页。</li>
      <li><b>口号原文（待定）。</b>示例里写的「AI Native」是占位，正式文案等 jason 给。</li>
      <li><b>数字字体（已定）。</b>原稿在 ab/brand 分支上，「24」是 Menlo Bold。规范用同源的开源字体 DejaVu Sans Mono Bold 转曲，几何也改成取原稿数值。</li>
    </ul>
  </div>
</div>
''')

# ───────────────────────── 输出 ─────────────────────────
CSS = open(HERE + '/vi.css').read() + open(HERE + '/mock.css').read()
fonts = ''.join(f"@font-face{{font-family:'Inter VI';font-weight:{w};src:url(data:font/ttf;base64,{b}) format('truetype')}}" for w, b in INTER.items())
n = len(PAGES)
body = ''
for i, (cls, _, html) in enumerate(PAGES, 1):
    foot = '' if cls == 'cover' else f'<div class="foot"><span>Agent24 视觉识别规范 · V1.0</span><span>{i:02d} / {n:02d}</span></div>'
    body += f'<section class="page {cls}" id="p{i}">{html}{foot}</section>\n'
doc = f'''<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Agent24 视觉识别规范 V1.0</title>
<style>{fonts}{CSS}</style></head><body>
<svg width="0" height="0" style="position:absolute"><defs>{icon_defs()}</defs></svg>
{body}<script>
const q=new URLSearchParams(location.search).get('p');
if(q){{document.body.classList.add('single');document.querySelectorAll('.page').forEach(p=>{{if(p.id!=='p'+q)p.remove()}})}}
else{{const fit=()=>{{document.body.style.zoom=Math.min(1,(innerWidth-48)/1600)}};if(!matchMedia('print').matches){{fit();addEventListener('resize',fit)}}
addEventListener('beforeprint',()=>document.body.style.zoom=1);addEventListener('afterprint',fit)}}
</script></body></html>
'''
open(OUT + '/index.html', 'w').write(doc)
print('pages', n, 'bytes', len(doc))
