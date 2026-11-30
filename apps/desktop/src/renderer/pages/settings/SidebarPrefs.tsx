import { useContext, useEffect, useRef, useState } from 'react'
import { CapabilitiesContext, NavPrefsContext, SLOT_MAX, SLOT_MIN, type CapabilityId, type NavPrefsApi } from '../../capabilities/types'
import { capabilitiesMessages } from '../../capabilities/capabilities.i18n'
import { useCapabilityRoute } from '../../capabilities/providers'
import { useT } from '../../i18n'
import { settingsMessages } from '../Settings.i18n'
import { Icon } from '../../components/Icon'
import { Button, IconButton, Switch } from '../../ui'
import { SettingRow, SettingsCard, SettingsGroup, SettingsNotice } from './parts'

// Route objects whose slot-row landing has already run. The route object only changes
// on navigate/open, so a Settings tab switch (which remounts this component) sees the
// same object and does not replay the highlight.
const landedRoutes = new WeakSet<object>()

/** Pinned-slot count, pin order, and the Overview switch. Writes go through
 *  `NavPrefsContext.setPrefs`; ids that call returns are the unpin notice. */
export function SidebarPrefs() {
  const t = useT(settingsMessages)
  const c = useT(capabilitiesMessages)
  const { route, navigate } = useCapabilityRoute()
  const { defs, moduleInventory } = useContext(CapabilitiesContext)
  const { prefs, allPinned = prefs.pinned, pinnedCount = allPinned.length, setPrefs } = useContext(NavPrefsContext)
  const [saving, setSaving] = useState(false)
  const [notice, setNotice] = useState<CapabilityId[]>([])
  const savingRef = useRef(false)
  const slotsRowRef = useRef<HTMLDivElement>(null)
  const focusSlots = route.kind === 'page' && route.focus === 'slots'
  const focusKey = route.kind === 'page' ? route.key : undefined
  const [highlightedKey, setHighlightedKey] = useState<number | undefined>()
  const highlighted = focusSlots && highlightedKey !== undefined && highlightedKey === focusKey
  const hasRoom = pinnedCount < prefs.slotCount

  // Momentary landmark keyed by route.key: clear after ~2s, or on the first stepper click.
  // Each route.key lands once: switching Settings tabs remounts this component with the
  // same key, which must not replay the highlight or pull focus back.
  useEffect(() => {
    if (!focusSlots || focusKey === undefined || landedRoutes.has(route)) return
    landedRoutes.add(route)
    setHighlightedKey(focusKey)
    const row = slotsRowRef.current
    row?.scrollIntoView?.({ block: 'nearest' })
    row?.focus()
    const timer = setTimeout(() => {
      setHighlightedKey(current => (current === focusKey ? undefined : current))
    }, 2000)
    return () => clearTimeout(timer)
  }, [focusSlots, focusKey, route])

  function nameFor(id: CapabilityId) {
    const def = defs.find(d => d.id === id)
    return def ? c(def.nameKey) : id
  }

  async function commit(next: Parameters<NavPrefsApi['setPrefs']>[0]) {
    if (savingRef.current) return
    savingRef.current = true
    setSaving(true)
    try {
      const dropped = await setPrefs(next)
      setNotice(dropped.filter(id => defs.some(d => d.id === id)))
    } catch {
      // The context keeps the last saved prefs. A failed write must not claim
      // that something was unpinned.
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  function stepSlots(delta: number) {
    setHighlightedKey(undefined)
    void commit(prev => ({ ...prev, slotCount: Math.min(SLOT_MAX, Math.max(SLOT_MIN, prev.slotCount + delta)) }))
  }

  function move(index: number, dir: -1 | 1) {
    const target = index + dir
    if (target < 0 || target >= allPinned.length) return
    const id = allPinned[index]
    const neighbor = allPinned[target]
    void commit(prev => {
      const pinned = prev.pinned.slice()
      const source = pinned.indexOf(id)
      const destination = pinned.indexOf(neighbor)
      if (source < 0 || destination < 0) return prev
      ;[pinned[source], pinned[destination]] = [pinned[destination], pinned[source]]
      return { ...prev, pinned }
    })
  }

  return (
    <>
      <SettingsGroup title={t('sidebar.title')}>
        <SettingsCard>
          <SettingRow title={t('sidebar.showOverview')} hint={t('sidebar.showOverviewHint')}
            control={<Switch label={t('sidebar.showOverview')} checked={prefs.showOverview} disabled={saving}
              onChange={() => { void commit(prev => ({ ...prev, showOverview: !prev.showOverview })) }} />} />
          <SettingRow
            id="settings-pinned-slots"
            ref={slotsRowRef}
            tabIndex={-1}
            data-highlighted={highlighted ? 'true' : undefined}
            title={t('sidebar.slots')}
            htmlFor="settings-slot-count"
            hint={t('sidebar.slotsHint', { min: SLOT_MIN, max: SLOT_MAX })}
            detail={(
              <p className="settings-slots-go">
                {t('sidebar.slotsPinned', { pinned: pinnedCount, slots: prefs.slotCount })}
                <button
                  type="button"
                  className={`btn-link settings-slots-link${hasRoom ? ' is-open' : ' is-quiet'}`}
                  onClick={() => navigate('capabilities')}
                >{t('sidebar.slotsGoPick')}</button>
              </p>
            )}
            control={(
              <div className="settings-stepper">
                <IconButton type="button" size="sm" aria-label={t('sidebar.slotsDecrease')}
                  disabled={saving || prefs.slotCount <= SLOT_MIN} onClick={() => stepSlots(-1)}><Icon name="minus" /></IconButton>
                <output id="settings-slot-count" data-testid="slot-count">{prefs.slotCount}</output>
                <IconButton type="button" size="sm" aria-label={t('sidebar.slotsIncrease')}
                  disabled={saving || prefs.slotCount >= SLOT_MAX} onClick={() => stepSlots(1)}><Icon name="plus" /></IconButton>
              </div>
            )} />
        </SettingsCard>
        {notice.length > 0 && <SettingsNotice role="status">{t('sidebar.unpinned', { names: notice.map(nameFor).join(', ') })}</SettingsNotice>}
      </SettingsGroup>

      <SettingsGroup title={t('sidebar.order')} description={t('sidebar.orderHint')}>
        <SettingsCard>
          {allPinned.length === 0 ? (
            <p className="set-empty">{t('sidebar.empty')}</p>
          ) : (
            <ol className="settings-pin-list">
              {allPinned.map((id, index) => (
                <li key={id}>
                  <span className="settings-pin-name">{nameFor(id)}{!defs.some(d => d.id === id) && ` — ${t(moduleInventory?.disabledIds.has(id) ? 'sidebar.disabled' : 'sidebar.unavailable')}`}</span>
                  {!defs.some(d => d.id === id) && <Button type="button" size="sm"
                    aria-label={t('sidebar.unpinName', { name: id })} disabled={saving}
                    onClick={() => { void commit(prev => ({ ...prev, pinned: prev.pinned.filter(pin => pin !== id) })) }}>{t('sidebar.unpin')}</Button>}
                  <IconButton type="button" variant="ghost" size="sm" aria-label={t('sidebar.moveUp', { name: nameFor(id) })}
                    disabled={saving || index === 0} onClick={() => move(index, -1)}><Icon name="chevronUp" /></IconButton>
                  <IconButton type="button" variant="ghost" size="sm" aria-label={t('sidebar.moveDown', { name: nameFor(id) })}
                    disabled={saving || index === allPinned.length - 1} onClick={() => move(index, 1)}><Icon name="chevronDown" /></IconButton>
                </li>
              ))}
            </ol>
          )}
        </SettingsCard>
      </SettingsGroup>
    </>
  )
}
