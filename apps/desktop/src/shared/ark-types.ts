// 方舟 Ark：离线求生知识库（可选模块）。主进程与界面共用的类型。
//
// 资料（ZIM 文件）和阅读器 kiwix-serve 都不进安装包，打开模块时从 Kiwix 官方
// 在线下载，按清单里的 sha256 校验后放进 ~/.agent24/components/ark/。

/** 一个资料包。`default: true` 的属于「求生基础包」，点「获取」时一并下载。 */
export interface ArkPackView {
  id: string
  /** 三语名称与一句话说明，界面按当前语言取。 */
  title: { en: string; zh: string; th: string }
  summary: { en: string; zh: string; th: string }
  /** 内容语言，如 'zh'、'en'。 */
  lang: string
  bytes: number
  default: boolean
  installed: boolean
}

export type ArkState =
  /** 什么都没装。 */
  | 'absent'
  /** 正在下载（阅读器或某个资料包）。 */
  | 'downloading'
  /** 阅读器和至少一个资料包已就绪，可以打开。 */
  | 'ready'
  /** 上次下载或打开失败，`error` 里有原因。 */
  | 'error'
  /** 这个平台没有阅读器（目前只有 macOS 版）。 */
  | 'unsupported'

export interface ArkProgress {
  /** 正在下载的条目：'runtime' 或资料包 id。 */
  item: string
  receivedBytes: number
  totalBytes: number
  /** 本次任务里第几个 / 共几个，从 1 开始。 */
  index: number
  count: number
}

export interface ArkStatus {
  state: ArkState
  runtimeInstalled: boolean
  packs: ArkPackView[]
  progress: ArkProgress | null
  error: string | null
  /** 阅读器正在运行时的本机地址（内核给的 `ui.url`），例如 http://127.0.0.1:52811/ ；没跑时为 null。 */
  serverUrl: string | null
  /** 内核正在启动阅读器，还没就绪。 */
  starting: boolean
}

/** preload 暴露在 window.agent24 上的方舟接口。 */
export interface ArkApi {
  arkStatus(): Promise<ArkStatus>
  /** 下载阅读器 + 所有 default 资料包（已装的跳过）。立即返回当前状态，进度走 onArkProgress。 */
  arkInstallDefault(): Promise<ArkStatus>
  /** 下载单个资料包（阅读器没装会先装阅读器）。 */
  arkInstallPack(id: string): Promise<ArkStatus>
  arkRemovePack(id: string): Promise<ArkStatus>
  /** 取消正在进行的下载；已下的部分保留，下次续传。 */
  arkCancel(): Promise<ArkStatus>
  /** 启动（或复用）本机阅读器，并在应用内窗口打开。 */
  arkOpen(): Promise<ArkStatus>
  /** 方舟页面打开：按需启动阅读器，页面开着期间算「在用」。 */
  arkEnter(): Promise<ArkStatus>
  /** 方舟页面关闭：不再算「在用」，空闲一段时间后内核自动停掉阅读器。 */
  arkLeave(): Promise<void>
  onArkProgress(cb: (status: ArkStatus) => void): () => void
}
