// The running daemon's declared module operations, shared by the renderer
// proxy and the module-write IPCs (module-operations.ts).

import { daemonConnection } from './backend-manager'
import { proxyError, proxyRequest } from './backend-proxy'
import { createModuleOperations } from './module-operations'

export const daemonModuleOperations = createModuleOperations(() => {
  const conn = daemonConnection()
  if (!conn) return Promise.resolve(proxyError('backend_not_ready', 'Backend daemon is not ready (no announced port or credential)'))
  return proxyRequest(conn, { method: 'GET', path: '/api/v1/os' })
})
