#!/usr/bin/env python3
"""macOS 签名包沙箱验收。HOME 须为空，保留本轮数据和 daemon.log。
  python3 scripts/sandbox-accept.py ./Agent24.app /tmp/a24-check
  python3 scripts/sandbox-accept.py ./cli /tmp/a24-cli --resources ./Resources --engines ./engines
CLI 可传解压目录或 zip，另给含两个 *-module 的资源目录。
--engines 从已校验的离线目录复制 libreoffice、pdf2docx，不下载。
服务模式由签名 CLI 验证隔离状态。业务请求使用 P3-2 的桌面宿主模式。
Sin90 写操作需显式传 --allow-test-actor，限本轮空 HOME 中新生成的身份。
未授权时仍发送请求，模块拒绝写入会按失败报告。
任一失败退出 1，仅因未安装转换引擎而跳过的项目不计失败。
"""
import argparse
import contextlib
import datetime as dt
import hashlib
import http.client
import json
import mimetypes
from pathlib import Path
import select
import shutil
import subprocess
import time

FIXTURES = Path(__file__).resolve().parent / "fixtures/sandbox"
MODULES = ("sin90", "documents")
DOCS = "/documents/documents"
results = []


def check(condition, reason):
    if not condition:
        raise ValueError(reason)


class Skip(Exception):
    pass


@contextlib.contextmanager
def case(name):
    try:
        yield
        status, detail = "通过", ""
    except Skip as exc:
        status, detail = "跳过", str(exc)
    except Exception as exc:
        status, detail = "失败", str(exc)
    results.append(status)
    print(f"| {name} | {status} | {detail} |", flush=True)


class Run:
    def __init__(self, args):
        home = self.home = args.home.resolve()
        for path in (home, args.package, args.resources, args.engines):
            if path:
                check(not path.resolve().is_relative_to("/Applications"), "请从独立副本运行")
        home.mkdir(mode=0o700, parents=True, exist_ok=True)
        check(not any(home.iterdir()), "HOME 必须为空")
        self.data = home / ".agent24"
        self.allow_test_actor = args.allow_test_actor
        self.bin = home / "bin"
        self.bin.mkdir()
        self.env = dict(HOME=str(home), TMPDIR=str(home), PATH="/usr/bin:/bin:/usr/sbin:/sbin",
                        AGENT24_DATA_DIR=str(self.data), A24_OS_PACKAGES=str(self.data / "packages"),
                        AGENT24D_BIN=str(self.bin / "absent"), A24_REMINDER_ALERT="off",
                        A24_COMM_PASSWORD_STORE="memory")
        package = args.package.resolve()
        if package.suffix == ".app":
            resources = package / "Contents/Resources"
            package = resources / "backend"
        else:
            resources = args.resources or (package if package.is_dir() else package.parent)
        if package.suffix == ".zip":
            self.cmd("/usr/bin/ditto", "-x", "-k", package, self.bin)
        else:
            for exe in ("agent24", "agent24d", "agent24-sysauth"):
                shutil.copy2(package / exe, self.bin)
        self.env["AGENT24_BUNDLED_RESOURCES"] = str(home / "resources")
        for name in MODULES:
            pkg = home / "resources" / (name + "-module")
            shutil.copytree(resources / (name + "-module"), pkg)
            if not (pkg / "files.json").exists():
                files = sorted((pkg / "bin").iterdir())
                self.cli("package-integrity", "generate", "--root", pkg,
                         *(arg for f in files for arg in ("--executable", f.relative_to(pkg))))
            self.cli("os", "install", pkg)
        self.engines = self.data / "os/documents/engines"
        if args.engines:
            check(args.engines.is_dir(), "找不到引擎目录")
            shutil.copytree(args.engines, self.engines, symlinks=True, dirs_exist_ok=True)

    def cmd(self, *args):
        p = subprocess.run(args, env=self.env, cwd=self.home, capture_output=True, text=True, timeout=90)
        check(p.returncode == 0, p.stderr.strip()[-400:] or f"{args[0]} 退出码 {p.returncode}")
        return p.stdout

    def cli(self, *args):
        return self.cmd(self.bin / "agent24", *args)

    @contextlib.contextmanager
    def serve(self, mode):
        cmd = [self.bin / "agent24d", "serve", "--port", "0", "--auth-mode", "capabilities", mode]
        with (self.home / "daemon.log").open("ab") as log, subprocess.Popen(
                cmd, stdin=subprocess.PIPE if mode == "--host-bootstrap-stdio" else subprocess.DEVNULL,
                stdout=subprocess.PIPE, stderr=log, env=self.env, cwd=self.home) as proc:
            try:
                check(select.select([proc.stdout], [], [], 45)[0], "内核启动超时")
                ready = json.loads(proc.stdout.readline())
                self.port = ready["port"]
                self.token = ready.get("product_host_token")
                yield
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=60)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                    raise

    def api(self, path, body=None, method=None, *, headers=None, expected=200):
        method = method or ("GET" if body is None else "POST")
        headers = {"Authorization": "Bearer " + self.token, **(headers or {})}
        if (self.allow_test_actor and method != "GET" and path.startswith("/sin90/")
                and not path.startswith("/sin90/player/")):
            actor = self.data / "os/sin90/actor-keys.json"
            check(actor.resolve() == actor, "测试身份必须位于隔离目录")
            headers["x-sin90-actor-key"] = json.loads(actor.read_bytes())["human"]
        if body is not None and not isinstance(body, bytes):
            body = json.dumps(body)
            headers["Content-Type"] = "application/json"
        with contextlib.closing(http.client.HTTPConnection("127.0.0.1", self.port, timeout=90)) as conn:
            conn.request(method, "/api/v1" + path, body, headers)
            response = conn.getresponse()
            raw = response.read()
        if response.status != expected:
            error = json.loads(raw).get("error", {})
            code = error.get("code") if isinstance(error, dict) else error
            if response.status == 404 and path.startswith("/sin90/briefings/today?") and code == "no_briefing":
                return
            if response.status == 503 and path.endswith("/conversions") and code == "engine_unavailable":
                engine = error["details"]["engine"]
                if engine in ("libreoffice", "pdf2docx") and not any((self.engines / engine).glob("*/READY.json")):
                    raise Skip(engine + " 未安装")
            if code == "module_not_ready":
                raise BlockingIOError(path)
            raise ValueError(f"{method} {path} HTTP {response.status} {code}")
        return raw if path.endswith("/pages/1") else json.loads(raw)


def daily(run):
    api = run.api
    today = dt.date.today()
    with case("Sin90 日常读取 12 项"):
        for path in ("today", "data/status", "tasks", "directions", "weeks", "routines", "reminders",
                     "settings/ai", "templates", "player", "events", f"briefings/today?date={today}"):
            api("/sin90/" + path)
    with case("Sin90 建任务、丢弃"):
        task = api("/sin90/tasks", {"title": "sandbox check"}, expected=201)
        updated = api("/sin90/tasks/" + task["id"], {"to": "dropped"}, "PATCH")
        check(updated["status"] == "dropped", "任务状态未变更")
    with case("Sin90 收集"):
        api("/sin90/capture", {"text": "capture check"}, expected=201)
    with case("Sin90 提醒建改删"):
        at = dt.datetime.now(dt.timezone.utc).replace(microsecond=0) + dt.timedelta(days=30)
        reminder = api("/sin90/reminders", {"title": "check", "repeat": "none",
                                            "at": at.isoformat()}, expected=201)
        path = "/sin90/reminders/" + reminder["id"]
        changed = api(path, {"at": (at + dt.timedelta(days=1)).isoformat()}, "PATCH")
        check(changed["at"] != reminder["at"], "提醒时间未变更")
        check(api(path, method="DELETE")["deleted"], "提醒未删除")
    with case("Sin90 导出"):
        check(api("/sin90/data/export", {})["format"] == "sin90-backup", "备份格式错误")
    with case("Sin90 简报取稿"):
        day = str(today - dt.timedelta(days=1))
        api("/sin90/briefings/generate", {"date": day}, expected=202)
        for _ in range(50):
            time.sleep(3)
            progress = api("/sin90/briefings/progress?date=" + day)["progress"]
            if progress["stage"] in ("failed", "done", "ready"):
                break
        else:
            raise TimeoutError("简报取稿超时")
        check(progress["error"] in (None, "model_unavailable") and (progress["total"] or 0) > 0,
              progress["error"] or "未取到稿件")
    with case("Sin90 授权、扫描、播放、暂停、切换模式、撤销"):
        music = run.home / "Music"
        music.mkdir()
        shutil.copy2(FIXTURES / "silence.mp3", music)
        body = {"dir": str(music)}
        path = "/modules/sin90/read-dir"
        api(path, body, "PUT")
        try:
            player = "/sin90/player"
            # Granting a directory restarts the module with its new profile.
            for _ in range(20):
                try:
                    api(player)
                    break
                except BlockingIOError:
                    time.sleep(0.5)
            else:
                raise TimeoutError("播放器重启超时")
            check(api(player + "/library", body)["track"]["total"] == 1, "扫描曲目数错误")
            api(player + "/play", method="POST")
            time.sleep(2)
            state = api(player)
            check(state["state"] == "playing" and not state["error"], "未持续播放")
            check(api(player + "/pause", method="POST")["state"] == "paused", "未暂停")
            check(api(player + "/mode", {"mode": "repeat_one"})["mode"] == "repeat_one", "模式未变更")
        finally:
            check(api(path, method="DELETE")["dir"] is None, "撤销失败")


def job(api, started):
    for _ in range(120):
        data = api("/documents/jobs/" + started["job_id"])
        if data["status"] == "succeeded":
            return data["result"]["document_id"]
        if data["status"] not in ("queued", "running"):
            raise ValueError(data["error"])
        time.sleep(1)
    raise TimeoutError(started["job_id"])


def documents(api):
    ids = {}
    with case("Documents 能力、导入、列表、读取"):
        api("/documents/capabilities")
        for ext in ("pdf", "docx", "xlsx", "pptx"):
            sample = FIXTURES / ("sample." + ext)
            content = sample.read_bytes()
            digest = "sha256:" + hashlib.sha256(content).hexdigest()
            upload = api("/documents/uploads", {"filename": sample.name, "total_size": len(content),
                                                "sha256": digest}, expected=201,
                         headers={"Idempotency-Key": "check-" + ext})
            api("/documents/uploads/" + upload["upload_id"] + "/chunks", content,
                headers={"Upload-Offset": "0", "Chunk-Sha256": digest})
            ids[ext] = job(api, api("/documents/imports", {"upload_id": upload["upload_id"]}, expected=202))
            detail = api(DOCS + "/" + ids[ext])
            check(detail["media_type"] == mimetypes.guess_type(sample.name)[0], ext + " 类型识别错误")
        listed = {d["document_id"]: d["title"] for d in api(DOCS)["documents"]}
        for ext, doc in ids.items():
            check(listed[doc] == "sample." + ext, ext + " 文件名错误")
    if len(ids) < 4:
        return

    def text(doc):
        return " ".join(b["text"] for b in api(f"{DOCS}/{doc}/revisions/1/text")["blocks"])

    def paragraphs(doc):
        return " ".join(p["text"] for p in api(f"{DOCS}/{doc}/paragraphs")["paragraphs"])

    pdf, word = ids["pdf"], ids["docx"]
    with case("PDF 正文、渲染、查找、预检"):
        check("Agent24 measure" in text(pdf), "PDF 正文错误")
        page = api(f"{DOCS}/{pdf}/revisions/1/pages/1")
        check(page.startswith(b"\x89PNG\r\n\x1a\n"), "缺少 PNG")
        found = api(f"{DOCS}/{pdf}/find", {"revision": 1, "query": "measure"})
        check(found["parse_status"] == "complete" and found["matches"], "无匹配")
        check(api(f"{DOCS}/{pdf}/preflight")["clean"], "PDF 预检异常")
    with case("DOCX 段落、字段、预检和跨格式比较"):
        check("Agent24 measure" in paragraphs(word), "DOCX 段落错误")
        api(f"{DOCS}/{word}/fields")
        findings = api(f"{DOCS}/{word}/preflight")["findings"]
        check(any(f["kind"] == "unfilled_fields" for f in findings), "未发现占位符")
        result = api(DOCS + "/compare", {"left": {"document_id": pdf}, "right": {"document_id": word}},
                     expected=422)
        check(result["error"]["code"] == "unsupported_format", "未拒绝跨格式比较")
    for ext, doc in ids.items():
        with case("PDF 转 Word" if ext == "pdf" else ext.upper() + " 转 PDF"):
            new = job(api, api(f"{DOCS}/{doc}/conversions", {}, expected=202))
            result = paragraphs(new) if ext == "pdf" else text(new)
            check(new != doc and "Agent24" in result, "转换结果正文错误")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    parser.add_argument("home", type=Path)
    parser.add_argument("--resources", type=Path)
    parser.add_argument("--engines", type=Path)
    parser.add_argument("--allow-test-actor", action="store_true", help="允许使用本轮新建的 Sin90 测试身份")
    args = parser.parse_args()
    print("| 场景 | 结果 | 说明 |\n|---|---|---|")
    with case("隔离安装签名包"):
        run = Run(args)
    if "失败" not in results:
        with case("服务模式 CLI 检查两个模块的 Seatbelt 状态"):
            with run.serve("--enroll-endpoint"):
                listing = json.loads(run.cli("components", "list", "--json"))
                modules = {c["id"]: c for c in listing["components"]}
                for name in MODULES:
                    state = modules[name]["isolation"]
                    check(state["state"] == "isolated" and state["mechanism"] == "seatbelt",
                          f"{name} 隔离异常 {state}")
        with case("桌面宿主内核启动及退出"):
            with run.serve("--host-bootstrap-stdio"):
                daily(run)
                documents(run.api)
    return int("失败" in results)


if __name__ == "__main__":
    raise SystemExit(main())
