// 应用自己的更新，做法和 Pilothouse 的客户端一样：后台把新版本准备好（下载、核对、验签名），
// 准备好了才提示；用户点「重启并更新」就退出、换上、再打开，不点的话下次正常退出时换上。
// 新版本有两个来源：
// - 正式版：GitHub 的最新正式发布。安装包的 sha256 要和发布页登记的一致。
// - 开发包（版本号以 -dev-unsigned 结尾）：出包机放进 <userData>/app-update/local 的包，不联网。
// 两种都要满足现在这个 App 的签名要求（同一张证书、同一个 bundle id），而且版本号更高。
// 只做 macOS 上装好的 App；别的平台和开发运行时不检查。

import { spawn } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import type { AppUpdateState } from '../shared/ipc-types'
import type { RunCli } from './documents-module'

export const FEED_URL = 'https://api.github.com/repos/iDoris-ai/Agent24/releases/latest'
const DOWNLOAD_PREFIX = 'https://github.com/iDoris-ai/Agent24/releases/download/'
const BUNDLE_ID = 'ai.auraai.agent24'
const FEED_EVERY_MS = 6 * 60 * 60 * 1000
const LOCAL_EVERY_MS = 10_000
const DOWNLOAD_TIMEOUT_MS = 30 * 60 * 1000
const MAX_DMG_BYTES = 1024 * 1024 * 1024
const DEV_SUFFIX = '-dev-unsigned'

export interface Release { version: string; notes: string; url: string; sha256: string; size: number }

function parts(version: string): number[] | null {
  const m = /^(\d+)\.(\d+)\.(\d+)$/.exec(version)
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null
}

/** `a` 比 `b` 新。只比 x.y.z；认不出的版本号一律不算更新。 */
export function newer(a: string, b: string): boolean {
  const x = parts(a), y = parts(b)
  if (!x || !y) return false
  for (let i = 0; i < 3; i++) if (x[i] !== y[i]) return x[i] > y[i]
  return false
}

const isDev = (version: string): boolean => version.endsWith(DEV_SUFFIX)
const base = (version: string): string => (isDev(version) ? version.slice(0, -DEV_SUFFIX.length) : version)

/** GitHub 的「最新正式发布」里这台 Mac 用的安装包；缺一样就当没有。 */
export function parseRelease(body: unknown, arch: string): Release | null {
  if (typeof body !== 'object' || body === null) return null
  const r = body as Record<string, unknown>
  if (r['draft'] === true || r['prerelease'] === true || typeof r['tag_name'] !== 'string') return null
  const version = r['tag_name'].replace(/^v/, '')
  if (!parts(version) || !Array.isArray(r['assets'])) return null
  const name = `Agent24-${version}-${arch}.dmg`
  for (const item of r['assets'] as Record<string, unknown>[]) {
    if (item?.['name'] !== name) continue
    const url = item['browser_download_url'], digest = item['digest'], size = item['size']
    const sha = typeof digest === 'string' ? /^sha256:([0-9a-f]{64})$/.exec(digest)?.[1] : undefined
    if (typeof url !== 'string' || url !== `${DOWNLOAD_PREFIX}v${version}/${name}` || !sha) return null
    if (typeof size !== 'number' || size <= 0 || size > MAX_DMG_BYTES) return null
    return { version, notes: typeof r['body'] === 'string' ? r['body'] : '', url, sha256: sha, size }
  }
  return null
}

/** 正在运行的 .app；从磁盘映像、隔离目录里跑的不算装好。 */
export function installedBundle(execPath: string): string | null {
  const at = execPath.indexOf('.app/Contents/MacOS/')
  if (at < 0) return null
  const bundle = execPath.slice(0, at + 4)
  return bundle.includes('/AppTranslocation/') || bundle.startsWith('/Volumes/') ? null : bundle
}

// 等 App 和它带起来的后台进程都退出，再换上新的 .app；换不上就把旧的放回去。
// $1 = App 的进程号，$2 = 现在的 .app，$3 = 新的 .app，$4 = 1 时换完重新打开。
// App 自己又被打开了（退出后马上点了图标）就不换，下次退出再换。
export const SWAP_SCRIPT = `
trap '' TERM HUP
i=0; while kill -0 "$1" 2>/dev/null && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done
i=0; while /usr/bin/pgrep -f "^$2/Contents/" >/dev/null 2>&1 && [ $i -lt 400 ]; do sleep 0.1; i=$((i+1)); done
if [ -d "$3" ] && ! /usr/bin/pgrep -f "^$2/Contents/MacOS/" >/dev/null 2>&1; then
  old="$3.old"
  rm -rf "$old"
  if mv "$2" "$old"; then
    if mv "$3" "$2"; then rm -rf "$old"; else mv "$old" "$2"; fi
  fi
fi
if [ "$4" = 1 ]; then exec /usr/bin/open "$2"; fi
`

export interface AppUpdaterDeps {
  version: string
  platform: string
  arch: string
  packaged: boolean
  execPath: string
  userData: string
  pid: number
  fetch: (url: string, init?: RequestInit) => Promise<Response>
  run: (bin: string) => RunCli
  /** 启动换包脚本，和 App 脱离。 */
  launch?: (args: string[]) => void
  onChange: (state: AppUpdateState) => void
  quit: () => void
}

const CODESIGN = '/usr/bin/codesign'

export class AppUpdater {
  private readonly bundle: string | null
  private readonly dir: string
  private staged: { version: string; app: string } | null = null
  private release: Release | null = null
  private job: Promise<void> | null = null
  private reopen = false
  private launched = false
  private timers: NodeJS.Timeout[] = []
  private state: AppUpdateState

  constructor(private readonly deps: AppUpdaterDeps) {
    this.dir = path.join(deps.userData, 'app-update')
    this.bundle = deps.packaged && deps.platform === 'darwin' ? installedBundle(deps.execPath) : null
    this.state = { supported: this.bundle !== null, phase: 'idle', version: null, notes: '', error: null, updatedTo: null }
  }

  status(): AppUpdateState { return this.state }

  private set(patch: Partial<AppUpdateState>): void {
    this.state = { ...this.state, ...patch }
    this.deps.onChange(this.state)
  }

  start(): void {
    if (!this.bundle) return
    const last = path.join(this.deps.userData, 'last-run-version')
    let before = ''
    try { before = fs.readFileSync(last, 'utf8').trim() } catch { /* 第一次运行 */ }
    try { fs.writeFileSync(last, this.deps.version) } catch { /* 下次再记 */ }
    if (before && before !== this.deps.version) this.state = { ...this.state, updatedTo: this.deps.version }
    const dev = isDev(this.deps.version)
    this.timers.push(setInterval(() => { void this.check() }, dev ? LOCAL_EVERY_MS : FEED_EVERY_MS))
    // 先清完再看：清理会删掉半截的下载目录
    void this.sweep().then(() => this.check())
  }

  stop(): void { for (const t of this.timers.splice(0)) clearInterval(t) }

  /** 换上的、半截的下载都删掉；出包机放好还没装的开发包留着。 */
  private async sweep(): Promise<void> {
    let names: string[] = []
    try { names = fs.readdirSync(this.dir) } catch { return /* 还没有这个目录 */ }
    for (const name of names) if (name !== 'local') await this.remove(path.join(this.dir, name))
    await this.remove(path.join(this.dir, 'local', 'Agent24.app.old'))
  }

  /** Electron 的 fs 把 app.asar 当目录，删不了 .app，所以用 /bin/rm。 */
  private async remove(target: string): Promise<void> {
    await this.deps.run('/bin/rm')(['-rf', target])
  }

  /** 看一次有没有新版本，有就准备好。同时只跑一个。 */
  check(): Promise<void> {
    if (!this.bundle) return Promise.resolve()
    this.job ??= (isDev(this.deps.version) ? this.checkLocal() : this.checkFeed())
      .catch((error: unknown) => {
        console.warn('[app-update]', error)
        this.set({ phase: this.staged ? 'ready' : 'failed', error: error instanceof UpdateError ? error.code : 'check_failed' })
      })
      .finally(() => { this.job = null })
    return this.job
  }

  private async checkFeed(): Promise<void> {
    if (!this.staged) this.set({ phase: 'checking', error: null })
    const res = await this.deps.fetch(FEED_URL, { headers: { accept: 'application/vnd.github+json', 'user-agent': 'Agent24' }, signal: AbortSignal.timeout(30_000) })
    if (!res.ok) throw new UpdateError('check_failed', `release feed: HTTP ${res.status}`)
    this.release = parseRelease(await res.json(), this.deps.arch)
    const r = this.release
    if (!r || !newer(r.version, this.staged?.version ?? this.deps.version)) {
      this.set({ phase: this.staged ? 'ready' : 'idle' })
      return
    }
    if (this.staged) this.staged = null
    this.writable()
    this.set({ phase: 'downloading', version: r.version, notes: r.notes, error: null })
    const home = path.join(this.dir, r.version)
    await this.remove(home)
    fs.mkdirSync(home, { recursive: true, mode: 0o700 })
    const dmg = path.join(home, 'update.dmg')
    await this.download(r, dmg)
    const app = path.join(home, 'Agent24.app')
    await this.unpack(dmg, path.join(home, 'mnt'), app)
    fs.rmSync(dmg, { force: true })
    await this.accept(app, r.version)
  }

  /** 出包机先放好 Agent24.app，最后写 ready（内容是版本号）。 */
  private async checkLocal(): Promise<void> {
    const local = path.join(this.dir, 'local')
    let version: string
    try { version = fs.readFileSync(path.join(local, 'ready'), 'utf8').trim() } catch {
      // 正在换成更新的一个：等它放好
      if (this.staged) { this.staged = null; this.set({ phase: 'idle', version: null }) }
      return
    }
    if (!isDev(version) || !newer(base(version), base(this.deps.version))) return
    if (this.staged?.version === version) return
    if (this.state.phase === 'failed' && this.state.version === version) return
    this.staged = null
    // 先记下版本：同一个包失败过一次就不再每 10 秒重报
    this.state = { ...this.state, version, notes: '' }
    this.writable()
    await this.accept(path.join(local, 'Agent24.app'), version)
  }

  private writable(): void {
    try { fs.accessSync(path.dirname(this.bundle!), fs.constants.W_OK) } catch {
      throw new UpdateError('no_permission', `cannot write ${path.dirname(this.bundle!)}`)
    }
  }

  private async download(r: Release, to: string): Promise<void> {
    const res = await this.deps.fetch(r.url, { signal: AbortSignal.timeout(DOWNLOAD_TIMEOUT_MS) })
    if (!res.ok || !res.body) throw new UpdateError('download_failed', `HTTP ${res.status}`)
    const hash = crypto.createHash('sha256')
    let size = 0
    const file = await fs.promises.open(to, 'wx', 0o600)
    try {
      for await (const chunk of res.body as unknown as AsyncIterable<Uint8Array>) {
        size += chunk.byteLength
        if (size > r.size) throw new UpdateError('verify_failed', 'larger than the release says')
        hash.update(chunk)
        await file.write(chunk)
      }
    } catch (error) {
      throw error instanceof UpdateError ? error : new UpdateError('download_failed', String(error))
    } finally { await file.close() }
    if (size !== r.size || hash.digest('hex') !== r.sha256) throw new UpdateError('verify_failed', 'sha256 mismatch')
  }

  private async unpack(dmg: string, mount: string, app: string): Promise<void> {
    const hdiutil = this.deps.run('/usr/bin/hdiutil')
    const on = await hdiutil(['attach', '-nobrowse', '-readonly', '-noautoopen', '-mountpoint', mount, dmg])
    if (on.code !== 0) throw new UpdateError('verify_failed', on.output)
    try {
      const copy = await this.deps.run('/usr/bin/ditto')([path.join(mount, 'Agent24.app'), app])
      if (copy.code !== 0) throw new UpdateError('verify_failed', copy.output)
    } finally { await hdiutil(['detach', mount, '-quiet']) }
  }

  /** 版本号、bundle id 对得上，并且满足现在这个 App 的签名要求，才算准备好。 */
  private async accept(app: string, version: string): Promise<void> {
    const plist = path.join(app, 'Contents', 'Info.plist')
    const read = async (key: string) => {
      const r = await this.deps.run('/usr/bin/plutil')(['-extract', key, 'raw', '-o', '-', plist])
      return r.code === 0 ? r.output.trim() : ''
    }
    if (await read('CFBundleShortVersionString') !== version || await read('CFBundleIdentifier') !== BUNDLE_ID) {
      throw new UpdateError('verify_failed', 'not the app it says it is')
    }
    const codesign = this.deps.run(CODESIGN)
    const me = await codesign(['-d', '-r-', this.bundle!])
    const requirement = me.code === 0 ? /^designated => (.+)$/m.exec(me.output)?.[1] : undefined
    // ad-hoc 签名的要求只认自己这一份，换不了
    if (!requirement || requirement.startsWith('cdhash')) throw new UpdateError('signature_mismatch', 'this app has no signer to compare with')
    const ok = await codesign(['--verify', '--deep', '--strict', `-R=${requirement}`, app])
    if (ok.code !== 0) throw new UpdateError('signature_mismatch', ok.output)
    this.staged = { version, app }
    this.set({ phase: 'ready', version, error: null })
  }

  /** 「重启并更新」。没有准备好的就什么也不做。 */
  restart(): boolean {
    if (!this.staged) return false
    this.reopen = true
    this.deps.quit()
    return true
  }

  dismissUpdated(): void { this.set({ updatedTo: null }) }

  /** will-quit：有准备好的就留一个脚本，等自己退出后换上。 */
  onQuit(): void {
    this.stop()
    if (!this.staged || !this.bundle || this.launched || !fs.existsSync(this.staged.app)) return
    this.launched = true
    const args = ['-c', SWAP_SCRIPT, 'agent24-update', String(this.deps.pid), this.bundle, this.staged.app, this.reopen ? '1' : '0']
    if (this.deps.launch) this.deps.launch(args)
    else spawn('/bin/sh', args, { detached: true, stdio: 'ignore' }).unref()
  }
}

export class UpdateError extends Error {
  constructor(readonly code: NonNullable<AppUpdateState['error']>, message: string) { super(message) }
}
