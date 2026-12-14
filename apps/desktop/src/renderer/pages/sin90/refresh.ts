/** Kinds that mean “the lists may have changed”. The page refetches; it does not apply the body. */
export function sin90ShouldRefresh(kind: string): boolean {
  if (kind === 'connected' || kind === 'routine.fired') return true
  if (kind === 'routine.paused' || kind === 'routine.resumed' || kind === 'routine.retired') return true
  if (kind === 'proposal.submitted' || kind === 'proposal.applied' || kind === 'proposal.rejected') return true
  if (kind === 'data.imported' || kind === 'data.reset' || kind === 'data.restored') return true
  return kind.endsWith('.created') || kind.endsWith('.transitioned') || kind.endsWith('.updated')
}

/** The reminders card keeps its own list. `reminder.due` and `reminder.deleted` change it too. */
export function remindersShouldRefresh(kind: string): boolean {
  if (kind === 'connected' || kind.startsWith('reminder.')) return true
  return kind === 'data.imported' || kind === 'data.reset' || kind === 'data.restored'
}
