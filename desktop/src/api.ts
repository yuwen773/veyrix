import { invoke } from '@tauri-apps/api/core'
import type { GuardChange, GuardStatus, HistoryQuery, HistoryReply, PortalDiagnosis, WifiProfile } from './model'

type Envelope<T> = { ok: boolean; data?: T; error?: { message?: string } }
export type DesktopUpdate = { tag: string; version: string; prerelease: boolean }
export type ProjectLink = 'repository' | 'changelog' | 'issues' | { release: string }
function extract<T>(envelope: Envelope<T>): T {
  if (!envelope.ok || envelope.data === undefined) throw new Error(envelope.error?.message ?? '读取结果失败')
  return envelope.data
}

export const api = {
  status: async () => extract(await invoke<Envelope<GuardStatus>>('status')),
  wifi: async () => extract(await invoke<Envelope<{ profiles: WifiProfile[] }>>('wifi_profiles')).profiles,
  history: (query: HistoryQuery) => invoke<HistoryReply>('history', { query }),
  diagnose: async () => extract(await invoke<Envelope<PortalDiagnosis>>('diagnose')),
  logs: async () => extract(await invoke<Envelope<{ entries: string[] }>>('recent_logs')).entries,
  reconnect: () => invoke<string>('reconnect'),
  change: (request: GuardChange) => invoke<string>('apply_guard_change', { request }),
  exportDiagnostic: () => invoke<string>('export_diagnostic'),
  revealDiagnostic: (path: string) => invoke<void>('reveal_diagnostic', { path }),
  autostart: () => invoke<boolean>('tray_autostart'),
  setAutostart: (enabled: boolean) => invoke<void>('set_tray_autostart', { enabled }),
  windowStartDragging: () => invoke<void>('window_start_dragging'),
  windowMinimize: () => invoke<void>('window_minimize'),
  windowToggleMaximize: () => invoke<boolean>('window_toggle_maximize'),
  windowClose: () => invoke<void>('window_close'),
  windowIsMaximized: () => invoke<boolean>('window_is_maximized'),
  trayHide: () => invoke<void>('tray_hide'),
  trayOpenPage: (page: 'overview' | 'diagnose' | 'settings') => invoke<void>('tray_open_page', { page }),
  trayToggleGuard: () => invoke<string>('tray_toggle_guard'),
  trayQuit: () => invoke<void>('tray_quit'),
  syncPreferences: (theme: string, reduced: boolean) => invoke<void>('sync_preferences', { theme, reduced }),
  desktopVersion: () => invoke<string>('desktop_version'),
  checkDesktopUpdate: () => invoke<DesktopUpdate | null>('check_desktop_update'),
  openProjectLink: (link: ProjectLink) => invoke<void>('open_project_link', { link }),
}
