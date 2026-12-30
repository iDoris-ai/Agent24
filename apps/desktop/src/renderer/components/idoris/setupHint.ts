// SW-5: everything the desktop shows about the model gateway comes from its
// component row (GET /api/v1/components). The engine list, the connect-time
// inventory probe and the operation polling are gone; the row's own state and
// reason decide the label, the tone and the one offered action.

import type { ComponentView } from '../componentApi'

/** The notice the gateway row calls for, if any. */
export type GatewayHint = 'preparing' | 'engineMissing'

export function gatewayHint(component: ComponentView): GatewayHint | null {
  switch (component.state) {
    case 'starting':
    case 'installing':
      return 'preparing'
    case 'degraded':
      return component.reason === 'engine_not_installed' ? 'engineMissing' : 'preparing'
    default:
      return null
  }
}

export type GatewayLabelKey =
  | 'state.not_installed'
  | 'state.preparing'
  | 'state.engineMissing'
  | 'state.installed'
  | 'state.running'
  | 'state.stopped'
  | 'state.failed'
  | 'state.stopping'
  | 'state.incompatible'

/** The short state label: ready reads as running; starting / installing and
 *  a degraded row with an unrecognised reason read as 「准备中」; a degraded
 *  row whose reason is engine_not_installed prompts the missing oMLX. */
export function gatewayLabelKey(component: ComponentView): GatewayLabelKey {
  switch (component.state) {
    case 'absent': return 'state.not_installed'
    case 'installing':
    case 'starting': return 'state.preparing'
    case 'installed': return 'state.installed'
    case 'ready': return 'state.running'
    case 'degraded': return component.reason === 'engine_not_installed' ? 'state.engineMissing' : 'state.preparing'
    case 'stopping': return 'state.stopping'
    case 'stopped': return 'state.stopped'
    case 'failed': return 'state.failed'
    case 'incompatible': return 'state.incompatible'
  }
}

export type GatewayTone = 'neutral' | 'success' | 'warning' | 'danger'

// State colour on a neutral tag; never gold (VI「状态」).
export function gatewayTone(component: ComponentView): GatewayTone {
  switch (component.state) {
    case 'ready': return 'success'
    case 'installing':
    case 'starting':
    case 'degraded': return 'warning'
    case 'failed': return 'danger'
    default: return 'neutral'
  }
}

/** The one action offered for a row that is not running: install when
 *  absent, start when installed / stopped / failed (the kernel allows start
 *  from exactly those states). */
export function gatewayAction(component: ComponentView): 'install' | 'start' | null {
  switch (component.state) {
    case 'absent': return 'install'
    case 'installed':
    case 'stopped':
    case 'failed': return 'start'
    default: return null
  }
}
