// FU-322: which tray image each platform loads (VI: the menu bar and the tray
// use the single-colour symbol; the files are drawn by tools/vi/render_icons.py).
// macOS takes a Template Image and colours it itself. Windows has no template
// images, so the symbol comes in two colours and follows the taskbar: Electron 34
// has no API for the taskbar's theme, and `nativeTheme` follows the app's own
// theme (ipc sets `themeSource`), so the registry value is read once at start.
// Linux gets the warm-white symbol (the usual panels are dark).
import { execFileSync } from 'node:child_process'

export interface TrayImage {
  /** File name under apps/desktop/assets. */
  file: string
  /** Hand it to macOS as a Template Image. */
  template: boolean
}

export function trayImageFor(platform: NodeJS.Platform, taskbarIsLight: boolean): TrayImage {
  if (platform === 'darwin') return { file: 'trayTemplate.png', template: true }
  if (platform === 'win32') return { file: taskbarIsLight ? 'trayDark.png' : 'trayLight.png', template: false }
  return { file: 'trayLinux.png', template: false }
}

const PERSONALIZE = 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize'

/** `reg query … /v SystemUsesLightTheme` output → whether the taskbar is light;
 *  anything unreadable counts as dark (the Windows 10 default, and no key at all
 *  on older Windows). */
export function parseSystemUsesLightTheme(out: string): boolean {
  const m = /SystemUsesLightTheme\s+REG_DWORD\s+0x([0-9a-f]+)/i.exec(out)
  return m ? parseInt(m[1], 16) !== 0 : false
}

export function windowsTaskbarIsLight(): boolean {
  try {
    return parseSystemUsesLightTheme(execFileSync('reg', ['query', PERSONALIZE, '/v', 'SystemUsesLightTheme'], { encoding: 'utf8', timeout: 2000, windowsHide: true }))
  } catch {
    return false
  }
}
