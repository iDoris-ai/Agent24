import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { StartupGate } from './startup/StartupGate'
import './styles.css'
import { reportLocaleToMain } from './i18n'

// The stored language was chosen in this renderer; main keeps a copy for the tray.
reportLocaleToMain()

const rootElement = document.getElementById('root')
if (!rootElement) {
  throw new Error('Root element #root not found')
}

createRoot(rootElement).render(
  <StrictMode>
    <StartupGate />
  </StrictMode>,
)
