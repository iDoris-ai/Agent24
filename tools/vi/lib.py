# Agent24 VI —— 标志几何与公共图形。
# 几何取自标志原稿（origin/ab/brand 的 docs/brand/src/gen-svg.py，VI-05「菌丝节点」）：
# 原稿画在 1024 画布、824 底板上；这里把底板边长换算成 100 个单位（除以 8.24）。
import json, math, os, random

HERE = os.path.dirname(os.path.abspath(__file__))
# glyphs.json：「24」取自 DejaVu Sans Mono Bold（原稿是 Menlo Bold，两者同源），字距 -8/150 em；
# 「Agent24」取自 Inter Bold（字距 -2.5%）。都已转成轮廓
G = json.load(open(HERE + '/glyphs.json'))

U = 8.24                      # 原稿像素 / 单位
ANG = (0, 120, 240)


def _pts(d):
    return [(50 + d * math.cos(math.radians(a)), 50 - d * math.sin(math.radians(a))) for a in ANG]


# 原稿数值（括号里是 gen-svg.py 的参数）
FULL = dict(rc=140 / U, rn=46 / U, lw=30 / U, d=264 / U)            # 标准符号，带 24（app-icon）
ICON_SMALL = dict(rc=112 / U, rn=64 / U, lw=46 / U, d=258 / U)      # 小尺寸应用图标，不带 24（app-icon-small）
_K = (264 / U) / 92                                                 # 主标原稿画在 256 画布上，伸出 92
SMALL = dict(rc=38 * _K, rn=20 * _K, lw=14 * _K, d=92 * _K)         # 简化符号（mark-dark / mark-light）
_T = (264 / U) / 11                                                 # 托盘原稿画在 32 画布上，伸出 11
MONO = dict(rc=4.6 * _T, rn=2.8 * _T, lw=2.2 * _T, d=11 * _T)       # 单色符号（tray-template），连线 55%
for _g in (FULL, ICON_SMALL, SMALL, MONO):
    for _k in _g:
        _g[_k] = round(_g[_k], 2)
D = FULL['d']                 # 节点中心到核心中心
NODES = _pts(D)
EM = round(150 / U, 3)        # 数字字号
BASELINE = round((566 - 100) / U, 3)
TH = {
    'dark': dict(core='#E8C547', node='#F0F0E8', link='#8A8A80', ink='#16160F', text='#F0F0E8'),
    'light': dict(core='#B89A10', node='#1A1A16', link='#888880', ink='#16160F', text='#1A1A16'),
}
LINK_ON_PLATE = {True: '#5A5A50', False: '#6A6A60'}   # 底板上的连线：带 24 的图标 / 小尺寸图标


def f(v):
    return ('%.2f' % v).rstrip('0').rstrip('.')


def num24(cx=50, baseline=BASELINE, em=EM, fill='#16160F'):
    x0, y0, x1, y1 = G['num24']['bounds']
    s = em / G['num24']['upm']
    return (f'<path transform="translate({f(cx - s * (x0 + x1) / 2)} {f(baseline)}) scale({s:.5f})" '
            f'd="{G["num24"]["d"]}" fill="{fill}"/>')


DIGIT_H = round(-G['num24']['bounds'][1] * EM / G['num24']['upm'], 2)


def wordmark(x, baseline, cap, fill):
    """Inter Bold 转曲的 Agent24；返回 (svg, 宽度)。"""
    x0, y0, x1, y1 = G['wordmark']['bounds']
    s = cap / 1490.0
    return (f'<path transform="translate({f(x - x0 * s)} {f(baseline)}) scale({s:.5f})" '
            f'd="{G["wordmark"]["d"]}" fill="{fill}"/>'), (x1 - x0) * s


def mark(theme='dark', full=True, colors=None, nodes=None, geo=None, link_opacity=None):
    t = dict(TH[theme]); t.update(colors or {})
    g = geo or (FULL if full else SMALL)
    nodes = nodes or _pts(g['d'])
    op = f' stroke-opacity="{link_opacity}"' if link_opacity else ''
    s = ''.join(f'<line x1="50" y1="50" x2="{f(x)}" y2="{f(y)}" stroke="{t["link"]}" stroke-width="{g["lw"]}" stroke-linecap="round"{op}/>' for x, y in nodes)
    s += ''.join(f'<circle cx="{f(x)}" cy="{f(y)}" r="{g["rn"]}" fill="{t["node"]}"/>' for x, y in nodes)
    s += f'<circle cx="50" cy="50" r="{g["rc"]}" fill="{t["core"]}"/>'
    if full and t.get('ink'):
        s += num24(fill=t['ink'])
    return s


def bbox(full=True, geo=None):
    g = geo or (FULL if full else SMALL)
    pts = _pts(g['d']); xs = [x for x, _ in pts]; ys = [y for _, y in pts]
    return (min(min(xs) - g['rn'], 50 - g['rc']), min(ys) - g['rn'], max(xs) + g['rn'], max(ys) + g['rn'])


def vb_of(full=True, pad=0.0, geo=None):
    x0, y0, x1, y1 = bbox(full, geo)
    return f'{f(x0 - pad)} {f(y0 - pad)} {f(x1 - x0 + 2 * pad)} {f(y1 - y0 + 2 * pad)}'


PLATE_RX = round(185 / U, 2)                       # 底板圆角
GLOW_R = {True: round(230 / U, 2), False: round(190 / U, 2)}
_GLOW = ('<radialGradient id="{p}{n}" gradientUnits="userSpaceOnUse" cx="50" cy="50" r="{r}">'
         '<stop offset="0" stop-color="#E8C547" stop-opacity=".5"/><stop offset="1" stop-color="#E8C547" stop-opacity="0"/></radialGradient>')


def icon_body(p='a24', full=True):
    # 顺序同原稿：底板、内描边、连线、节点、光晕、核心、数字
    geo = FULL if full else ICON_SMALL
    t = dict(TH['dark'], link=LINK_ON_PLATE[full])
    pts = _pts(geo['d'])
    s = (f'<rect width="100" height="100" rx="{PLATE_RX}" fill="url(#{p}bg)"/>'
         f'<rect x=".12" y=".12" width="99.76" height="99.76" rx="{round(184 / U, 2)}" fill="none" stroke="#3A3A33" stroke-width=".24"/>')
    s += ''.join(f'<line x1="50" y1="50" x2="{f(x)}" y2="{f(y)}" stroke="{t["link"]}" stroke-width="{geo["lw"]}" stroke-linecap="round"/>' for x, y in pts)
    s += ''.join(f'<circle cx="{f(x)}" cy="{f(y)}" r="{geo["rn"]}" fill="{t["node"]}"/>' for x, y in pts)
    s += f'<circle cx="50" cy="50" r="{GLOW_R[full]}" fill="url(#{p}{"glow" if full else "glows"})"/>'
    s += f'<circle cx="50" cy="50" r="{geo["rc"]}" fill="{t["core"]}"/>'
    return s + (num24(fill=t['ink']) if full else '')


def icon_defs(p='a24'):
    return (f'<linearGradient id="{p}bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#24241F"/>'
            '<stop offset="1" stop-color="#0B0B0A"/></linearGradient>'
            + _GLOW.format(p=p, n='glow', r=GLOW_R[True]) + _GLOW.format(p=p, n='glows', r=GLOW_R[False]))


def lockup_h(theme='dark', wm=None):
    """横版：简化符号 + 字标。字高 = 符号高的 1/2，间距 = 符号高的 0.42。"""
    x0, y0, x1, y1 = bbox(False)
    H = y1 - y0; cap = H * 0.5; gap = H * 0.42
    w, ww = wordmark(x1 + gap, 50 + cap / 2, cap, wm or TH[theme]['core'])
    return mark(theme, False) + w, (x0, y0, x1 + gap + ww - x0, H)


def lockup_v(theme='dark', p='a24'):
    """竖版：应用图标 + 字标（中性色）。"""
    cap = 15.0; s = cap / 1490.0
    ww = (G['wordmark']['bounds'][2] - G['wordmark']['bounds'][0]) * s
    w, _ = wordmark(50 - ww / 2, 100 + 15 + cap, cap, TH[theme]['text'])
    return icon_body(p) + w, (0, 0, 100, 100 + 15 + cap + 5)


def svg(inner, vb, w=None, h=None, extra='', defs=''):
    if isinstance(vb, tuple):
        vb = ' '.join(f(v) for v in vb)
    a = (f' width="{w}"' if w else '') + (f' height="{h}"' if h else '')
    d = f'<defs>{defs}</defs>' if defs else ''
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{vb}"{a} {extra}>{d}{inner}</svg>'


def lattice(w, h, L=46, seed=7, p=lambda x, y: .5, theme='dark', gold=None, node_r=2.4, lw=1.2, ox=0.0, oy=0.0):
    """蜂窝网格：每个节点三条连线、互成 120°，与标志同构。"""
    rng = random.Random(seed)
    col = {'dark': ('#34342E', '#8A8A80', '#F0F0E8'), 'light': ('#CFCFC7', '#9A9A90', '#1A1A16')}[theme]
    a1 = (1.5 * L, math.sqrt(3) / 2 * L); a2 = (1.5 * L, -math.sqrt(3) / 2 * L)
    N = int(max(w, h) / L) + 4
    edges = []; nodes = {}
    for i in range(-N, N):
        for j in range(-N, N):
            ax = i * a1[0] + j * a2[0] + ox; ay = i * a1[1] + j * a2[1] + oy
            if not (-L <= ax <= w + L and -L <= ay <= h + L):
                continue
            for a in ANG:
                bx = ax + L * math.cos(math.radians(a)); by = ay - L * math.sin(math.radians(a))
                if rng.random() < p((ax + bx) / 2 / w, (ay + by) / 2 / h):
                    edges.append((ax, ay, bx, by))
                    for q in ((ax, ay), (bx, by)):
                        nodes.setdefault((round(q[0], 1), round(q[1], 1)), rng.random())
    s = f'<g stroke="{col[0]}" stroke-width="{lw}" stroke-linecap="round">'
    s += ''.join(f'<path d="M{f(a)} {f(b)}L{f(c)} {f(d)}"/>' for a, b, c, d in edges) + '</g>'
    gk = None
    if gold and nodes:
        gk = min(nodes, key=lambda k: (k[0] - gold[0]) ** 2 + (k[1] - gold[1]) ** 2)
    for (x, y), r in nodes.items():
        if (x, y) == gk:
            continue
        big = r > .86
        s += f'<circle cx="{f(x)}" cy="{f(y)}" r="{f(node_r * (1.6 if big else 1))}" fill="{col[2] if big else col[1]}"/>'
    if gk:
        c = TH[theme]['core']
        s += (f'<circle cx="{f(gk[0])}" cy="{f(gk[1])}" r="{f(node_r * 7)}" fill="{c}" opacity=".10"/>'
              f'<circle cx="{f(gk[0])}" cy="{f(gk[1])}" r="{f(node_r * 4.4)}" fill="{c}" opacity=".16"/>'
              f'<circle cx="{f(gk[0])}" cy="{f(gk[1])}" r="{f(node_r * 2.6)}" fill="{c}"/>')
    return s


def lum(hx):
    hx = hx.lstrip('#'); r, g, b = (int(hx[i:i + 2], 16) / 255 for i in (0, 2, 4))
    k = lambda c: c / 12.92 if c <= .03928 else ((c + .055) / 1.055) ** 2.4
    return .2126 * k(r) + .7152 * k(g) + .0722 * k(b)


def contrast(a, b):
    x, y = sorted((lum(a), lum(b)), reverse=True)
    return (x + .05) / (y + .05)
