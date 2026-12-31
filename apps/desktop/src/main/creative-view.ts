// The Design page's embedded view (a WebContentsView in the main window) and the
// rules for what it may navigate to. The address comes from the kernel (`ui.url`).

export const CREATIVE_SESSION_PARTITION = 'persist:agent24-creative'

export type CreativeUrlDisposition = 'same-origin' | 'external-http' | 'blocked'

export class CreativeViewRequestFence {
  private generation = 0
  private desiredVisible = false

  begin(): number {
    this.desiredVisible = true
    this.generation += 1
    return this.generation
  }

  invalidate(): void {
    this.desiredVisible = false
    this.generation += 1
  }

  isCurrent(generation: number): boolean {
    return this.desiredVisible && this.generation === generation
  }

  wantsVisible(): boolean {
    return this.desiredVisible
  }
}

/**
 * Whether the Creative view must (re)load. A new Open Design instance may reuse the previous port, so
 * an origin match alone would leave the old instance's page on screen.
 */
export function shouldReloadCreativeView(input: {
  forceReload: boolean
  currentUrl: string
  origin: string
  loadedInstanceId: string | null
  instanceId: string | undefined
}): boolean {
  if (input.forceReload) return true
  if (input.instanceId !== undefined && input.instanceId !== input.loadedInstanceId) return true
  return classifyCreativeUrl(input.currentUrl, input.origin) !== 'same-origin'
}

export async function loadCreativeView(input: Parameters<typeof shouldReloadCreativeView>[0] & {
  loadURL: (url: string) => Promise<unknown>
  isCurrent: () => boolean
  rememberInstance: (instanceId: string | null) => void
}): Promise<void> {
  if (!shouldReloadCreativeView(input)) return
  await input.loadURL(input.origin)
  if (input.isCurrent()) input.rememberInstance(input.instanceId ?? null)
}

export function classifyCreativeUrl(candidate: string, allowedOrigin: string): CreativeUrlDisposition {
  let url: URL
  let allowed: URL
  try {
    url = new URL(candidate)
    allowed = new URL(allowedOrigin)
  } catch {
    return 'blocked'
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return 'blocked'
  if (url.origin === allowed.origin) return 'same-origin'
  return 'external-http'
}
