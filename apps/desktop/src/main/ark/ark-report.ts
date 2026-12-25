// ADR-038: Ark is desktop-owned, same as Open Design. Main reports its state;
// the renderer never sees this path or the ProductHost credential.
// Heartbeat, dedupe and the capabilities-mode skip are OpenDesignStatusReporter.

import http from 'node:http'
import type { ArkStatus } from '../../shared/ark-types'
import type { ComponentState } from '../../shared/component-state'
import type { DaemonAuthMode, DaemonConnection } from '../backend-manager'
import { ARK_RUNTIMES } from './ark-manifest'
import {
  OpenDesignStatusReporter,
  sanitizeReportReason,
} from '../open-design-report'

export const ARK_REPORT_PATH = '/api/v1/components/ark/report'

const VERSION_PATTERN = /^[A-Za-z0-9._+-]{1,64}$/

export interface ArkReport {
  state: ComponentState
  version?: string
  reason?: string
}

/** Version embedded in the Kiwix runtime archive name for this arch. Omitted when the manifest has none. */
export function arkRuntimeVersion(arch: string): string | undefined {
  const entry = ARK_RUNTIMES.find((item) => item.arch === arch)
  const version = entry?.url.match(/-(\d+\.\d+\.\d+)\.tar\.gz$/)?.[1]
  return version && VERSION_PATTERN.test(version) ? version : undefined
}

function cleanVersion(version: string | null | undefined): string | undefined {
  if (!version || !VERSION_PATTERN.test(version)) return undefined
  return version
}

/**
 * Reader missing → absent. Download in progress → installing.
 * Reader on disk but not running → installed. Reader process up → ready.
 * An error → failed, with the error text sanitized. Version is the runtime's,
 * and is left off while absent or installing.
 */
export function mapArkReport(status: ArkStatus, version?: string | null): ArkReport {
  let report: ArkReport
  if (status.state === 'error') {
    const reason = sanitizeReportReason(status.error ?? undefined)
    report = reason ? { state: 'failed', reason } : { state: 'failed' }
  } else if (status.state === 'downloading') {
    report = { state: 'installing' }
  } else if (status.serverUrl) {
    report = { state: 'ready' }
  } else if (status.runtimeInstalled) {
    report = { state: 'installed' }
  } else {
    report = { state: 'absent' }
  }
  const kept = report.state === 'absent' || report.state === 'installing'
    ? undefined
    : cleanVersion(version)
  if (kept) report.version = kept
  return report
}

/** POST the report with main's daemon credential. Resolves with the HTTP status; network errors reject. */
export function postArkReport(
  connection: DaemonConnection,
  body: ArkReport,
  deadlineMs: number = 10_000,
): Promise<number> {
  const payload = JSON.stringify(body)
  return new Promise((resolve, reject) => {
    const req = http.request({
      host: '127.0.0.1',
      port: connection.port,
      method: 'POST',
      path: ARK_REPORT_PATH,
      headers: {
        ...connection.authHeaders,
        'Content-Type': 'application/json',
        'Content-Length': Buffer.byteLength(payload),
      },
      timeout: 5_000,
    }, (res) => {
      res.resume()
      res.on('error', () => reject(new Error('ark report response failed')))
      res.on('end', () => resolve(res.statusCode ?? 0))
    })
    const deadline = setTimeout(() => req.destroy(new Error('ark report missed its deadline')), deadlineMs)
    deadline.unref?.()
    req.on('close', () => clearTimeout(deadline))
    req.on('error', reject)
    req.on('timeout', () => req.destroy(new Error('ark report timed out')))
    req.end(payload)
  })
}

export interface ArkReporterDeps {
  snapshot: () => ArkReport
  connection: () => DaemonConnection | null
  authMode?: () => DaemonAuthMode | null
  send?: (connection: DaemonConnection, body: ArkReport) => Promise<number>
  log?: (message: string) => void
  info?: (message: string) => void
}

/** State changes via `notify`, plus the 30s heartbeat inside {@link OpenDesignStatusReporter}. */
export class ArkStatusReporter {
  private readonly inner: OpenDesignStatusReporter

  constructor(deps: ArkReporterDeps) {
    this.inner = new OpenDesignStatusReporter({
      snapshot: deps.snapshot,
      connection: deps.connection,
      authMode: deps.authMode,
      send: (connection, body) => (deps.send ?? postArkReport)(connection, body),
      log: deps.log ?? ((message) => console.warn(`[ark-report] ${message}`)),
      info: deps.info ?? ((message) => console.info(`[ark-report] ${message}`)),
    })
  }

  start(): void {
    this.inner.start()
  }

  notify(): void {
    this.inner.notify()
  }

  reportNow(): void {
    this.inner.reportNow()
  }

  stop(): void {
    this.inner.stop()
  }
}
