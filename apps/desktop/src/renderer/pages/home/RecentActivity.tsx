import { useEffect, useState } from 'react'
import { useLocale, useT } from '../../i18n'
import { listRuns, type Run } from '../agent/api'
import { runsMessages } from '../Runs.i18n'
import { userWords } from '../chat/user-words'
import { homeMessages } from './home.i18n'

function ActivityMark({ status }: { status: string }) {
  const done = status === 'completed' || status === 'done'
  const failed = status === 'failed'
  return (
    <svg className="home-activity-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {done
        ? <path d="M5 12.5 9.5 17 19 7" />
        : failed
          ? <path d="M7 7l10 10M17 7 7 17" />
          : <><path d="M7 3.5h7.2L19 8.2V20.5H7z" /><path d="M14 3.5V8.5h5" /></>}
    </svg>
  )
}

export function RecentActivity({ backendOk, onNavigate }: {
  backendOk: boolean | null
  onNavigate: (page: string) => void
}) {
  const [runs, setRuns] = useState<Run[] | null>(null)
  const t = useT(homeMessages)
  const tr = useT(runsMessages)
  const date = new Intl.DateTimeFormat(useLocale(), { dateStyle: 'short', timeStyle: 'short' })
  useEffect(() => {
    setRuns(null)
    if (!backendOk) return
    let active = true
    // The server returns newest first. Keep this a short preview, not another runs page.
    void listRuns().then((rows) => {
      if (active && Array.isArray(rows)) setRuns(rows.slice(0, 4))
    }, () => { /* The full view reports its own loading errors. */ })
    return () => { active = false }
  }, [backendOk])
  return (
    <section className="home-panel-card home-activity" aria-labelledby="home-activity-heading">
      <header className="home-card-head">
        <div className="home-card-titles">
          <div className="home-card-title-row">
            <h2 id="home-activity-heading">{t('activity.title')}</h2>
            <button type="button" className="home-activity-all" onClick={() => onNavigate('settings/activity')}>{t('activity.all')}</button>
          </div>
          <p>{t('activity.sub')}</p>
        </div>
      </header>
      {!runs?.length ? <p>{t(runs ? 'activity.empty' : 'activity.unavailable')}</p> : (
        <ul className="home-activity-list">
          {runs.map(run => (
            <li key={run.id}>
              <ActivityMark status={run.status} />
              <div>
                <strong title={userWords(run.input.prompt)}>{userWords(run.input.prompt)}</strong>
                <small><time dateTime={run.created_at}>{date.format(new Date(run.created_at))}</time></small>
              </div>
              <span className="home-activity-status" data-state={run.status}>
                {tr(run.status === 'awaiting_approval' ? 'status.awaitingApproval' : `status.${run.status}`)}
              </span>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}
