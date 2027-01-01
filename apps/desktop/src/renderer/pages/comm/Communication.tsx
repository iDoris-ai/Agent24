import { useCallback, useEffect, useRef, useState } from 'react'
import {
  CommApiError,
  createCommIdentity, importCommHome, setCommRelay, probeCommRelay,
  getCommStatus,
  installComm,
  addCommContact, renameCommContact, removeCommContact,
  exportCommIdentity,
  getCommStatus as pollCommStatus,
  listCommContacts,
  listCommGroups,
  type CommGroup,
  listCommHistory,
  getCommConversationHistory,
  listCommIdentities,
  pickCommBackup,
  restoreCommIdentity,
  revealCommExport,
  sendCommMessage,
  listCommRelays,
  startCommDaemon,
  stopCommDaemon,
  unlockComm,
  type CommContact,
  type CommHistoryItem,
  type CommDaemonStatus,
  type CommIdentity,
  type CommRelayConfig,
} from './api'
import { formatDateTime, translate, useT } from '../../i18n'
import { communicationMessages } from './Communication.i18n'
import './communication.css'
import { Badge, Button, ErrorNotice, IconButton } from '../../ui'
import { Icon } from '../../components/Icon'
import { ToolLoading, ToolNotice } from '../toolParts'
import { RELAY_SELF_HOST_GUIDE_URL, getDefaultRelays } from './relayDefaults'
import { parseRelayList } from '../../../shared/relay-list'
import { listComponents, type ComponentView } from '../../components/componentApi'
import { filterHumanCommMessages } from './history-filter'
import { ConversationList, CreateGroup, GroupChat, type ConversationSelection } from './GroupChat'

type HyphaePhase =
  | { kind: 'loading' }
  | { kind: 'error' }
  | { kind: 'ready'; component: ComponentView | null }

const STOPPABLE_REASONS = new Set(['backoff', 'gave_up', 'restarting', 'starting'])

function hyphaeTransitional(component: ComponentView | null): boolean {
  if (!component) return false
  return component.state === 'starting' || component.state === 'stopping'
    || (component.state === 'failed' && (component.reason === 'starting' || component.reason === 'backoff' || component.reason === 'restarting'))
}

function hyphaeStoppable(component: ComponentView | null): boolean {
  if (!component) return false
  return component.state === 'ready' || component.state === 'starting' || component.state === 'degraded' || component.state === 'stopping'
    || (component.state === 'failed' && STOPPABLE_REASONS.has(component.reason ?? ''))
}

function hyphaeLabel(component: ComponentView, t: (key: keyof typeof communicationMessages.en, vars?: Record<string, string | number>) => string): string {
  if (component.state === 'ready') return t('process.running')
  if (component.state === 'starting') return t('process.starting')
  if (component.state === 'stopped') {
    if (component.reason === 'locked') return t('process.locked')
    return component.reason === 'not_configured' ? t('process.notConfigured') : t('process.stopped')
  }
  if (component.state === 'failed') {
    if (component.reason === 'locked') return t('process.locked')
    if (component.reason === 'gave_up') return t('process.gaveUp')
    if (component.reason === 'backoff') return t('process.backoff')
    if (component.reason === 'starting') return t('process.starting')
    // The daemon refused the binary it found at start (ADR-038 §7.11).
    if (component.reason === 'signature_rejected') return t('component.signatureRejected')
    if (component.reason === 'hash_mismatch') return t('component.hashMismatch')
    return t('component.failed')
  }
  if (component.state === 'installing') return t('component.installing')
  if (component.state === 'degraded') return t('component.degraded')
  if (component.state === 'stopping') return t('component.stopping')
  if (component.state === 'absent') return t('component.absent')
  if (component.state === 'installed') return t('component.installed')
  if (component.state === 'incompatible') return t('component.incompatible')
  return component.state
}

type WriteAction = 'start' | 'stop' | 'unlock' | 'install' | 'create' | 'import' | 'relay' | 'export' | 'contact' | 'send' | 'restore' | 'relaySave' | 'relayProbe'
type LocalOutgoing = { id: string; peer: string; content: string; at: string; state: 'sending' | 'sent' } | { id: string; peer: string; content: string; at: string; state: 'failed'; error: string }

function recentPeer(items: CommHistoryItem[]): string | null {
  const latest = [...items].sort((a, b) => Date.parse(b.at) - Date.parse(a.at))[0]
  if (!latest) return null
  return latest.direction === 'out' ? latest.to || latest.from : latest.from
}

function relayValues(value: string): string[] {
  return value.split(/\r?\n/).map((relay) => relay.trim()).filter(Boolean)
}

/** Same rules as the main-process IPC gate (1..=8 distinct relays, wss:// or loopback ws://). */
function hasValidRelayList(value: string): boolean {
  return parseRelayList(relayValues(value)) !== null
}

/** Daemon states that settle on their own: the page polls until they do. */
const TRANSITIONAL_STATES = ['starting', 'backoff']
const POLL_INTERVAL_MS = 1000
const POLL_MAX_TICKS = 30

function messageOf(error: unknown, secret = ''): string {
  const text = error instanceof Error ? error.message : String(error)
  return secret ? text.split(secret).join('•••') : text
}

function shortNpub(npub: string): string {
  return npub.length > 20 ? `${npub.slice(0, 12)}…${npub.slice(-6)}` : npub
}

function reasonLabel(reason: string | null | undefined): string {
  if (!reason) return ''
  const labels: Record<string, keyof typeof communicationMessages.en> = {
    no_identity: 'reason.noIdentity', no_relay: 'reason.noRelay',
    keychain_unavailable: 'reason.keychainUnavailable', password_rejected: 'reason.passwordRejected',
    binary_rejected: 'reason.binaryRejected', misconfigured: 'reason.misconfigured',
    not_configured: 'reason.notConfigured', locked: 'reason.locked',
  }
  return translate(communicationMessages, labels[reason] ?? 'reason.other')
}

function mentionsKeychain(value: string | null | undefined): boolean {
  return typeof value === 'string' && value.includes('keychain_unavailable')
}

type GroupQuery = 'ready' | 'keychain' | 'locked' | 'skip'

/** Group list reads the keystore. Wait until communication is ready, and do not ask while the keychain is already reported unavailable. */
function groupQuery(input: {
  identities: CommIdentity[] | null
  daemon: CommDaemonStatus | null
  notConfigured: boolean
}): GroupQuery {
  const { identities, daemon, notConfigured } = input
  if (!daemon) return 'skip'
  const { state, reason } = daemon.process
  if (mentionsKeychain(reason)) return 'keychain'
  // A locked keystore uses the existing unlock path. Other locked reasons keep their own status text.
  if (reason === 'password_rejected' || reason === 'locked' || (state === 'locked' && !reason)) return 'locked'
  if (notConfigured || !identities?.some((identity) => identity.default)) return 'skip'
  if (state === 'locked' || state === 'not_configured' || reason === 'not_configured' || reason === 'no_identity') return 'skip'
  return 'ready'
}

function groupLockNotice(kind: 'keychain' | 'locked'): string {
  const keychain = kind === 'keychain'
  return translate(communicationMessages, keychain ? 'group.keychainUnavailable' : 'group.locked', {
    reason: translate(communicationMessages, keychain ? 'reason.keychainUnavailable' : 'reason.locked'),
    settings: translate(communicationMessages, 'chat.settings'),
    unlock: translate(communicationMessages, 'action.unlock'),
  })
}

function keystoreLockNotice(error: unknown): string | null {
  if (!(error instanceof CommApiError)) return null
  if (error.code === 'keychain_unavailable' || mentionsKeychain(error.message)) return groupLockNotice('keychain')
  if (error.code === 'locked') return groupLockNotice('locked')
  return null
}

function DaemonStatusView({ status, phase, fresh }: { status: CommDaemonStatus | null; phase: HyphaePhase; fresh: boolean }) {
  const t = useT(communicationMessages)
  const component = phase.kind === 'ready' ? phase.component : null
  const running = component?.state === 'ready'
  const spinning = hyphaeTransitional(component)
  const headline = phase.kind === 'loading' ? t('component.loading')
    : phase.kind === 'error' ? t('component.error')
    : component ? hyphaeLabel(component, t)
    : t('component.missing')
  const dataState = phase.kind === 'ready' ? (component?.state ?? 'missing') : phase.kind
  const process = status?.process
  const probe = status?.relay_probe
  const catchUp = status?.catch_up
  return (
    <div className="comm-status-grid">
      <section className="comm-status-item">
        <h3>{t('process.title')}</h3>
        <p><span className={`comm-state${fresh && running ? ' comm-state-running' : ''}`} data-state={dataState} aria-busy={spinning || undefined}>
          {spinning ? <span className="comm-spinner" data-testid="comm-spinner" aria-hidden="true" /> : <i className="comm-dot" aria-hidden="true" />}
          {headline}
        </span></p>
        {process?.reason && <p className="comm-muted">{t('process.reason', { code: process.reason, reason: reasonLabel(process.reason) })}</p>}
        {process && <p className="comm-muted">{t('process.metrics', { generation: process.generation, failures: process.consecutive_failures })}</p>}
        {!status && <p className="comm-muted">{t('process.unloaded')}</p>}
      </section>
      <section className="comm-status-item">
        <h3>{t('probe.title')}</h3>
        {probe ? <>
          <p>{probe.connected ? t('probe.success') : t('probe.failure')}</p>
          {probe.url && <p className="comm-muted">{probe.url}</p>}
          {probe.at_ms !== null && <p className="comm-muted">{t('probe.timestamp', { time: formatDateTime(probe.at_ms) })}</p>}
          {probe.error && <p className="comm-muted">{probe.error}</p>}
        </> : <p className="comm-muted">{t('probe.empty')}</p>}
      </section>
      <section className="comm-status-item">
        <h3>{t('catchUp.title')}</h3>
        <p>{catchUp?.state === 'incomplete' ? t('catchUp.incomplete') : t('catchUp.unknown')}</p>
        {catchUp && catchUp.last_incomplete_at_ms !== null && <p className="comm-muted">{t('catchUp.timestamp', { time: formatDateTime(catchUp.last_incomplete_at_ms) })}</p>}
      </section>
    </div>
  )
}

function ContactActions({ contact, disabled, onRename, onRemove }: {
  contact: CommContact
  disabled: boolean
  onRename: (name: string, nickname: string) => Promise<boolean>
  onRemove: (name: string) => Promise<boolean>
}) {
  const t = useT(communicationMessages)
  const [mode, setMode] = useState<'closed' | 'menu' | 'rename'>('closed')
  const [draft, setDraft] = useState(contact.nickname)
  const save = async () => {
    if (disabled || !draft.trim()) return
    if (await onRename(contact.nickname, draft.trim())) setMode('closed')
  }
  if (mode === 'rename') return <form className="comm-contact-edit" onSubmit={(event) => { event.preventDefault(); void save() }}>
    <input autoFocus aria-label={t('contact.newNickname')} value={draft} disabled={disabled}
      onChange={(event) => setDraft(event.target.value)} onKeyDown={(event) => {
        if (event.nativeEvent.isComposing || event.keyCode === 229) return
        if (event.key === 'Escape') { event.preventDefault(); setMode('closed') }
        if (event.key === 'Enter') { event.preventDefault(); void save() }
      }} />
    <Button type="submit" size="sm" disabled={disabled || !draft.trim()}>{t('contact.save')}</Button>
    <Button type="button" size="sm" variant="ghost" disabled={disabled} onClick={() => setMode('closed')}>{t('contact.cancel')}</Button>
  </form>
  return <div className="comm-contact-actions">
    <IconButton type="button" size="sm" variant="ghost" aria-label={t('contact.actions', { name: contact.nickname })} title={t('contact.actions', { name: contact.nickname })} aria-expanded={mode === 'menu'} disabled={disabled}
      onClick={() => setMode(mode === 'menu' ? 'closed' : 'menu')}><Icon name="more" /></IconButton>
    {mode === 'menu' && <div className="comm-menu comm-contact-menu">
      <button type="button" disabled={disabled} onClick={() => { setDraft(contact.nickname); setMode('rename') }}><Icon name="edit" />{t('contact.rename')}</button>
      <button type="button" className="comm-menu-danger" disabled={disabled} title={t('contact.removeDetail')} onClick={() => { setMode('closed'); void onRemove(contact.nickname) }}><Icon name="trash" />{t('contact.remove')}</button>
    </div>}
  </div>
}

export default function CommunicationPage() {
  const t = useT(communicationMessages)
  const [identities, setIdentities] = useState<CommIdentity[] | null>(null)
  const [contacts, setContacts] = useState<CommContact[] | null>(null)
  const [relays, setRelays] = useState<CommRelayConfig | null>(null)
  const [daemon, setDaemon] = useState<CommDaemonStatus | null>(null)
  const [hyphaePhase, setHyphaePhase] = useState<HyphaePhase>({ kind: 'loading' })
  const [loadError, setLoadError] = useState<string | null>(null)
  const [loadErrorDetails, setLoadErrorDetails] = useState<string | null>(null)
  const [notConfigured, setNotConfigured] = useState<{ kind: 'binary' | 'identity' | 'config'; detail: string } | null>(null)
  const [refreshing, setRefreshing] = useState(false)
  const [pending, setPending] = useState<WriteAction | null>(null)
  const [remember, setRemember] = useState(false)
  const [actionError, setActionError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [exportedPath, setExportedPath] = useState<string | null>(null)
  const [warnings, setWarnings] = useState<string[]>([])
  const [nickname, setNickname] = useState('')
  const [importOpen, setImportOpen] = useState(false)
  const defaults = getDefaultRelays()
  const [selectedRelay, setSelectedRelay] = useState('')
  const [handshakeFailed, setHandshakeFailed] = useState(false)
  const [unlockFailed, setUnlockFailed] = useState(false)
  const [unlockError, setUnlockError] = useState<string | null>(null)
  const [copied, setCopied] = useState<string | null>(null)
  const [contactName, setContactName] = useState('')
  const [contactNpub, setContactNpub] = useState('')
  const [contactRole, setContactRole] = useState('')
  const [contactError, setContactError] = useState<string | null>(null)
  const [contactNotice, setContactNotice] = useState<string | null>(null)
  const [copyFeedback, setCopyFeedback] = useState<string | null>(null)
  const [relayDraft, setRelayDraft] = useState('')
  const relayDraftDirty = useRef(false)
  const [messageText, setMessageText] = useState('')
  const contactNameRef = useRef<HTMLInputElement>(null)
  const [restore, setRestore] = useState<{ ticket: string; fileName: string } | null>(null)
  const [restoreNickname, setRestoreNickname] = useState('')
  const [restoreDefault, setRestoreDefault] = useState(false)
  const [history, setHistory] = useState<CommHistoryItem[] | null>(null)
  const [settingsOpen, setSettingsOpen] = useState(false)
  const [contactSearch, setContactSearch] = useState('')
  const [selection, setSelection] = useState<ConversationSelection>(null)
  const selectedPeer = selection?.kind === 'peer' ? selection.id : null
  const setSelectedPeer = useCallback((peer: string | null) => setSelection(peer ? { kind: 'peer', id: peer } : null), [])
  const [groups, setGroups] = useState<CommGroup[]>([])
  const selectedGroup = selection?.kind === 'group' ? groups.find(group => group.group_id === selection.id) : undefined
  const [groupError, setGroupError] = useState<string | null>(null)
  const [keystoreBlocked, setKeystoreBlocked] = useState(false)
  const [groupRefreshTick, setGroupRefreshTick] = useState(0)
  const [addOpen, setAddOpen] = useState(false)
  const [createGroupOpen, setCreateGroupOpen] = useState(false)
  const groupsReady = useRef(false)
  const loadGroups = useCallback(async (force = false) => {
    if (!force && !groupsReady.current) return
    try {
      const items = await listCommGroups()
      if (!mounted.current) return
      setGroups(items)
      setGroupError(null)
      setKeystoreBlocked(false)
      setGroupRefreshTick(tick => tick + 1)
    } catch (error) {
      if (!mounted.current) return
      const notice = keystoreLockNotice(error)
      if (notice) { setKeystoreBlocked(true); setGroupError(notice); return }
      setGroupError(translate(communicationMessages, 'group.loadFailed', { message: messageOf(error) }))
    }
  }, [])
  const [conversationHistory, setConversationHistory] = useState<CommHistoryItem[] | null>(null)
  const [localOutgoing, setLocalOutgoing] = useState<LocalOutgoing[]>([])
  const streamRef = useRef<HTMLDivElement>(null)
  const streamWasAtBottom = useRef(true)
  // The peer on screen now; a late reply for an earlier peer must not land.
  const selectedPeerRef = useRef<string | null>(null)
  const lastStreamPeer = useRef<string | null>(null)
  // A stale choice (no longer offered after a refresh) falls back to the default option.
  const relayOptions = [...defaults.map((relay) => relay.url), ...(relays?.relays ?? [])]
  const relayUrl = (selectedRelay && relayOptions.includes(selectedRelay) ? selectedRelay : '')
    || (relays?.configured ? relays.relays[0] : '') || defaults[0]?.url || ''
  const sequence = useRef(0)
  const followTick = useRef(0)
  const mounted = useRef(false)

  const refresh = useCallback(async () => {
    const token = ++sequence.current
    setRefreshing(true)
    setLoadError(null)
    setLoadErrorDetails(null)
    const results = await Promise.allSettled([
      listCommIdentities(), listCommContacts(), listCommRelays(), getCommStatus(),
    ])
    if (!mounted.current || token !== sequence.current) return
    const failures: string[] = []
    const setupMessages: string[] = []
    // The daemon reports setup prerequisites and configuration errors with
    // `not_configured`; their messages determine the guidance below.
    const fail = (key: 'error.identities' | 'error.contacts' | 'error.relays' | 'error.process', reason: unknown) => {
      if (reason instanceof CommApiError && reason.code === 'not_configured') { setupMessages.push(reason.message); return }
      failures.push(translate(communicationMessages, key, { message: messageOf(reason) }))
    }
    if (results[0].status === 'fulfilled') setIdentities(results[0].value)
    else fail('error.identities', results[0].reason)
    if (results[1].status === 'fulfilled') {
      setContacts(results[1].value)
    }
    else fail('error.contacts', results[1].reason)
    if (results[2].status === 'fulfilled') {
      setRelays(results[2].value)
      // A save or an in-progress edit owns the textarea; a late read must not wipe it.
      if (!relayDraftDirty.current) setRelayDraft(results[2].value.relays.join('\n'))
    }
    else fail('error.relays', results[2].reason)
    if (results[3].status === 'fulfilled') setDaemon(results[3].value)
    else fail('error.process', results[3].reason)
    // "Not installed" comes from the structured status; the message match only
    // covers older daemons, whose wording named the binary.
    const statusNow = results[3].status === 'fulfilled' ? results[3].value : null
    const notInstalled = statusNow?.process.state === 'not_configured' && statusNow.installable === true
    setNotConfigured(setupMessages.length === 0 ? null : {
      kind: notInstalled ? 'binary'
        : setupMessages.some((m) => /A24_COMM_|not a recognized|misconfigur|invalid|malformed|unsupported|unrecognized/i.test(m))
          ? 'config' : setupMessages.some((m) => /hyphae binary|A24_HYPHAE_BIN/i.test(m)) ? 'binary' : 'identity',
      detail: [...new Set(setupMessages)].join(translate(communicationMessages, 'error.separator')),
    })
    setLoadError(failures.length ? translate(communicationMessages, 'error.refresh') : null)
    setLoadErrorDetails(failures.length ? failures.join(translate(communicationMessages, 'error.separator')) : null)
    try {
      const list = await listComponents()
      if (!mounted.current || token !== sequence.current) return
      setHyphaePhase({ kind: 'ready', component: list.find((item) => item.id === 'hyphae') ?? null })
    } catch {
      if (!mounted.current || token !== sequence.current) return
      setHyphaePhase({ kind: 'error' })
    }
    if (!mounted.current || token !== sequence.current) return
    const decision = groupQuery({
      identities: results[0].status === 'fulfilled' ? results[0].value : null,
      daemon: results[3].status === 'fulfilled' ? results[3].value : null,
      notConfigured: setupMessages.length > 0,
    })
    groupsReady.current = decision === 'ready'
    if (decision === 'keychain' || decision === 'locked') {
      setKeystoreBlocked(true)
      setGroupError(groupLockNotice(decision))
    } else if (decision === 'skip') {
      setKeystoreBlocked(false)
      setGroupError(null)
    } else {
      void loadGroups()
    }
    setRefreshing(false)
  }, [loadGroups])

  const loadHistory = useCallback(async () => {
    try {
      const items = await listCommHistory(200)
      if (mounted.current) {
        const filtered = filterHumanCommMessages(items)
        setHistory(filtered)
        const peer = recentPeer(filtered)
        setSelection(current => current ?? (peer ? { kind: 'peer', id: peer } : null))
      }
    } catch {
      // The list is a convenience; the status cards already report real failures.
      if (mounted.current) setHistory(null)
    }
  }, [])

  const loadConversation = useCallback(async (peer: string | null) => {
    if (!peer) { setConversationHistory(null); return }
    try {
      const items = await getCommConversationHistory(contacts?.find((item) => item.npub === peer)?.nickname ?? peer)
      if (mounted.current && selectedPeerRef.current === peer) {
        const filtered = filterHumanCommMessages(items)
        setConversationHistory(filtered)
        setLocalOutgoing((pendingItems) => pendingItems.filter((local) => local.peer !== peer || local.state === 'failed' || !filtered.some((item) => item.direction === 'out' && item.content === local.content && Math.abs(Date.parse(item.at) - Date.parse(local.at)) < 120_000)))
      }
    } catch {
      if (mounted.current && selectedPeerRef.current === peer) setConversationHistory(null)
    }
  }, [contacts])

  useEffect(() => { selectedPeerRef.current = selectedPeer; void loadConversation(selectedPeer) }, [selectedPeer, contacts, loadConversation])

  useEffect(() => {
    const stream = streamRef.current
    if (!stream) return
    if (lastStreamPeer.current !== selectedPeer || streamWasAtBottom.current) stream.scrollTop = stream.scrollHeight
    lastStreamPeer.current = selectedPeer
  }, [selectedPeer, conversationHistory, localOutgoing])

  useEffect(() => {
    const poll = () => {
      if (document.visibilityState !== 'visible') return
      void loadHistory()
      void loadGroups()
      if (selectedPeer) void loadConversation(selectedPeer)
    }
    const timer = setInterval(poll, 10_000)
    const onVisibility = poll
    document.addEventListener('visibilitychange', onVisibility)
    return () => { clearInterval(timer); document.removeEventListener('visibilitychange', onVisibility) }
  }, [loadHistory, loadConversation, loadGroups, selectedPeer])

  useEffect(() => {
    mounted.current = true
    void refresh()
    void loadHistory()
    return () => { mounted.current = false; sequence.current++ }
  }, [refresh, loadHistory])

  // `starting` becomes `running` on its own once the child has stayed alive
  // for a few seconds; keep the card current until the state settles (bounded).
  const processState = daemon?.process.state
  const componentFollow = hyphaePhase.kind === 'ready' && hyphaeTransitional(hyphaePhase.component)
  useEffect(() => {
    const followProcess = Boolean(processState && TRANSITIONAL_STATES.includes(processState))
    if (!followProcess && !componentFollow) return
    let ticks = 0
    const timer = setInterval(() => {
      ticks += 1
      if (ticks > POLL_MAX_TICKS) { clearInterval(timer); return }
      const token = sequence.current
      const tick = ++followTick.current // a slower earlier tick must not overwrite a later one
      pollCommStatus().then((next) => { if (mounted.current) setDaemon(next) }).catch(() => undefined)
      listComponents().then((list) => {
        if (!mounted.current || token !== sequence.current || tick !== followTick.current) return
        setHyphaePhase({ kind: 'ready', component: list.find((item) => item.id === 'hyphae') ?? null })
      }).catch(() => {
        if (!mounted.current || token !== sequence.current || tick !== followTick.current) return
        setHyphaePhase({ kind: 'error' })
      })
    }, POLL_INTERVAL_MS)
    return () => clearInterval(timer)
  }, [processState, componentFollow])

  const runAction = async (action: WriteAction) => {
    if (pending) return
    const token = ++sequence.current // invalidate a read already in flight
    setPending(action)
    setActionError(null)
    setNotice(null)
    setExportedPath(null)
    if (action === 'unlock') setUnlockError(null)
    try {
      if (action === 'install') {
        const result = await installComm()
        if (mounted.current && token === sequence.current) {
          setNotice(result.restart_required ? t('notice.restart', { reason: result.reason ?? '' }) : t('notice.installed'))
        }
      } else if (action === 'create') {
        await createCommIdentity(nickname.trim())
      } else if (action === 'import') {
        await importCommHome()
      } else if (action === 'relay') {
        // PUT replaces the whole list server-side (and restarts the daemon):
        // keep the existing entries, and skip the write if nothing changes.
        const existing = relays?.configured ? relays.relays : []
        if (existing[0] !== relayUrl) {
          await setCommRelay([relayUrl, ...existing.filter((url) => url !== relayUrl)].slice(0, 8))
        }
        setHandshakeFailed(true)
        const probe = await probeCommRelay(relayUrl)
        if (probe.connected) setHandshakeFailed(false)
        if (!probe.connected) throw new Error(`${t('probe.failure')}${probe.error ? `: ${probe.error}` : ''}`)
        if (mounted.current && token === sequence.current) setNotice(t('probe.success'))
      } else if (action === 'start') {
        await startCommDaemon()
        if (mounted.current && token === sequence.current) setNotice(t('notice.start'))
      } else if (action === 'stop') {
        await stopCommDaemon()
        if (mounted.current && token === sequence.current) setNotice(t('notice.stop'))
      } else {
        const result = await unlockComm(remember)
        if (mounted.current && token === sequence.current) {
          setNotice(result.remembered ? t('notice.remembered') : t('notice.session'))
          setUnlockFailed(false)
          setKeystoreBlocked(false)
        }
      }
    } catch (error) {
      if (mounted.current && token === sequence.current) {
        const code = typeof error === 'object' && error !== null && 'code' in error
          ? error.code : undefined
        // Dismissing a native step (folder picker, confirm, password window) is not an error.
        if (code === 'cancelled') return
        if (action === 'unlock') {
          setUnlockFailed(true)
          // A rejected password is retried inside main's window; reaching here
          // means the keystore could not be unlocked for another reason.
        }
        // The bytes matched the lock but D2a did not pass; usually an offline notarization check.
        if (action === 'install' && code === 'hyphae_signature_rejected') {
          setActionError(t('error.signatureRejected'))
          return
        }
        const knownCodes = ['binary_rejected', 'not_configured', 'locked', 'password_rejected', 'keychain_unavailable']
        const reason = typeof code === 'string' && knownCodes.includes(code)
          ? t('error.reasonPrefix', { code, reason: reasonLabel(code) }) : ''
        setActionError(`${reason}${messageOf(error)}`)
      }
    } finally {
      if (mounted.current) {
        setPending(null)
        void refresh()
      }
    }
  }

  const copyNpub = async (npub: string) => {
    try {
      const viaMain = window.agent24?.copyText
      if (viaMain) { if (!(await viaMain(npub))) throw new Error('copy refused') } else await navigator.clipboard.writeText(npub)
      setCopied(npub)
      setCopyFeedback(t('identity.copied'))
      setTimeout(() => { if (mounted.current) setCopied((current) => (current === npub ? null : current)) }, 2000)
      setTimeout(() => { if (mounted.current) setCopyFeedback(null) }, 2000)
    } catch {
      setCopyFeedback(t('identity.copyFailed'))
    }
  }

  // Stable daemon codes get their own wording; everything else shows the message.
  const errorText = (error: unknown): string => {
    const code = error instanceof CommApiError ? error.code : undefined
    if (code === 'hyphae_too_old') return t('error.hyphaeTooOld')
    if (code === 'nickname_exists') return t('restore.nicknameExists')
    if (code === 'invalid_key') return t('restore.invalidKey')
    if (code === 'publish_conflict') return t('export.publishConflict')
    if (code === 'permission_denied') return t('export.permissionDenied')
    if (code === 'filesystem_unsupported') return t('export.filesystemUnsupported')
    if (code === 'keystore_locked') return t('restore.keystoreLocked')
    if (code === 'export_in_progress' || (code === 'conflict' && messageOf(error).startsWith('export_in_progress'))) return t('error.exportInProgress')
    return messageOf(error)
  }

  const chooseBackup = async () => {
    if (pending) return
    setPending('restore')
    setActionError(null)
    setNotice(null)
    setExportedPath(null)
    try {
      const picked = await pickCommBackup()
      if (picked && mounted.current) {
        setRestore(picked)
        // A nickname suggested from the file name; the user can change it.
        // eslint-disable-next-line no-control-regex -- strip control characters from the suggested name
        const stem = picked.fileName.replace(/\.(ncryptsec|txt)$/i, '').replace(/[\u0000-\u001f\u007f]/g, '').trim().slice(0, 64)
        setRestoreNickname(stem)
        setRestoreDefault(!identities?.length)
      }
    } catch (error) {
      if (mounted.current) setActionError(errorText(error))
    } finally {
      if (mounted.current) setPending(null)
    }
  }

  const submitRestore = async () => {
    if (pending || !restore || !restoreNickname.trim()) return
    setPending('restore')
    setActionError(null)
    setNotice(null)
    setExportedPath(null)
    try {
      // The backup password is asked for by the main process, not by this page.
      const result = await restoreCommIdentity(restore.ticket, restoreNickname.trim(), restoreDefault)
      if (mounted.current) {
        setNotice(result.status === 'already_present'
          ? (result.nickname ? t('restore.alreadyAs', { nickname: result.nickname }) : t('restore.already'))
          : t('restore.done', { nickname: result.nickname ?? restoreNickname.trim() }))
        setRestore(null)
      }
    } catch (error) {
      // Cancelling the password window keeps the form so the user can try again.
      const cancelled = error instanceof CommApiError && error.code === 'cancelled'
      if (mounted.current && !cancelled) setActionError(errorText(error))
    } finally {
      if (mounted.current) { setPending(null); void refresh() }
    }
  }

  const restoreUi = <>
    <Button type="button" size="sm" disabled={pending !== null} onClick={() => void chooseBackup()}><Icon name="upload" />{t('restore.button')}</Button>
    {restore && <form className="comm-form comm-form-box" aria-label={t('restore.button')} onSubmit={(event) => { event.preventDefault(); void submitRestore() }}>
      <p className="comm-muted"><Icon name="lock" />{t('restore.file', { file: restore.fileName })}</p>
      <label className="comm-field">{t('restore.nickname')}<input value={restoreNickname} onChange={(event) => setRestoreNickname(event.target.value)} /></label>
      <label className="comm-checkbox"><input type="checkbox" checked={restoreDefault} onChange={(event) => setRestoreDefault(event.target.checked)} />{t('restore.makeDefault')}</label>
      <div className="comm-actions">
        <Button type="submit" size="sm" disabled={pending !== null || !restoreNickname.trim()}>{t('restore.submit')}</Button>
        <Button type="button" size="sm" variant="ghost" onClick={() => setRestore(null)}>{t('restore.cancel')}</Button>
      </div>
    </form>}
  </>

  const exportKey = async (name: string) => {
    if (pending) return
    setPending('export')
    setActionError(null)
    setNotice(null)
    setExportedPath(null)
    setWarnings([])
    try {
      // The backup password is asked for by the main process, not by this page.
      const result = await exportCommIdentity(name)
      if (mounted.current) {
        setExportedPath(result.path)
        setNotice(t('export.done', { path: result.path }))
        // The backup is saved either way; these say what could not be confirmed.
        setWarnings(result.warnings.map((w) => (w.code === 'cleanup_failed'
          ? t('export.warnCleanup', { path: w.path ?? '' })
          : t('export.warnDurability'))))
      }
    } catch (error) {
      // Declining any native step is not an error.
      const cancelled = error instanceof CommApiError && error.code === 'cancelled'
      if (mounted.current && !cancelled) setActionError(errorText(error))
    } finally {
      if (mounted.current) setPending(null)
    }
  }

  const revealExported = async (filePath: string) => {
    try {
      await revealCommExport(filePath)
    } catch (error) {
      if (mounted.current) setActionError(errorText(error))
    }
  }

  const saveRelays = async () => {
    if (pending || !hasValidRelayList(relayDraft)) return
    const token = ++sequence.current
    // Edits typed while the save is in flight set this again and survive the response.
    relayDraftDirty.current = false
    setPending('relaySave')
    setActionError(null)
    setNotice(null)
    setExportedPath(null)
    try {
      const saved = await setCommRelay(relayValues(relayDraft))
      if (!mounted.current || token !== sequence.current) return
      setRelays(saved)
      if (!relayDraftDirty.current) setRelayDraft(saved.relays.join('\n'))
      setNotice(t('relay.saved'))
    } catch (error) {
      // Keep the rejected draft on screen; the refresh below must not replace it.
      relayDraftDirty.current = true
      if (mounted.current && token === sequence.current) setActionError(messageOf(error))
    } finally {
      if (mounted.current) { setPending(null); void refresh() }
    }
  }

  const probeRelay = async () => {
    if (pending) return
    const token = ++sequence.current
    setPending('relayProbe')
    setActionError(null)
    setNotice(null)
    setExportedPath(null)
    try {
      const probe = await probeCommRelay()
      if (mounted.current && token === sequence.current) {
        setNotice(probe.connected ? t('relay.probeOk') : t('relay.probeFailed'))
      }
    } catch (error) {
      if (mounted.current && token === sequence.current) setActionError(messageOf(error))
    } finally {
      if (mounted.current) { setPending(null); void refresh() }
    }
  }

  const editContact = async (name: string, nickname?: string): Promise<boolean> => {
    if (pending) return false
    setPending('contact')
    setActionError(null)
    try {
      if (nickname === undefined) await removeCommContact(name)
      else await renameCommContact(name, nickname)
      await refresh()
      return true
    } catch (error) {
      if (mounted.current && !(error instanceof CommApiError && error.code === 'cancelled')) setActionError(errorText(error))
      return false
    } finally {
      if (mounted.current) setPending(null)
    }
  }
  const contactActions = (contact: CommContact) => <ContactActions key={contact.nickname} contact={contact} disabled={pending !== null}
    onRename={(name, nickname) => editContact(name, nickname)} onRemove={(name) => editContact(name)} />

  const submitContact = async () => {
    if (pending) return
    const npubValue = contactNpub.trim()
    if (!npubValue.startsWith('npub1')) { setContactError(t('contact.npubInvalid')); return }
    setContactError(null)
    setContactNotice(null)
    setPending('contact')
    setActionError(null)
    setNotice(null)
    setExportedPath(null)
    try {
      await addCommContact(contactName.trim(), npubValue, contactRole.trim())
      if (mounted.current) {
        setContactName(''); setContactNpub(''); setContactRole('')
        setContacts((current) => [...(current ?? []).filter((item) => item.npub !== npubValue), { nickname: contactName.trim(), npub: npubValue, role: contactRole.trim() }])
        setSelectedPeer(npubValue)
        setSettingsOpen(false)
      }
    } catch (error) {
      if (mounted.current) {
        const cancelled = typeof error === 'object' && error !== null && 'code' in error && error.code === 'cancelled'
        setContactNotice(cancelled ? t('contact.cancelled') : null)
        setContactError(cancelled ? null : messageOf(error))
      }
    } finally {
      if (mounted.current) { setPending(null); void refresh() }
    }
  }

  const submitMessage = async (retry?: Extract<LocalOutgoing, { state: 'failed' }>) => {
    const to = retry?.peer ?? selectedPeer ?? ''
    const body = retry?.content ?? messageText.trim()
    if (pending === 'send' || !to || !body) return
    // A contact nickname or any raw npub; contacts are only a local name book.
    if (!to.startsWith('npub1') && !contacts?.some((c) => c.nickname === to)) {
      setActionError(t('message.recipientInvalid'))
      return
    }
    const localId = retry?.id ?? `local-${Date.now()}-${Math.random().toString(36).slice(2)}`
    const at = retry?.at ?? new Date().toISOString()
    setMessageText('')
    setLocalOutgoing((items) => [...items.filter((item) => item.id !== localId), { id: localId, peer: to, content: body, at, state: 'sending' }])
    setPending('send')
    setActionError(null)
    setNotice(null)
    setExportedPath(null)
    try {
      const result = await sendCommMessage(to, body)
      if (mounted.current) {
        setLocalOutgoing((items) => items.map((item) => item.id === localId ? { id: localId, peer: to, content: body, at, state: 'sent' } : item))
        setNotice(result.published_to > 0 ? t('message.sent', { count: result.published_to }) : t('message.queued'))
      }
    } catch (error) {
      if (mounted.current) {
        setLocalOutgoing((items) => items.map((item) => item.id === localId ? { id: localId, peer: to, content: body, at, state: 'failed', error: messageOf(error).slice(0, 160) } : item))
      }
    } finally {
      if (mounted.current) { setPending(null); void loadHistory(); void loadConversation(selectedPeer) }
    }
  }

  // `gave_up` has no child but Stop still means something there: it moves the
  // supervisor to `stopped` and switches autostart off, ending the retry
  // cycle. `locked` has nothing to stop; Unlock is the way forward.
  const hyphae = hyphaePhase.kind === 'ready' ? hyphaePhase.component : null
  const serviceStoppable = hyphaeStoppable(hyphae)
  const stopTitle = serviceStoppable ? undefined
    : hyphaePhase.kind !== 'ready' || hyphae === null ? t('action.stopUnavailable')
    : (hyphae.state === 'stopped' || hyphae.state === 'failed') && hyphae.reason === 'locked' ? t('action.stopLocked')
    : t('action.stopIdle')
  const revealLabel = (() => {
    const hint = typeof navigator === 'undefined' ? '' : (navigator.platform || navigator.userAgent)
    if (/mac|darwin|iphone|ipad/i.test(hint)) return t('export.revealMac')
    if (/\bwin/i.test(hint)) return t('export.revealWin')
    if (/linux|x11|bsd/i.test(hint)) return t('export.revealLinux')
    return t('export.reveal')
  })()
  const needsUnlock = daemon !== null && (daemon.process.state === 'locked'
    || daemon.process.reason === 'password_rejected' || daemon.process.reason === 'keychain_unavailable')
  const showUnlock = needsUnlock || unlockFailed || keystoreBlocked
  const isFresh = !loadError && notConfigured === null && !refreshing && daemon !== null
  const setupOnly = notConfigured !== null && !loadError
  // Installation progress is transient IPC state. All completed steps come
  // from daemon reads, including after a write fails or the page remounts.
  const setupState = pending === 'install' ? 'installing'
    : notConfigured?.kind === 'binary' ? 'not_installed'
    : identities !== null && daemon !== null && relays !== null && !loadError && notConfigured === null
      ? !identities.some((identity) => identity.default) ? 'no_identity'
        : !relays.configured ? 'no_relay' : 'ready'
      : null
  const peerName = selectedGroup?.name ?? contacts?.find((c) => c.npub === selectedPeer)?.nickname ?? (selectedPeer ? shortNpub(selectedPeer) : '')
  const online = daemon?.process.state === 'running' && daemon.relay_probe?.connected !== false
  const stepMark = <span className="comm-step-mark"><Icon name="check" size={12} /><span className="tl-sr">{t('wizard.stepDone')}</span></span>
  const wizardShown = setupState && (setupState !== 'ready' || settingsOpen)
  // With the settings panel open the wizard sits under its heading (docs/ui/glass comm-set).
  const settingsInPanel = settingsOpen && !setupOnly
  const wizardCard = <section className="comm-card" data-testid="comm-setup" data-state={setupState} aria-label={t('wizard.title')}>
        {actionError && setupState !== 'ready' && <ToolNotice role="alert" tone="danger" className="comm-alert">{t('error.action', { message: actionError })}</ToolNotice>}
        <h2>{t('wizard.title')}</h2>
        <ol className="comm-steps">
          <li aria-current={setupState === 'not_installed' || setupState === 'installing' ? 'step' : undefined} data-done={setupState !== 'not_installed' && setupState !== 'installing' || undefined}>{t('wizard.download')}{setupState !== 'not_installed' && setupState !== 'installing' ? stepMark : null}</li>
          <li aria-current={setupState === 'no_identity' ? 'step' : undefined} data-done={setupState === 'no_relay' || setupState === 'ready' || undefined}>{t('wizard.identity')}{setupState === 'no_relay' || setupState === 'ready' ? stepMark : null}</li>
          <li aria-current={setupState === 'no_relay' ? 'step' : undefined} data-done={setupState === 'ready' && !handshakeFailed || undefined}>{t('wizard.relay')}{setupState === 'ready' && !handshakeFailed ? stepMark : null}</li>
        </ol>
        {setupState === 'no_identity' && <>
          <form className="comm-form comm-form-row" onSubmit={(event) => { event.preventDefault(); void runAction('create') }}>
            <label className="comm-field">{t('wizard.name')}<input value={nickname} onChange={(event) => setNickname(event.target.value)} /></label>
            <Button type="submit" variant="primary" disabled={pending !== null || refreshing || !nickname.trim()}>{t('wizard.identity')}</Button>
          </form>
          <div className="comm-actions">
            <Button type="button" size="sm" disabled={pending !== null} onClick={() => setImportOpen(!importOpen)}><Icon name="lock" />{t('wizard.importKey')}</Button>
            {restoreUi}
          </div>
          {importOpen && <div className="comm-form comm-form-box">
            <p className="comm-muted">{t('wizard.importGuide')}</p>
            <div className="comm-actions"><Button type="button" size="sm" disabled={pending !== null || refreshing} onClick={() => void runAction('import')}><Icon name="folder" />{t('wizard.import')}</Button></div>
          </div>}
        </>}
        {(setupState === 'no_relay' || setupState === 'ready') && <form className="comm-form comm-form-row" onSubmit={(event) => { event.preventDefault(); void runAction('relay') }}>
          <label className="comm-field comm-field-wide">{t('wizard.relayServer')}<select value={relayUrl} onChange={(event) => setSelectedRelay(event.target.value)}>
            {defaults.map((relay) => <option key={relay.name} value={relay.url}>{relay.name} · {relay.url}</option>)}
            {relays?.relays.filter((url) => !defaults.some((relay) => relay.url === url)).map((url) => <option key={url} value={url}>{url}</option>)}
          </select></label>
          <Button type="submit" variant={setupState === 'no_relay' ? 'primary' : 'secondary'} disabled={pending !== null || refreshing || !relayUrl}>{t('wizard.relay')}</Button>
        </form>}
        {setupState === 'ready' && <p className="comm-muted">{handshakeFailed ? t('wizard.relaySavedFailed') : t('wizard.ready')}</p>}
      </section>
  return (
    <main className={`content comm-page${settingsOpen ? ' settings-open' : ''}`}>
      {loadError && <ErrorNotice className="comm-alert" message={loadError} actionLabel={t('action.retry')} detailsLabel={t('error.details')} onAction={() => void refresh()} details={loadErrorDetails} />}
      {pending === 'install' && <ToolLoading>{t('action.installing')}</ToolLoading>}
      {notice && <ToolNotice role="status" tone="success" className="comm-notice"
        action={exportedPath ? <Button type="button" size="sm" onClick={() => void revealExported(exportedPath)}><Icon name="folder" />{revealLabel}</Button> : undefined}>
        <span>{notice}</span>
      </ToolNotice>}
      {warnings.map((warning) => <ToolNotice key={warning} role="status" tone="warning" className="comm-warning">{warning}</ToolNotice>)}

      {wizardShown && !settingsInPanel && wizardCard}

      {notConfigured && (
        <section className="comm-card comm-unconfigured" role="status" aria-label={t(notConfigured.kind === 'config' ? 'setup.configTitle' : 'setup.title')}>
          <h2><Icon name={notConfigured.kind === 'config' ? 'warning' : 'mail'} />{t(notConfigured.kind === 'config' ? 'setup.configTitle' : 'setup.title')}</h2>
          {notConfigured.kind === 'config' ? <p className="comm-muted">{t('setup.configGuide')}</p> : notConfigured.kind === 'binary' ? <>
            <p className="comm-muted">{t('setup.binaryGuide')}</p>
            {daemon?.installable === true ? <div className="comm-actions"><Button type="button" disabled={pending !== null}
              onClick={() => void runAction('install')}>
              <Icon name="download" />{pending === 'install' ? t('action.installing') : t('action.install')}
            </Button></div> : <p className="comm-muted">{t('setup.unsupported')}</p>}
          </> : <>
            <p className="comm-muted">{t('setup.guide')}</p>
            <p><code>{t('setup.command')}</code></p>
          </>}
          {notConfigured.detail && <p className="comm-muted">{t('setup.detail', { detail: notConfigured.detail })}</p>}
        </section>
      )}

      {!settingsOpen && <section className="comm-chat-shell" aria-label={t('chat.title')}>
        {actionError && setupState === 'ready' && <ToolNotice role="alert" tone="danger" className="comm-alert comm-chat-action-alert">{t('error.action', { message: actionError })}</ToolNotice>}
        <aside className="comm-chat-sidebar" aria-label={t('chat.conversations')}>
          <div className="comm-chat-sidebar-head"><h1>{t('chat.title')}</h1><div className="comm-add-menu">
            <IconButton type="button" size="sm" variant="ghost" aria-label={t('group.newConversation')} title={t('group.newConversation')} aria-expanded={addOpen} disabled={setupOnly} onClick={() => setAddOpen(open => !open)}><Icon name="plus" /></IconButton>
            {addOpen && <div className="comm-menu comm-add-popover" onKeyDown={event => { if (event.key === 'Escape') setAddOpen(false) }}>
              <button type="button" onClick={() => { setAddOpen(false); setSettingsOpen(true); setTimeout(() => contactNameRef.current?.focus(), 0) }}><Icon name="plus" />{t('contact.add')}</button>
              <button type="button" onClick={() => { setAddOpen(false); setCreateGroupOpen(true) }}><Icon name="chat" />{t('group.new')}</button>
            </div>}
          </div></div>
          {createGroupOpen && <CreateGroup contacts={contacts ?? []} onClose={() => setCreateGroupOpen(false)} onCreated={id => { setSelection({ kind: 'group', id }); setCreateGroupOpen(false); void loadGroups(true) }} />}
          <label className="comm-search"><Icon name="search" /><input aria-label={t('chat.search')} placeholder={t('chat.search')} value={contactSearch} onChange={(event) => setContactSearch(event.target.value)} /></label>
          {groupError && <ToolNotice role="alert" tone="danger" className="comm-alert comm-side-alert">{groupError}</ToolNotice>}
          <div className="comm-conversation-list"><ConversationList contacts={contacts ?? []} groups={groups} history={history ?? []} conversationHistory={conversationHistory} identities={identities ?? []} selection={selection} search={contactSearch} onSelect={setSelection} /></div>
          <div className="comm-my-address"><span className={online ? 'online-dot' : 'offline-dot'} />
            <div><strong>{t('chat.myAddress')}</strong><small>{shortNpub(identities?.find((item) => item.default)?.npub ?? '')} · {online ? t('chat.connected') : t('chat.disconnected')}</small>{copyFeedback && <small role={copyFeedback === t('identity.copyFailed') ? 'alert' : 'status'} className={copyFeedback === t('identity.copyFailed') ? 'comm-copy-feedback failed' : 'comm-copy-feedback'}>{copyFeedback}</small>}</div>
            <IconButton type="button" size="sm" variant="ghost" aria-label={t('identity.copy')} title={t('identity.copy')} disabled={!identities?.find((item) => item.default)} onClick={() => { const me = identities?.find((item) => item.default); if (me) void copyNpub(me.npub) }}><Icon name="copy" /></IconButton>
          </div>
        </aside>
        <div className="comm-chat-main">
          <header className="comm-chat-header">
            {(selectedGroup || selectedPeer) && <span className="comm-avatar" aria-hidden="true">{peerName.slice(0, 1).toUpperCase()}</span>}
            <div>{selectedGroup ? <h2>{selectedGroup.name}</h2> : <strong>{selectedPeer ? contacts?.find((c) => c.npub === selectedPeer)?.nickname ?? shortNpub(selectedPeer) : t('chat.select')}</strong>}<small>{selectedGroup ? t('group.label') : selectedPeer ? t('chat.encrypted') : ''}</small></div>
            {selectedPeer && !contacts?.some((c) => c.npub === selectedPeer) && <Button type="button" size="sm" onClick={() => { setContactNpub(selectedPeer); setContactError(null); setSettingsOpen(true); setTimeout(() => contactNameRef.current?.focus(), 0) }}><Icon name="plus" />{t('message.addContact')}</Button>}
            <IconButton type="button" size="sm" variant="ghost" aria-label={refreshing ? t('action.refreshing') : t('action.refresh')} title={refreshing ? t('action.refreshing') : t('action.refresh')} onClick={() => void refresh()} disabled={refreshing || pending !== null}><Icon name="refresh" /></IconButton>
            {!selectedGroup && contacts?.filter((c) => c.npub === selectedPeer).map(contactActions)}
            {!setupOnly && <Button type="button" size="sm" onClick={() => setSettingsOpen((open) => !open)}><Icon name="sliders" />{t('chat.settings')}</Button>}
          </header>
          {selectedGroup ? <GroupChat key={selectedGroup.group_id} group={selectedGroup} contacts={contacts ?? []} identities={identities ?? []} refreshTick={groupRefreshTick} onRefresh={() => void loadGroups()} /> : <>
          <div className="comm-message-stream" ref={streamRef} onScroll={(event) => { const el = event.currentTarget; streamWasAtBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 100 }}>
            {selectedPeer ? (() => {
              const me = identities?.find((item) => item.default)
              const source = conversationHistory ?? history ?? []
              const messages = source.filter((item) => {
                const peer = item.direction === 'out' || item.from === me?.npub || item.from === me?.nickname ? (item.to || item.from) : item.from
                return peer === selectedPeer
              })
              const sortedMessages = [...messages].sort((a, b) => Date.parse(a.at) - Date.parse(b.at))
              let day = ''
              const rendered = sortedMessages.map((item) => {
                const isMine = item.direction === 'out' || item.from === me?.npub || item.from === me?.nickname
                const date = item.at ? new Date(item.at) : new Date()
                const dayLabel = date.toLocaleDateString()
                const newDay = day !== dayLabel; day = dayLabel
                return <div key={item.id} className={`comm-message-row${isMine ? ' mine' : ''}`}>{newDay && <span className="comm-day-label">{dayLabel}</span>}<div className="comm-message-bubble">{item.content}<small>{item.id.startsWith('pending-') ? t('message.sending') : date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}</small></div></div>
              })
              const localMessages = localOutgoing.filter((item) => item.peer === selectedPeer)
              return messages.length || localMessages.length ? [...rendered, ...localMessages.map((item) => <div key={item.id} className="comm-message-row mine"><div className={`comm-message-bubble${item.state === 'failed' ? ' failed' : ''}`}>{item.content}<small>{item.state === 'sending' ? t('message.sending') : item.state === 'failed' ? <><Icon name="error" size={12} />{item.error}</> : new Date(item.at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}</small>{item.state === 'failed' && <span className="comm-bubble-actions"><button type="button" className="comm-link" onClick={() => void submitMessage(item)}>{t('message.retry')}</button><button type="button" className="comm-link" onClick={() => setLocalOutgoing((items) => items.filter((entry) => entry.id !== item.id))}>{t('message.delete')}</button></span>}</div></div>)] : <p className="comm-chat-empty">{t('chat.empty')}</p>
            })() : <p className="comm-chat-empty">{t('chat.empty')}</p>}
          </div>
          <form className="comm-composer" onSubmit={(event) => { event.preventDefault(); void submitMessage() }}><textarea aria-label={t('chat.input')} value={messageText} onChange={(event) => setMessageText(event.target.value)} onKeyDown={(event) => { if (event.nativeEvent.isComposing || event.keyCode === 229) return; if (event.key === 'Enter' && !event.shiftKey) { event.preventDefault(); void submitMessage() } }} placeholder={t('chat.input')} disabled={!selectedPeer} /><IconButton type="submit" className="comm-send" variant={messageText.trim() && selectedPeer && pending !== 'send' ? 'primary' : 'secondary'} aria-label={pending === 'send' ? t('message.sending') : t('message.send')} title={pending === 'send' ? t('message.sending') : t('message.send')} disabled={!selectedPeer || !messageText.trim() || pending === 'send'}><Icon name="send" /></IconButton></form>
          </>}
        </div>
      </section>}

      {settingsOpen && !setupOnly && <section className="comm-settings-panel" aria-label={t('chat.settings')}>{actionError && <ToolNotice role="alert" tone="danger" className="comm-alert">{t('error.action', { message: actionError })}</ToolNotice>}<div className="comm-section-heading"><Button type="button" size="sm" variant="ghost" className="comm-back-button" onClick={() => setSettingsOpen(false)}><Icon name="back" />{t('chat.backToChats')}</Button><h2>{t('chat.settings')}</h2><div className="comm-actions"><Button type="button" size="sm" onClick={() => void refresh()} disabled={refreshing || pending !== null}><Icon name="refresh" />{refreshing ? t('action.refreshing') : t('action.refresh')}</Button></div></div>
      {wizardShown && wizardCard}
      <div className="comm-settings-grid">
      <section className="comm-card">
        <h2>{t('section.identities')}</h2>
        {identities === null ? <p className="comm-muted">{t('empty.data')}</p> : identities.length === 0 ? <p className="comm-muted">{t('empty.identities')}</p> : (
          <div className="comm-table-wrap"><table><thead><tr><th>{t('table.nickname')}</th><th>{t('table.publicKey')}</th><th>{t('table.default')}</th><th>{t('table.keystore')}</th><th>{t('identity.actions')}</th></tr></thead><tbody>
            {identities.map((identity) => <tr key={identity.nickname}>
              <td className="comm-strong">{identity.nickname}</td><td className="comm-key">{identity.npub}</td>
              <td>{identity.default ? <Badge>{t('table.default')}</Badge> : '—'}</td><td>{identity.encrypted ? <span className="comm-with-icon"><Icon name="lock" size={12} />{t('value.encrypted')}</span> : <span className="comm-bad">{t('value.unencrypted')}</span>}</td>
              <td className="comm-row-actions">
                <Button type="button" size="sm" onClick={() => void copyNpub(identity.npub)} aria-label={`${t('identity.copy')} ${identity.nickname}`}>
                  <Icon name={copied === identity.npub ? 'check' : 'copy'} />{copied === identity.npub ? t('identity.copied') : t('identity.copy')}
                </Button>
                <Button type="button" size="sm" variant="danger" disabled={pending !== null} onClick={() => void exportKey(identity.nickname)} aria-label={`${t('export.button')} ${identity.nickname}`}>
                  <Icon name="download" />{t('export.button')}
                </Button>
              </td>
            </tr>)}
          </tbody></table></div>
        )}
        {identities !== null && identities.length > 0 && <div className="comm-row-actions comm-restore">{restoreUi}</div>}
        {identities?.some((identity) => identity.default) && <p className="comm-muted">{t('identity.myAddress')}</p>}
      </section>

      <section className="comm-card">
        <h2>{t('section.contacts')}</h2>
        <p className="comm-muted">{t('contact.guide')}</p>
        <p className="comm-muted">{t('contact.guideAny')}</p>
        {contacts === null ? <p className="comm-muted">{t('empty.data')}</p> : contacts.length === 0 ? <p className="comm-muted">{t('empty.contacts')}</p> : (
          <div className="comm-table-wrap"><table><thead><tr><th>{t('table.nickname')}</th><th>{t('table.publicKey')}</th><th>{t('table.role')}</th></tr></thead><tbody>
            {contacts.map((contact) => <tr key={`${contact.nickname}:${contact.npub}`}>
              <td><div className="comm-contact-name"><span className="comm-strong">{contact.nickname}</span>{contactActions(contact)}</div></td><td className="comm-key">{contact.npub}</td><td>{contact.role || '—'}</td>
            </tr>)}
          </tbody></table></div>
        )}
      </section>

      <section className="comm-card" aria-label={t('contact.add')}>
        <h2>{t('contact.add')}</h2>
        <form aria-label={t('contact.add')} className="comm-form comm-form-row" onSubmit={(event) => { event.preventDefault(); void submitContact() }}>
          <label className="comm-field">{t('contact.nickname')}<input ref={contactNameRef} value={contactName} onChange={(event) => setContactName(event.target.value)} /></label>
          <label className="comm-field comm-field-wide">{t('contact.npub')}<input value={contactNpub} placeholder="npub1…" onChange={(event) => { setContactNpub(event.target.value); setContactError(null) }} /></label>
          <label className="comm-field">{t('contact.role')}<input value={contactRole} onChange={(event) => setContactRole(event.target.value)} /></label>
          <Button type="submit" size="sm" disabled={pending !== null || !contactName.trim() || !contactNpub.trim()}><Icon name="plus" />{t('contact.add')}</Button>
          {contactError && <p role="alert" className="comm-inline-error">{contactError}</p>}
          {contactNotice && <p role="status" className="comm-inline-notice">{contactNotice}</p>}
        </form>
      </section>

      <section className="comm-card">
        <h2>{t('section.relay')}</h2>
        {relays === null ? <p className="comm-muted">{t('empty.data')}</p> : <>
          <p className="comm-muted">{t('relay.source', { source: relays.source, status: relays.configured ? t('value.configured') : t('value.notConfigured') })}</p>
          {relays.relays.length ? <ul className="comm-relay-list">{relays.relays.map((relay) => <li key={relay}>{relay}</li>)}</ul> : <p className="comm-muted">{t('empty.relay')}</p>}
        </>}
        <form className="comm-relay-form" onSubmit={(event) => {
          event.preventDefault()
          if (!hasValidRelayList(relayDraft)) return
          void saveRelays()
        }}>
          <label className="comm-field">{t('relay.lines')}<textarea rows={4} value={relayDraft} onChange={(event) => {
            relayDraftDirty.current = true
            setRelayDraft(event.target.value)
          }} /></label>
          <div className="comm-actions">
            <Button type="submit" size="sm" disabled={pending !== null || !hasValidRelayList(relayDraft)}>
              {pending === 'relaySave' ? t('relay.saving') : t('relay.save')}
            </Button>
            <Button type="button" size="sm" variant="ghost" onClick={() => void probeRelay()} disabled={pending !== null}>
              <Icon name="pulse" />{pending === 'relayProbe' ? t('relay.probing') : t('relay.probe')}
            </Button>
            <a className="comm-link comm-self-host" href={RELAY_SELF_HOST_GUIDE_URL} target="_blank" rel="noreferrer">{t('relay.selfHost')}<Icon name="external" size={12} /></a>
          </div>
        </form>
      </section>

      <section className="comm-card comm-service-card">
        <div className="comm-section-heading"><h2>{t('section.service')}</h2><span className={isFresh && hyphae?.state === 'ready' ? 'comm-fresh-indicator' : 'comm-muted'}>{isFresh ? t('data.fresh') : t('data.stale')}</span></div>
        <DaemonStatusView status={daemon} phase={hyphaePhase} fresh={isFresh} />
        <div className="comm-actions">
          <Button type="button" size="sm" onClick={() => void runAction('start')} disabled={pending !== null}><Icon name="play" />{t('action.start')}</Button>
          <Button type="button" size="sm" onClick={() => void runAction('stop')} disabled={pending !== null || !serviceStoppable} title={stopTitle}><Icon name="stop" />{t('action.stop')}</Button>
        </div>
        {showUnlock && <form className="comm-unlock" aria-label={t('unlock.title')} onSubmit={(event) => { event.preventDefault(); void runAction('unlock') }}>
          <p className="comm-muted comm-unlock-explain"><Icon name="lock" />{t('unlock.explain')}</p>
          <label className="comm-checkbox"><input type="checkbox" checked={remember} onChange={(event) => setRemember(event.target.checked)} />{t('password.remember')}</label>
          <Button type="submit" size="sm" disabled={pending !== null}>{pending === 'unlock' ? t('action.unlocking') : t('action.unlock')}</Button>
          {unlockError && <p role="alert" className="comm-unlock-error">{unlockError}</p>}
        </form>}
      </section>
      </div>
      </section>}
    </main>
  )
}
