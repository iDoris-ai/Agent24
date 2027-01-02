#!/usr/bin/env python3
"""Agent24 0.7.1 发布验收：真实 daemon、CLI、签名组件，每个用例用全新数据目录。

用例说明见 docs/release/ACCEPTANCE-v0.7.1.md。只走产品入口（CLI 和本机 HTTP）。
--old 给上一版（0.7.0）的二进制目录，用来造升级前的数据。
"""
import argparse
import http.client
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import tempfile
import time

NAMES = ("sin90", "documents")
results = []


def case(name, ok, detail=""):
    results.append(bool(ok))
    print(("PASS " if ok else "FAIL ") + name + (f" — {detail}" if detail else ""), flush=True)


def pdf(text):
    stream = f"BT /F1 24 Tf 72 700 Td ({text}) Tj ET".encode()
    objs = [b"<< /Type /Catalog /Pages 2 0 R >>", b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
            b"<< /Length %d >>\nstream\n%s\nendstream" % (len(stream), stream),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    out, at = b"%PDF-1.4\n", []
    for i, o in enumerate(objs, 1):
        at.append(len(out))
        out += b"%d 0 obj\n%s\nendobj\n" % (i, o)
    x = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1) + b"".join(b"%010d 00000 n \n" % a for a in at)
    return out + b"trailer << /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objs) + 1, x)


class Profile:
    def __init__(self, work, name, bins, client_bins=None):
        self.root = Path(work) / name
        self.root.mkdir()
        self.bins = bins
        self.client = (client_bins or bins) / "agent24-documents-client"
        self.env = {"HOME": str(self.root), "AGENT24_DATA_DIR": str(self.root), "TMPDIR": str(work),
                    "A24_OS_PACKAGES": str(self.root / "packages"), "PATH": os.environ["PATH"]}
        self.proc = None
        self.port = self.token = None

    def cli(self, *args, timeout=90):
        p = subprocess.run([self.bins / "agent24", *map(str, args)], env=self.env, capture_output=True, text=True, timeout=timeout)
        return p.returncode, (p.stdout + p.stderr).strip()

    def doc(self, *args):
        host = {"base": f"http://127.0.0.1:{self.port}", "token": self.token}
        p = subprocess.run([self.client, *map(str, args)], env=self.env, input=json.dumps(host) + "\n",
                           capture_output=True, text=True, timeout=90)
        return p.returncode, (p.stdout + p.stderr).strip()

    def start(self, capabilities=False):
        args = ["serve", "--port", "0"]
        args += ["--auth-mode", "capabilities", "--host-bootstrap-stdio"] if capabilities else ["--auth-mode", "legacy-single-token", "--ready-omit-token"]
        self.log = open(self.root / "daemon.log", "ab")
        t = time.monotonic()
        self.proc = subprocess.Popen([self.bins / "agent24d", *args], env=self.env, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=self.log)
        if not select.select([self.proc.stdout], [], [], 40)[0]:
            raise TimeoutError("daemon 40 秒没有就绪")
        ready = json.loads(self.proc.stdout.readline())
        self.port = ready["port"]
        self.token = ready.get("product_host_token") or json.loads((self.root / "daemon.json").read_text()).get("token")
        return time.monotonic() - t

    def stop(self):
        if self.proc is None:
            return None
        self.proc.stdin.close()
        self.proc.terminate()
        try:
            code = self.proc.wait(timeout=70)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            code = None
        self.proc.stdout.close()
        self.proc = None
        return code

    def http(self, method, path, body=None, token=True):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=60)
        headers = {"Authorization": "Bearer " + self.token} if token else {}
        data = None
        if body is not None:
            data, headers["Content-Type"] = json.dumps(body), "application/json"
        conn.request(method, "/api/v1" + path, body=data, headers=headers)
        r = conn.getresponse()
        raw = r.read()
        conn.close()
        try:
            return r.status, json.loads(raw)
        except ValueError:
            return r.status, raw.decode(errors="replace")

    def until(self, path, want=200, timeout=40):
        end, last = time.monotonic() + timeout, None
        while time.monotonic() < end:
            last = self.http("GET", path)
            if last[0] == want:
                return last
            time.sleep(0.1)
        return last

    def states(self):
        body = self.http("GET", "/components")[1]
        return {r["id"]: r["state"] for r in body["components"]}

    def components_ready(self, timeout=40):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            s = self.states()
            if all(s.get(n) == "ready" for n in NAMES):
                return True
            time.sleep(0.1)
        return False


def listed(profile):
    rc, out = profile.doc("list", "--json")
    return (json.loads(out.splitlines()[-1]).get("data") or {}).get("documents", []) if rc == 0 and out else []


def err(body):
    return (body.get("error") or {}).get("code") if isinstance(body, dict) else body


def module_pids(profile):
    out = subprocess.run(["ps", "-axo", "pid=,command="], capture_output=True, text=True).stdout
    return [l for l in out.splitlines() if str(profile.root / "packages") in l]


def stage(profile, packages, name):
    d = profile.root / "bundled-install-staging"
    d.mkdir(mode=0o700, exist_ok=True)
    shutil.rmtree(d / name, ignore_errors=True)
    shutil.copytree(packages / name, d / name)


def first_install(work, bins, packages):
    p = Profile(work, "online", bins)
    p.start(capabilities=True)
    try:
        case("A1 空目录：后台就绪，健康检查通过", p.http("GET", "/health")[0] == 200)
        s, _ = p.http("POST", "/os/sin90/bundled-install", {}, token=False)
        case("A2 没有凭据的安装被拒", s == 401, f"HTTP {s}")
        s, b = p.http("POST", "/os/evil/bundled-install", {})
        case("A3 名单外的名字被拒", s == 404 and err(b) == "not_found", f"HTTP {s} {err(b)}")
        s, b = p.http("POST", "/os/sin90/bundled-install", {"path": "/tmp/x"})
        case("A4 请求不能指定路径", s == 400, f"HTTP {s} {err(b)}")
        s, b = p.http("POST", "/os/sin90/bundled-install", {})
        case("A5 没有暂存包时不装", err(b) == "source_rejected" and not (p.root / "packages" / "sin90").exists(), f"HTTP {s} {err(b)}")
        bad = p.root / "bundled-install-staging"
        stage(p, packages, "sin90")
        (bad / "sin90" / "bin" / "sin90").chmod(0o755)
        with open(bad / "sin90" / "bin" / "sin90", "ab") as f:
            f.write(b"tampered")
        s, b = p.http("POST", "/os/sin90/bundled-install", {})
        case("A6 程序被改过的包不装", err(b) == "source_rejected" and not (p.root / "packages" / "sin90").exists(), f"HTTP {s} {err(b)}")
        shutil.rmtree(bad / "sin90", ignore_errors=True)
        pid = p.proc.pid
        for n in NAMES:
            stage(p, packages, n)
            s, b = p.http("POST", f"/os/{n}/bundled-install", {})
            case(f"A7 在线首次安装 {n}", s == 200 and b.get("activation") == "live", f"HTTP {s} {b.get('activation') if isinstance(b, dict) else b}")
        case("A8 同一个后台里 Sin90 今天页可读", p.until("/sin90/today")[0] == 200 and p.proc.pid == pid and p.proc.poll() is None)
        s, b = p.until("/documents/documents")
        case("A9 同一个后台里文档列表可读", s == 200 and b.get("documents") == [], f"HTTP {s}")
        s, b = p.http("GET", "/os")
        rows = {m["name"]: m.get("state") for m in b["modules"]}
        case("A10 组件列表里两个都已挂载", all(rows.get(n) == "mounted" for n in NAMES), str(rows))
        stage(p, packages, "sin90")
        s, b = p.http("POST", "/os/sin90/bundled-install", {})
        case("A11 重复安装被拒，原包不动", s == 409 and err(b) == "already_installed" and p.http("GET", "/sin90/today")[0] == 200, f"HTTP {s} {err(b)}")
        s, b = p.http("POST", "/os/documents/adopt", {})
        case("A12 已挂载的组件再次 adopt 不出错", s in (200, 409), f"HTTP {s} {b.get('status') if isinstance(b, dict) else b}")
    finally:
        p.stop()
    took = p.start(capabilities=True)
    try:
        case("A13 重启后不用再装，两个组件都就绪", p.components_ready() and p.until("/sin90/today")[0] == 200 and p.until("/documents/documents")[0] == 200, f"后台就绪 {took:.1f} 秒")
        case("A14 重启后列表仍是两个已挂载", {m["name"] for m in p.http("GET", "/os")[1]["modules"] if m.get("state") == "mounted"} >= set(NAMES))
    finally:
        p.stop()
    time.sleep(1)
    case("A15 后台退出后没有留下组件进程", module_pids(p) == [], str(module_pids(p)[:1]))


def cli_flow(work, bins, packages, sample):
    p = Profile(work, "cli", bins)
    for n in NAMES:
        rc, out = p.cli("os", "install", packages / n)
        case(f"B1 离线安装 {n}（原有命令）", rc == 0, out.splitlines()[-1][:80] if out else "")
    rc, out = p.cli("os", "adopt", "sin90")
    case("B2 后台没开时 adopt 说明要先启动", rc != 0 and "daemon" in out, out[:80])
    p.start()
    try:
        rc, out = p.cli("daemon", "status")
        case("B3 daemon status", rc == 0, out.splitlines()[0][:80] if out else "")
        case("B4 预热后两个组件就绪", p.components_ready())
        rc, out = p.cli("components", "list")
        case("B5 components list 列出两个组件", rc == 0 and all(n in out for n in NAMES))
        rc, out = p.cli("os", "adopt", "../sin90")
        case("B6 adopt 拒绝名单外的名字", rc != 0 and "must be one of" in out, out[:80])
        rc, out = p.cli("os", "bundled-install", "sin90")
        case("B7 单令牌模式拒绝在线安装", rc != 0 and "capabilities mode" in out, out[:80])
        rc, out = p.doc("import", sample)
        case("B8 导入 PDF", rc == 0, out.splitlines()[-1][:80] if out else "")
        docs = []
        for _ in range(150):
            docs = listed(p)
            if docs:
                break
            time.sleep(0.2)
        case("B9 文档列表有刚导入的文件", [d["title"] for d in docs] == [sample.name], str([d["title"] for d in docs]))
        if docs:
            rc, out = p.doc("text", docs[0]["document_id"], 1, "--json")
            case("B10 读出正文", rc == 0 and "Agent24 acceptance" in out, out[:80] if rc else "")
        rc, out = p.cli("os", "disable", "sin90")
        s = p.until("/sin90/today", want=503, timeout=35)
        gone = s[0] != 200
        case("B11 停用 Sin90 后它的请求被拒", rc == 0 and gone, f"HTTP {s[0]} {err(s[1])}")
        case("B12 停用 Sin90 不影响文档", p.http("GET", "/documents/documents")[0] == 200)
        rc, out = p.cli("os", "enable", "sin90")
        case("B13 重新启用 Sin90", rc == 0, out.splitlines()[-1][:100] if out else "")
    finally:
        p.stop()
    p.start()
    try:
        case("B14 重启后 Sin90 恢复", p.until("/sin90/today")[0] == 200)
        case("B15 重启后文档还在", [d["title"] for d in listed(p)] == [sample.name])
        rc, out = p.cli("os", "uninstall", "sin90")
        case("B16 卸载 Sin90", rc == 0, out.splitlines()[-1][:100] if out else "")
    finally:
        p.stop()
    p.start()
    try:
        case("B17 卸载后文档照常，Sin90 不再出现", p.until("/documents/documents")[0] == 200 and p.http("GET", "/sin90/today")[0] != 200)
    finally:
        p.stop()


def upgrade(work, bins, old, packages, sample):
    p = Profile(work, "upgrade", old, client_bins=bins)
    for n in NAMES:
        p.cli("os", "install", packages / n)
    p.start()
    try:
        p.components_ready()
        before_today = p.until("/sin90/today")
        rc, _ = p.doc("import", sample)
        docs = []
        for _ in range(150):
            docs = listed(p)
            if docs:
                break
            time.sleep(0.2)
        v = p.http("GET", "/health")[1]
    finally:
        p.stop()
    case("C1 0.7.0 建好数据", before_today[0] == 200 and len(docs) == 1, f"{v.get('version') if isinstance(v, dict) else v}")
    p.bins = bins
    p.start()
    try:
        case("C2 0.7.1 打开同一个数据目录，两个组件就绪", p.components_ready())
        now = listed(p)
        case("C3 文档编号和标题不变", [(d["document_id"], d["title"]) for d in now] == [(d["document_id"], d["title"]) for d in docs])
        case("C4 升级后正文可读", docs and "Agent24 acceptance" in p.doc("text", docs[0]["document_id"], 1, "--json")[1])
        case("C5 Sin90 今天页可读", p.until("/sin90/today")[0] == 200)
        rc, out = p.cli("os", "list")
        case("C6 启用状态不变", rc == 0 and all(n in out for n in NAMES))
    finally:
        p.stop()


def main():
    a = argparse.ArgumentParser(description=__doc__)
    a.add_argument("--bins", type=Path, required=True, help="0.7.1 的 agent24、agent24d、agent24-documents-client 所在目录")
    a.add_argument("--old", type=Path, required=True, help="0.7.0 的二进制目录")
    a.add_argument("--resources", type=Path, required=True, help="已签名正式包的 Contents/Resources（取 sin90-module、documents-module）")
    a.add_argument("--version", default="0.7.1")
    args = a.parse_args()
    with tempfile.TemporaryDirectory(prefix="a24-071-") as work:
        work = os.path.realpath(work)
        v = {b: subprocess.run([args.bins / b, "--version"], capture_output=True, text=True).stdout.strip() for b in ("agent24", "agent24d", "agent24-documents-client")}
        case("V1 版本号", all(x.endswith(args.version) for x in v.values()), str(v))
        packages = Path(work) / "pkg"
        packages.mkdir()
        for n in NAMES:
            shutil.copytree(args.resources / f"{n}-module", packages / n)
            cmd = [args.bins / "agent24", "package-integrity", "generate", "--root", packages / n]
            for b in sorted((packages / n / "bin").iterdir()):
                cmd += ["--executable", b.relative_to(packages / n)]
            subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, env={"HOME": work, "PATH": os.environ["PATH"]})
        sample = Path(work) / "sample.pdf"
        sample.write_bytes(pdf("Agent24 acceptance"))
        for run in (lambda: first_install(work, args.bins, packages),
                    lambda: cli_flow(work, args.bins, packages, sample),
                    lambda: upgrade(work, args.bins, args.old, packages, sample)):
            try:
                run()
            except Exception as e:  # noqa: BLE001 一组出错不挡下一组
                case(f"组中断：{type(e).__name__}", False, str(e)[:160])
    print(f"{sum(results)}/{len(results)} 通过")
    raise SystemExit(0 if all(results) else 1)


if __name__ == "__main__":
    main()
