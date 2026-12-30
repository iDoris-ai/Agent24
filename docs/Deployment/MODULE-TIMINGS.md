# 查看本机模块和聊天耗时

桌面应用启动的 daemon 写入 `~/.agent24/logs/agent24d.app.log`，常驻服务写入同目录的 `agent24d.err.log`。在当前运行方式对应的文件中查看一次请求。

## 按模块查看请求

```sh
rg 'http_timing|chat_timing' ~/.agent24/logs/agent24d*.log | tail -60
```

`http_timing` 记录模块、注册的路由模板、HTTP 方法、状态码、处理耗时（毫秒）和请求编号。按 `module` 比较 Sin90、Documents、Knowledge 等模块，按 `request_id` 找到同一请求的聊天阶段记录。流式端点的耗时截至服务端返回响应头。未注册的路径归入 `other`。

默认记录 HTTP 错误和耗时至少 1 秒的请求。正常的 presence 长轮询只在调试级别记录。要采样快速调用，在诊断用 daemon 的环境中设置 `RUST_LOG=info,agent24d::http_timing=debug`。建议限定采样时间，否则轮询也会持续产生记录。

`chat_timing` 的 `prep_ms` 包含会话记忆准备，`infer_ms` 包含路由及等待推理结果，`total_ms` 包含聊天处理及生成后的收尾。若网关返回了 `gateway_record_id`，可用它核对 iDoris 审计记录。同一请求的各层时间相互包含。

统计一次完整 DEBUG 采样的成功请求时，先把目标时段的日志保存到 `sample.log`。下面按模块输出样本数、中位数和 P95，单位均为毫秒。只包含慢请求的 INFO 日志不适合计算整体分位数。

```sh
python3 - sample.log <<'PYTHON'
import collections, math, re, statistics, sys
groups = collections.defaultdict(list)
for line in open(sys.argv[1], errors="replace"):
    line = re.sub(r"\x1b\[[0-9;]*m", "", line)
    if "agent24d::http_timing" in line:
        row = re.search(r'module="([^"]+)".*?status=2\d\d elapsed_ms=(\d+)', line)
        if row:
            groups[row[1]].append(int(row[2]))
for module, samples in sorted(groups.items()):
    samples.sort()
    print(module, len(samples), statistics.median(samples), samples[math.ceil(.95 * len(samples)) - 1])
PYTHON
```

## 模型实际做了多少工作

```sh
agent24 timings --source chat --limit 10 --json
```

每次模型调用分别记录实际模型、执行位置、输入和输出 token 数、成败与总耗时。普通聊天等待整份回复，`first_token_ms` 为空。耗时很长时，先看输出 token 数，再看同一时间有没有其他调用。输出 token 可以多于可见答案，只有推理服务分别报告思考和正文时才能拆分两者。

使用 oMLX 的 Mac 可以在 `~/.omlx/logs/server.log` 对照模型加载记录、同时运行的请求数、生成 token 数和每秒 token 数。iDoris 的响应缓存命中和 oMLX 的模型驻留是两件事。判断是否重新加载权重，应查推理服务的加载、卸载记录。
