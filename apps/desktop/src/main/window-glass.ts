// VI V1.1「毛玻璃三栏」: the main window's material. On macOS the window is
// the system's sidebar material (NSVisualEffectView); the page leaves its side
// columns see-through and paints everything else. The system itself makes the
// material solid under「减弱透明度」. Elsewhere the window is as it was and the
// page paints the columns solid.
import type { BrowserWindowConstructorOptions } from 'electron'

export function glassWindowOptions(platform: NodeJS.Platform): BrowserWindowConstructorOptions {
  if (platform !== 'darwin') return {}
  return { vibrancy: 'sidebar', visualEffectState: 'followWindow', backgroundColor: '#00000000' }
}

/** The page's theme as `nativeTheme.themeSource` takes it, or null when the
 *  page sent something else. The material's light and dark follow it. */
export function themeSourceOf(theme: unknown): 'dark' | 'light' | null {
  return theme === 'dark' || theme === 'light' ? theme : null
}
