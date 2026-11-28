# Agent24 VI v0.2 —— 标志几何与公共图形（几何从定稿位图 D1 量取，边长 = 100）
import json, math, os, random

HERE = os.path.dirname(os.path.abspath(__file__))
# glyphs.json：「24」取自 Open Sans Bold，「Agent24」取自 Inter Bold（字距 -2.5%），都已转成轮廓
G = json.load(open(HERE + '/glyphs.json'))

D = 32.2                      # 节点中心到核心中心
ANG = (0, 120, 240)
NODES = [(50 + D * math.cos(math.radians(a)), 50 - D * math.sin(math.radians(a))) for a in ANG]
FULL = dict(rc=17.0, rn=5.6, lw=3.9)      # 标准符号（带 24）
SMALL = dict(rc=14.6, rn=7.3, lw=4.7)     # 简化符号（不带 24）
TH = {
    'dark': dict(core='#E8C547', node='#F0F0E8', link='#6B6853', ink='#17150D', text='#F0F0E8'),
    'light': dict(core='#B89A10', node='#1A1A16', link='#A3A398', ink='#17150D', text='#1A1A16'),
}


def f(v):
    return ('%.2f' % v).rstrip('0').rstrip('.')


def num24(cx=50, cy=50, h=13.8, fill='#17150D'):
    x0, y0, x1, y1 = G['num24']['bounds']
    s = h / (-y0)
    return (f'<path transform="translate({f(cx - s * (x0 + x1) / 2)} {f(cy + h / 2)}) scale({s:.5f})" '
            f'd="{G["num24"]["d"]}" fill="{fill}"/>')


def wordmark(x, baseline, cap, fill):
    """Inter Bold 转曲的 Agent24；返回 (svg, 宽度)。"""
    x0, y0, x1, y1 = G['wordmark']['bounds']
    s = cap / 1490.0
    return (f'<path transform="translate({f(x - x0 * s)} {f(baseline)}) scale({s:.5f})" '
            f'd="{G["wordmark"]["d"]}" fill="{fill}"/>'), (x1 - x0) * s


def mark(theme='dark', full=True, colors=None, nodes=NODES, geo=None):
    t = dict(TH[theme]); t.update(colors or {})
    g = geo or (FULL if full else SMALL)
    s = ''.join(f'<line x1="50" y1="50" x2="{f(x)}" y2="{f(y)}" stroke="{t["link"]}" stroke-width="{g["lw"]}"/>' for x, y in nodes)
    s += ''.join(f'<circle cx="{f(x)}" cy="{f(y)}" r="{g["rn"]}" fill="{t["node"]}"/>' for x, y in nodes)
    s += f'<circle cx="50" cy="50" r="{g["rc"]}" fill="{t["core"]}"/>'
    if full and t.get('ink'):
        s += num24(fill=t['ink'])
    return s


def bbox(full=True):
    g = FULL if full else SMALL
    xs = [x for x, _ in NODES]; ys = [y for _, y in NODES]
    return (min(min(xs) - g['rn'], 50 - g['rc']), min(ys) - g['rn'], max(xs) + g['rn'], max(ys) + g['rn'])


def vb_of(full=True, pad=0.0):
    x0, y0, x1, y1 = bbox(full)
    return f'{f(x0 - pad)} {f(y0 - pad)} {f(x1 - x0 + 2 * pad)} {f(y1 - y0 + 2 * pad)}'


ICON_DEFS = ('<linearGradient id="{p}bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#24241F"/>'
             '<stop offset="1" stop-color="#0C0C0B"/></linearGradient>'
             '<radialGradient id="{p}glow" gradientUnits="userSpaceOnUse" cx="50" cy="50" r="{r}">'
             '<stop offset="{o}" stop-color="#E8C547" stop-opacity=".24"/><stop offset="1" stop-color="#E8C547" stop-opacity="0"/></radialGradient>')


def icon_body(p='a24', full=True):
    g = 'glow' if full else 'glows'
    return (f'<rect width="100" height="100" rx="22.5" fill="url(#{p}bg)"/>'
            f'<circle cx="50" cy="50" r="{27 if full else 24}" fill="url(#{p}{g})"/>' + mark('dark', full))


def icon_defs(p='a24'):
    return (ICON_DEFS.format(p=p, r=27, o=.6)
            + f'<radialGradient id="{p}glows" gradientUnits="userSpaceOnUse" cx="50" cy="50" r="24">'
              '<stop offset=".58" stop-color="#E8C547" stop-opacity=".24"/><stop offset="1" stop-color="#E8C547" stop-opacity="0"/></radialGradient>')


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
