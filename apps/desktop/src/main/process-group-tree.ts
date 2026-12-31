// POSIX process-group control for a sidecar main spawns `detached` (WeKnora Lite).
// Moved from the former Open Design launcher, which the kernel replaced.
import type { SidecarTreeController } from './sidecar-manager'

export type KillFn = (pid: number, signal: NodeJS.Signals | 0) => unknown

const errnoCode = (error: unknown): string | undefined => (error as NodeJS.ErrnoException | null)?.code

/**
 * Signals the launcher's own process group. The launcher is spawned `detached`, so its
 * pgid equals its pid and the group holds the launcher plus the daemon and web sidecars
 * it starts (they do not detach on POSIX).
 *
 * - graceful: SIGTERM to the launcher pid only. A group-wide TERM would hit web and daemon
 *   at once and defeat the launcher's ordered shutdown (web first, then daemon).
 * - force: SIGKILL to `-pgid`. Only safe for a group this host created, which is why the
 *   controller is bound to one launcher and retires itself.
 * - empty: `kill(-pgid, 0)` reports ESRCH. EPERM means some member exists, so not empty.
 *
 * After the group has been observed empty the controller is retired and sends nothing
 * more: the kernel may hand the same pgid to an unrelated group later.
 */
export class PosixProcessGroupTree implements SidecarTreeController {
  private retired = false

  constructor(
    private readonly pid: number,
    private readonly kill: KillFn = (target, signal) => process.kill(target, signal),
  ) {
    if (!Number.isInteger(pid) || pid < 2) throw new Error('process group id is invalid')
  }

  async signal(force: boolean): Promise<void> {
    if (this.retired) return
    if (!force) {
      if (await this.isEmpty()) return
      try { this.kill(this.pid, 'SIGTERM') } catch (error) {
        if (errnoCode(error) !== 'ESRCH') throw error
      }
      return
    }
    // Do not SIGKILL a group that is already gone: its id could belong to someone else now.
    if (await this.isEmpty()) return
    try { this.kill(-this.pid, 'SIGKILL') } catch (error) {
      if (errnoCode(error) !== 'ESRCH') throw error
      this.retired = true
    }
  }

  async isEmpty(): Promise<boolean> {
    if (this.retired) return true
    try {
      this.kill(-this.pid, 0)
      return false
    } catch (error) {
      const code = errnoCode(error)
      if (code === 'ESRCH') {
        this.retired = true
        return true
      }
      if (code === 'EPERM') return false
      throw error
    }
  }
}
