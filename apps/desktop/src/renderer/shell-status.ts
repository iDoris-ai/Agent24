/** While `/api/v1/health` answers, the top bar waits this long before asking again. */
export const SHELL_HEALTH_QUIET_MS = 30_000
/** While health is down, recovery stays on the previous cadence. */
export const SHELL_HEALTH_RECOVERY_MS = 5_000
/** Settings dispatches this after a saved default chat model. */
export const CHAT_DEFAULT_MODEL_EVENT = 'agent24:chat-default-model'

export function shellHealthDelayMs(ok: boolean): number {
  return ok ? SHELL_HEALTH_QUIET_MS : SHELL_HEALTH_RECOVERY_MS
}
