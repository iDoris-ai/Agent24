// Design 页（Open Design）主进程与界面共用的类型。Open Design 由内核按锁托管：
// 安装、起停、端口都在内核；桌面只调 install / ensure，打开内核给的地址。

export type DesignState =
  /** 正在向内核查询。 */
  | 'checking'
  /** 内核说本平台没有这个模块的资产（`platform_unsupported`）：不出现安装按钮。 */
  | 'unsupported'
  /** 没装，显示安装入口。 */
  | 'absent'
  /** 内核正在后台安装，`progress` 是进度。 */
  | 'installing'
  /** 安装失败，`failure` 是内核的固定码（拿不到时为 null），可重试。 */
  | 'failed'
  /** 已装，内核正在启动。 */
  | 'starting'
  /** 已就绪，`url` 是内核给的地址。 */
  | 'ready'
  /** 其它错误（内核不可达、启动失败等），`error` 是说明，可重试。 */
  | 'error'

export interface DesignProgress {
  phase: 'downloading' | 'unpacking' | 'verifying'
  /** 只在下载阶段、且内核报了数时有。 */
  receivedBytes: number | null
  totalBytes: number | null
}

export interface DesignStatus {
  state: DesignState
  progress: DesignProgress | null
  failure: string | null
  url: string | null
  error: string | null
}
