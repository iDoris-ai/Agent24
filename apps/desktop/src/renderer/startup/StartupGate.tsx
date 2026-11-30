import { useEffect, useState } from 'react'
import type { BackendStartupResult } from '../../shared/ipc-types'
import { STARTUP_GATE_SLOW_MS } from '../../shared/startup-gate'
import { App } from '../App'
import './startup-gate.css'

const POLL_MS = 250

/** Once the usable connection has been seen, the business UI stays mounted. */
let opened = false

export function resetStartupGateForTests(): void {
  opened = false
}

function prefersReducedMotion(): boolean {
  return typeof window.matchMedia === 'function'
    && window.matchMedia('(prefers-reduced-motion: reduce)').matches
}

const CLOSED: BackendStartupResult = { connected: false, startupFailure: null, refusal: null }

export function StartupGate(): JSX.Element {
  const [open, setOpen] = useState(opened)
  const [snap, setSnap] = useState<BackendStartupResult | null>(null)
  const [slow, setSlow] = useState(false)
  const [reduced, setReduced] = useState(prefersReducedMotion)

  useEffect(() => {
    if (typeof window.matchMedia !== 'function') return
    const mq = window.matchMedia('(prefers-reduced-motion: reduce)')
    const onChange = () => setReduced(mq.matches)
    mq.addEventListener?.('change', onChange)
    return () => mq.removeEventListener?.('change', onChange)
  }, [])

  useEffect(() => {
    if (open) return
    let stop = false
    let poll = 0
    const arm = window.setTimeout(() => {
      if (!stop && !opened) setSlow(true)
    }, STARTUP_GATE_SLOW_MS)
    const finish = () => {
      stop = true
      window.clearTimeout(arm)
      window.clearInterval(poll)
    }
    const read = () => {
      if (stop || opened) return
      const ask = window.agent24?.backendStartup
      if (!ask) {
        if (!stop) setSnap(CLOSED)
        return
      }
      void ask().then((next) => {
        if (stop || opened) return
        if (next?.connected) {
          opened = true
          finish()
          setOpen(true)
          return
        }
        setSnap(next ?? CLOSED)
      }).catch(() => {
        if (!stop && !opened) setSnap(CLOSED)
      })
    }
    const unsubscribe = window.agent24?.onBackendReady?.(read)
    read()
    poll = window.setInterval(read, POLL_MS)
    return () => { unsubscribe?.(); finish() }
  }, [open])

  // The shell (real navigation, three columns) is mounted immediately.
  // Business pages wait until the usable connection has been seen.
  return (
    <App
      rememberPage
      backendReady={open}
      startup={open ? null : {
        slow,
        failure: snap?.startupFailure ?? null,
        refusal: snap?.refusal ?? null,
        reduced,
      }}
    />
  )
}
