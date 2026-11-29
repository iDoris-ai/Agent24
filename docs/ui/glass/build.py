#!/usr/bin/env python3
"""生成毛玻璃三栏效果图 docs/ui/glass/index.html。仓库根目录运行：python3 docs/ui/glass/build.py"""
import os, re, sys
HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, '../../..'))
sys.dont_write_bytecode = True
sys.path.insert(0, os.path.join(ROOT, 'tools/vi'))
os.chdir(os.path.join(ROOT, 'tools/vi'))
from mock import I  # noqa: E402

I = dict(I, panel='<rect x="4" y="5" width="16" height="14" rx="2"/><path d="M14 5v14"/>', back='<path d="M14 6l-6 6 6 6"/>',
         edit='<path d="M5 19h4L19 9l-4-4L5 15z"/>', folder='<path d="M4 7a1 1 0 0 1 1-1h4l2 2h8a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1z"/>',
         trash='<path d="M5 7h14M10 7V5h4v2M7 7l1 12h8l1-12"/>', term='<rect x="4" y="5" width="16" height="14" rx="2"/><path d="M8 10l2 2-2 2M12 15h4"/>')


def ic(n, s=16):
    return f'<svg class="ic" viewBox="0 0 24 24" width="{s}" height="{s}" aria-hidden="true">{I[n]}</svg>'


def asset(name):
    return re.search(r'<svg[^>]*viewBox="([^"]+)"[^>]*>(.*)</svg>', open(f'{ROOT}/docs/design/vi/assets/{name}').read(), re.S).groups()


vb, body = asset('agent24-symbol-small-dark.svg')
for a, b in (('#8A8A80', 'var(--weak)'), ('#F0F0E8', 'var(--text)'), ('#E8C547', 'var(--accent)')):
    body = body.replace(a, b)
wvb, wbody = asset('agent24-wordmark.svg')
MARK = f'<svg class="mark" viewBox="{vb}" aria-hidden="true">{body}</svg>'
WORD = f'<svg class="word" viewBox="{wvb}" fill="currentColor" role="img" aria-label="Agent24">{wbody}</svg>'
LIGHTS = '<div class="lights" aria-hidden="true"><i></i><i></i><i></i></div>'


def row(icon, label, go='', on=False, badge=''):
    g = f' data-go="{go}"' if go else ''
    return f'<button class="row{" on" if on else ""}"{g}>{ic(icon)}<span>{label}</span>{f"<em>{badge}</em>" if badge else ""}</button>'


def sub(label, on=False, dot=''):
    return f'<button class="row sub{" on" if on else ""}" data-go="chat"><i class="dot {dot}"></i><span>{label}</span></button>'


def left(active):
    return f'''<aside class="left glass">{LIGHTS}<div class="brand">{MARK}{WORD}</div>
<div class="search">{ic('search', 14)}<span>搜索对话</span></div>
<nav>{row('home', '总览', 'home', active == 'home')}{row('chat', '助理', 'chat', False, '1')}
<h6>最近</h6>{sub('供应商合同改动', active == 'chat', 'wait')}{sub('汇总本周进展', dot='run')}{sub('导入项目资料')}
<h6>已固定</h6>{row('grid', '设计')}{row('book', '知识库')}{row('doc', '文档')}</nav>
<div class="foot">{row('plug', '能力中心')}{row('sliders', '设置', 'settings')}<p><i class="dot ok"></i>后端服务运行中 :8421</p></div></aside>'''


def top(title, sub_='', panel=True):
    b = f'<button class="tool" data-panel title="显示或隐藏右栏">{ic("panel")}</button>' if panel else ''
    return f'<header class="top"><b>{title}</b>{f"<small>{sub_}</small>" if sub_ else ""}<span class="grow"></span><button class="tool" data-theme title="切换主题">{ic("moon")}</button>{b}</header>'


def right(title, *secs):
    return f'<aside class="right glass"><header class="top"><b>{title}</b></header><div class="scroll">' + ''.join(
        f'<section><h6>{h}</h6>{b}</section>' for h, b in secs) + '</div></aside>'


def facts(*rows):
    return '<dl>' + ''.join(f'<div><dt>{k}</dt><dd>{v}</dd></div>' for k, v in rows) + '</dl>'


def item(icon, t, s, tag=''):
    return f'<div class="item">{ic(icon)}<div><b>{t}</b><small>{s}</small></div>{tag}</div>'


HOME = left('home') + f'''<main>{top('总览')}<div class="page"><h1>总览</h1><p class="lead">需要你确认的操作和最近任务。</p>
<section class="card hot"><h2>需要你确认 <em>1</em></h2><p>改写《供应商合同》的 3 段，保存到原文件，成为新版本 2。</p><small>来自助理 · 供应商合同改动 · 今天 10:24</small>
<div class="btns"><button class="btn pri" data-go="chat">打开对话查看</button></div></section>
<section class="card"><h2>最近活动</h2>{item('doc', '提取合同要点', '助理 · 今天 10:20', '<em class="tag ok">已完成</em>')}{item('clock', '汇总本周进展', '主动 · 今天 10:00', '<em class="tag run">运行中</em>')}{item('book', '导入项目资料', '知识库 · 今天 09:42', '<em class="tag bad">失败</em>')}{item('doc', '翻译产品白皮书', '文档 · 昨天 18:05', '<em class="tag ok">已完成</em>')}</section>
<button class="card fold">{ic('info')}<span><b>了解 Agent24 如何工作</b><small>现有的机器图收在这里，按需展开</small></span><span class="grow"></span>{ic('down')}</button>
</div></main>''' + right('状态', ('内核', facts(('agent24d', '<i class="dot ok"></i>运行中 :8421'), ('已加载模块', '2 个'), ('默认模型', 'Qwen3-8B-4bit'))),
                       ('连接', facts(('知识库', '<i class="dot ok"></i>已连接'), ('本机模型服务', '<i class="dot ok"></i>iDoris'))),
                       ('快捷操作', row('edit', '新对话', 'chat') + row('plug', '能力中心')))

STEPS = '<ol class="steps"><li class="done">查看文档《供应商合同》</li><li class="done">查看《供应商合同》的段落</li><li class="done">检索知识库</li><li class="now">等你确认：保存新版本</li></ol>'
EDITS = [('4', '示例贸易有限公司', '示例供应链有限公司'), ('5', '浦东新区示例路 18 号', '闵行区示例大道 266 号'), ('6', '法定代表人：张三', '法定代表人：李四')]
CHAT = left('chat') + f'''<main>{top('供应商合同改动', 'Qwen3-8B-4bit')}<div class="chat">
<div class="me">把《供应商合同》里的甲方信息按营业执照改一下，存到原文件。</div>
<div class="msg"><span class="ava">{MARK}</span><div class="col"><p>合同里有 3 处和营业执照不一致。改动列在下面，确认后保存到原文件，成为新版本 2，之前的版本都保留。</p>
<p class="meta">Qwen3-8B-4bit · 用时 3.2 秒 · 经知识库检索回答</p>
<section class="card hot ask"><h2>{ic('shield')}等你确认</h2><p>改写《供应商合同》的 3 段，保存到原文件，成为新版本 2</p>
<ul>{''.join(f'<li>第 {n} 段：「{a}」→「{b}」</li>' for n, a, b in EDITS)}</ul>
<div class="btns"><button class="btn pri">确认</button><button class="btn">拒绝</button><button class="btn ghost">停止</button><button class="btn ghost">详情</button></div></section></div></div></div>
<div class="composer"><div class="box glass-in"><span>输入消息…（Enter 发送，Shift+Enter 换行）</span><div class="bar"><button class="chip">{ic('plus', 14)}</button><button class="chip">{ic('doc', 14)}供应商合同</button><span class="grow"></span><button class="send" disabled>{ic('send')}</button></div></div></div></main>''' + right(
    '对话', ('概况', facts(('模型', 'Qwen3-8B-4bit'), ('上下文文档', '供应商合同'), ('创建于', '今天 10:18'), ('状态', '等你确认'))), ('步骤', STEPS),
    ('检索到的内容', item('book', '营业执照 2026', '知识库 · 1 段') + item('book', '公司基本信息', '知识库 · 1 段') + '<small class="note">以上是检索到的内容，不表示回答用了哪一段。</small>'),
    ('产出', item('doc', '供应商合同 · 第 2 版', '确认后保存', '<em class="tag run">待确认</em>')),
    ('操作', row('edit', '重命名') + row('folder', '移到分组') + row('box', '归档') + '<div class="danger">' + row('trash', '删除…') + '</div>'))

SETL = f'''<aside class="left glass">{LIGHTS}<div class="back">{row('back', '返回', 'home')}</div><nav><h6>设置</h6>''' + ''.join(
    row(i, n, '', n == '通用') for i, n in (('sliders', '通用'), ('spark', '模型'), ('mic', '语音'), ('pulse', '活动'), ('term', '命令行工具'), ('plug', '连接'), ('box', '高级'), ('info', '关于'))) + '</nav></aside>'


def setrow(t, s, c):
    return f'<div class="set"><div><b>{t}</b><small>{s}</small></div>{c}</div>'


SW = '<button class="sw" role="switch" aria-checked="true" aria-label="开关"><i></i></button>'
SET = SETL + f'''<main>{top('通用', '', False)}<div class="page narrow"><h1>通用</h1><h6>外观</h6><section class="card flat">{setrow('语言', '立即应用到整个应用', f'<span class="sel">简体中文{ic("down", 13)}</span>')}</section>
<h6>侧边栏</h6><section class="card flat">{setrow('在侧边栏显示总览', '隐藏后仍可从能力中心进入总览', SW)}{setrow('固定上限', '已固定 3 项，最多 5 项。', '<span class="sel">5</span>')}</section>
<h6>固定顺序</h6><section class="card flat">{item('grid', '设计', '侧边栏里的第一项')}{item('book', '知识库', '')}{item('doc', '文档', '')}</section></div></main>'''

CSS = open(os.path.join(HERE, 'glass.css')).read()
JS = open(os.path.join(HERE, 'glass.js')).read()
html = f'''<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>Agent24 · 毛玻璃三栏效果图</title><style>{CSS}</style>
<body><div class="ctl"><b>效果图 · 示例数据</b><span><button data-go="home">总览</button><button data-go="chat">对话</button><button data-go="settings">设置</button></span><span><button data-theme>深色 / 浅色</button><button data-panel>右栏</button><button data-solid>毛玻璃 / 实色回退</button></span></div>
<div id="win" class="win"><div class="view" id="home">{HOME}</div><div class="view" id="chat">{CHAT}</div><div class="view" id="settings">{SET}</div></div><script>{JS}</script></body></html>'''
open(os.path.join(HERE, 'index.html'), 'w').write(html)
print('ok', len(html))
