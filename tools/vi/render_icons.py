#!/usr/bin/env python3
"""把 VI 的标志矢量文件渲染成桌面端要用的位图。

在仓库根目录运行（macOS）：

    python3 tools/vi/render_icons.py

写出 apps/desktop/assets/ 下的 icon.icns、icon.png、trayTemplate.png、
trayTemplate@2x.png（macOS），trayLight*.png、trayDark*.png（Windows）、trayLinux.png 和 brand-source.json，以及 docs/design/vi/assets/ 下的
GitHub 社交预览图 agent24-social-preview.png（1280 × 640，矢量稿由 build_vi.py 生成）（记下所用 SVG 的 sha256，测试据此
发现「改了 SVG 却没重新渲染」）。

需要一个 Chromium 的 headless shell 来渲染透明底 PNG：默认找 Playwright
缓存里的 chrome-headless-shell，也可以用环境变量 A24_HEADLESS_SHELL 指定。
缩放和打包用系统自带的 sips、iconutil。
"""
import glob
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), '..', '..'))
VI = 'docs/design/vi/assets'
OUT = os.path.join(ROOT, 'apps/desktop/assets')
ICON, ICON_SMALL, MONO = f'{VI}/agent24-icon.svg', f'{VI}/agent24-icon-small.svg', f'{VI}/agent24-symbol-mono.svg'
SOCIAL = f'{VI}/agent24-social-preview.svg'
# VI：48 px 及以下用不带 24 的小尺寸版。
SMALL_MAX = 48
# VI：macOS 图标按系统模板留边，1024 画布里底板占 824。
MAC_CANVAS, MAC_PLATE = 1024, 824


def shell():
    found = os.environ.get('A24_HEADLESS_SHELL') or next(iter(sorted(glob.glob(
        os.path.expanduser('~/Library/Caches/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell')), reverse=True)), None)
    if not found or not os.path.exists(found):
        sys.exit('找不到 chrome-headless-shell：装 Playwright 的 Chromium，或设 A24_HEADLESS_SHELL')
    return found


def shot(tmp, name, body, px, h=None):
    """把一段 HTML 渲染成 px × px（或 px × h）的透明底 PNG。"""
    h = h or px
    page = os.path.join(tmp, name + '.html')
    out = os.path.join(tmp, name + '.png')
    with open(page, 'w') as f:
        f.write(f'<html><body style="margin:0;width:{px}px;height:{h}px;overflow:hidden;background:transparent">{body}</body></html>')
    subprocess.run([shell(), '--disable-gpu', '--hide-scrollbars', '--force-device-scale-factor=1',
                    '--default-background-color=00000000', f'--window-size={px},{h}',
                    f'--screenshot={out}', 'file://' + page], check=True, capture_output=True)
    return out


# 托盘符号的颜色：文件名里的 Light / Dark 指符号本身的明暗（VI 的正文色），不是底色。
TRAY_COLORS = {'light': '#F0F0E8', 'dark': '#1A1A16'}


def mono_svg(mono, px, color=None):
    """单色符号放进 px 高的画布；color 为空时保持黑色（模板图由系统上色）。"""
    svg = mono.replace('height="64"', f'height="{px}" style="display:block;margin:0 auto"', 1)
    return svg.replace('color="#000"', f'color="{color}"', 1) if color else svg


def img(src, size, offset=0):
    return f'<img src="file://{os.path.join(ROOT, src)}" style="display:block;width:{size}px;height:{size}px;margin:{offset}px">'


def scaled(src, px, dst):
    subprocess.run(['sips', '-z', str(px), str(px), src, '--out', dst], check=True, capture_output=True)


def main():
    os.makedirs(OUT, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        pad = (MAC_CANVAS - MAC_PLATE) // 2
        mac = {False: shot(tmp, 'mac', img(ICON, MAC_PLATE, pad), MAC_CANVAS),
               True: shot(tmp, 'mac-small', img(ICON_SMALL, MAC_PLATE, pad), MAC_CANVAS)}
        iconset = os.path.join(tmp, 'icon.iconset')
        os.makedirs(iconset)
        for pt in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                px = pt * scale
                scaled(mac[px <= SMALL_MAX], px, os.path.join(iconset, f'icon_{pt}x{pt}{"@2x" if scale == 2 else ""}.png'))
        subprocess.run(['iconutil', '-c', 'icns', iconset, '-o', os.path.join(OUT, 'icon.icns')], check=True)
        # Windows / Linux 和开发时的 Dock：满版底板。
        shutil.move(shot(tmp, 'full', img(ICON, 1024), 1024), os.path.join(OUT, 'icon.png'))
        # 菜单栏模板图：单色符号，系统按明暗自己上色。符号高 16 pt，画布 16 × 16。
        mono = open(os.path.join(ROOT, MONO)).read()
        for scale, name in ((1, 'trayTemplate.png'), (2, 'trayTemplate@2x.png')):
            px = 16 * scale
            shutil.move(shot(tmp, f'tray{scale}', mono_svg(mono, px), px), os.path.join(OUT, name))
        # Windows / Linux 托盘（FU-322）：同一个单色符号，没有模板图，自己按底色上色。
        # Windows 按任务栏明暗二选一（main/tray-icon.ts 读注册表）：深色任务栏用暖白，浅色任务栏用墨色；
        # 16 px 一档，另出 @1.5x、@2x 给高分屏。Linux 只有一张 32 px 的暖白版（常见面板是深色）。
        for color, base in ((TRAY_COLORS['light'], 'trayLight'), (TRAY_COLORS['dark'], 'trayDark')):
            for scale, suffix in ((1, ''), (1.5, '@1.5x'), (2, '@2x')):
                px = int(16 * scale)
                shutil.move(shot(tmp, f'{base}{scale}', mono_svg(mono, px, color), px), os.path.join(OUT, f'{base}{suffix}.png'))
        shutil.move(shot(tmp, 'trayLinux', mono_svg(mono, 32, TRAY_COLORS['light']), 32), os.path.join(OUT, 'trayLinux.png'))
        # GitHub 社交预览图（FU-321）：上传要仓库管理员在 Settings 里操作，这里只出文件。
        social = f'<img src="file://{os.path.join(ROOT, SOCIAL)}" style="display:block;width:1280px;height:640px">'
        shutil.move(shot(tmp, 'social', social, 1280, 640), os.path.join(ROOT, SOCIAL[:-4] + '.png'))
    sources = {p: hashlib.sha256(open(os.path.join(ROOT, p), 'rb').read()).hexdigest() for p in sorted((ICON, ICON_SMALL, MONO))}
    with open(os.path.join(OUT, 'brand-source.json'), 'w') as f:
        json.dump({'generator': 'tools/vi/render_icons.py', 'sources': sources}, f, indent=2)
        f.write('\n')
    print('已写出', OUT)


if __name__ == '__main__':
    main()
