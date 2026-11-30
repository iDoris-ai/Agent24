import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
// Base components first: the page styles loaded after it (styles.css, shell.css, each page's css) can override it.
import './ui/ui.css'
import { StartupGate } from './startup/StartupGate'
import './styles.css'
import './shell.css' // after styles.css: it overrides it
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
