import { readPriority, readCompletedTasks } from './loop-model'
// Read-only Sin90 calls. Writes do not go through this proxy.

import {
  readAreas, readBlocks, readDirections, readProposals, readReviews, readRhythms, readRoutines, readTasks, readToday, readWeekAttention, readWeeks,
  readPeriodPlans, readPlanProgress, parseDataStatus, parseTemplates,
  type Sin90Area, type Sin90Block, type Sin90Direction, type Sin90Proposal, type Sin90Review, type Sin90Rhythm, type Sin90Routine, type Sin90Task, type Sin90Today, type Sin90Week, type Sin90WeekAttention, type Sin90PeriodPlan, type Sin90PlanProgress, type Sin90ReviewSettings,
  type Sin90DataStatus, type Sin90TemplateChoice,
} from './model'

export class WriteFailed extends Error {
  constructor(message: string, readonly code: string) {
    super(message)
    this.name = 'WriteFailed'
  }
}

function errorOf(data: unknown): { code: string; message: string } {
  if (typeof data === 'object' && data !== null && 'error' in data) {
    const error = (data as { error?: { code?: unknown; message?: unknown } }).error
    return {
      code: typeof error?.code === 'string' ? error.code : '',
      message: typeof error?.message === 'string' ? error.message : '',
    }
  }
  return { code: '', message: '' }
}

function errorMessage(data: unknown, fallback: string): string {
  return errorOf(data).message || fallback
}

export async function sin90Get(path: string): Promise<unknown> {
  const res = await window.agent24.backendProxy({ method: 'GET', path })
  if (!res.ok) throw new Error(errorMessage(res.data, `GET ${path} failed`))
  return res.data
}

export function fetchAreas(): Promise<Sin90Area[]> {
  return sin90Get('/api/v1/sin90/areas').then(readAreas)
}

/** Optional Sin90 v0.6 endpoint. Older daemons return no plan data. */
export function fetchPeriodPlans(): Promise<unknown | null> {
  return sin90Get('/api/v1/sin90/period-plans').catch(() => null)
}
export function fetchPlans(): Promise<Sin90PeriodPlan[]> { return sin90Get('/api/v1/sin90/period-plans').then(readPeriodPlans).catch(() => []) }
export function fetchProgress(directionId: string): Promise<Sin90PlanProgress[]> {
  return sin90Get(`/api/v1/sin90/progress?direction_id=${encodeURIComponent(directionId)}`).then(readPlanProgress)
}
export function fetchReviewSettings(): Promise<Sin90ReviewSettings> {
  return sin90Get('/api/v1/sin90/settings/review').then((value) => {
    if (typeof value !== 'object' || value === null || !('auto' in value) || typeof value.auto !== 'boolean'
      || !('cadence' in value) || (value.cadence !== 'weekly' && value.cadence !== 'monthly')
      || !('weekday' in value) || typeof value.weekday !== 'number' || !('hour' in value) || typeof value.hour !== 'number') throw new Error('Invalid review settings')
    return { auto: value.auto, cadence: value.cadence, weekday: value.weekday, hour: value.hour }
  })
}

export function fetchDirections(): Promise<Sin90Direction[]> {
  return sin90Get('/api/v1/sin90/directions').then(readDirections)
}

export function fetchTasks(directionId?: string): Promise<Sin90Task[]> {
  if (!directionId) return sin90Get('/api/v1/sin90/tasks').then(readTasks)
  return sin90Get(`/api/v1/sin90/tasks?direction_id=${encodeURIComponent(directionId)}`).then(readTasks)
}

/** One unfiltered `GET /tasks` per today payload, shared by the board and the full inbox. */
const taskCatalog = new WeakMap<Sin90Today, Promise<Sin90Task[] | null>>()

export function taskCatalogFor(today: Sin90Today): Promise<Sin90Task[] | null> {
  const cached = taskCatalog.get(today)
  if (cached) return cached
  const pending = fetchTasks().then((rows) => rows).catch(() => null)
  taskCatalog.set(today, pending)
  return pending
}

export function fetchToday(): Promise<Sin90Today> {
  return sin90Get('/api/v1/sin90/today').then(readToday)
}

export function fetchWeeks(): Promise<Sin90Week[]> {
  return sin90Get('/api/v1/sin90/weeks').then(readWeeks)
}

export function fetchBlocks(): Promise<Sin90Block[]> {
  return sin90Get('/api/v1/sin90/schedule-blocks').then(readBlocks)
}

export function fetchRoutines(): Promise<Sin90Routine[]> {
  return sin90Get('/api/v1/sin90/routines').then(readRoutines)
}

export function fetchRhythms(): Promise<Sin90Rhythm[]> {
  return sin90Get('/api/v1/sin90/rhythms').then(readRhythms)
}

export function fetchProposals(): Promise<Sin90Proposal[]> {
  return sin90Get('/api/v1/sin90/proposals').then(readProposals)
}

export function fetchReviews(): Promise<Sin90Review[]> {
  return sin90Get('/api/v1/sin90/reviews').then(readReviews)
}

export function fetchWeekAttention(weekId: string): Promise<Sin90WeekAttention> {
  return sin90Get(`/api/v1/sin90/weeks/${encodeURIComponent(weekId)}/attention`).then(readWeekAttention)
}

export function fetchDataStatus(): Promise<Sin90DataStatus> {
  return sin90Get('/api/v1/sin90/data/status').then(parseDataStatus)
}

export function fetchTemplates(): Promise<Sin90TemplateChoice[]> {
  return sin90Get('/api/v1/sin90/templates').then(parseTemplates)
}

export async function writesAvailable(): Promise<boolean> {
  const ask = window.agent24.sin90KeyStatus
  if (!ask) return false
  try {
    return (await ask()).available === true
  } catch {
    return false
  }
}

/** Returns the daemon body. Capture uses the real task `id` from this payload. */
export async function sin90Write(body: Record<string, unknown>): Promise<unknown> {
  const write = window.agent24.sin90Write
  if (!write) throw new Error('sin90 write is unavailable')
  const res = await write(body)
  if (!res.ok) {
    const { code, message } = errorOf(res.data)
    throw new WriteFailed(message || 'sin90 write failed', code)
  }
  return res.data
}

export async function exportToFile(): Promise<string | null> {
  const exportFn = window.agent24.sin90ExportToFile
  if (!exportFn) throw new Error('Export is unavailable')
  const res = await exportFn()
  if (!res.ok) {
    const { code, message } = errorOf(res.data)
    if (code === 'cancelled') return null
    throw new WriteFailed(message || 'Export failed', code)
  }
  const data = res.data as { path?: unknown } | null
  return typeof data?.path === 'string' ? data.path : null
}

export async function importFromFile(): Promise<void> {
  const importFn = window.agent24.sin90ImportFromFile
  if (!importFn) throw new Error('Import is unavailable')
  const res = await importFn()
  if (!res.ok) {
    const { code, message } = errorOf(res.data)
    if (code === 'cancelled') return
    throw new WriteFailed(message || 'Import failed', code)
  }
}


/** Optional loop capabilities: a missing endpoint never blocks the old workbench. */
export async function fetchPriority(taskId: string) {
  return sin90Get(`/api/v1/sin90/tasks/${encodeURIComponent(taskId)}/priority`).then(readPriority)
}
export async function fetchCompletionMaterial(week: string) {
  return sin90Get(`/api/v1/sin90/review/weekly/draft?week=${encodeURIComponent(week)}`).then(readCompletedTasks)
}
