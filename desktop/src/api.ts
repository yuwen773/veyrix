import { invoke } from '@tauri-apps/api/core'
import type { GuardChange, GuardStatus, HistoryQuery, HistoryReply, PortalDiagnosis, WifiProfile } from './model'

type Envelope<T> = { ok: boolean; data?: T; error?: { code?: string; message?: string } }
export type DesktopUpdate = { tag: string; version: string; prerelease: boolean }
export type ProjectLink = 'repository' | 'changelog' | 'issues' | { release: string }
export type PluginPermission =
  | 'storage_private'
  | 'notifications'
  | 'network_traffic_observe'
  | 'background_run'
  | 'windows_service'
  | 'apps_launch_known'
export type PluginContribution = { id: string; label: string; page: string }
export type PluginIssue = { code: string; detail?: string; pluginId?: string }
export type InstalledPlugin = {
  id: string
  name: string
  version: string
  enabled: boolean
  pausedAtUnixMs: number | null
  publisher: string
  permissions: PluginPermission[]
  knownApps?: string[]
  contributions: PluginContribution[]
  hasWorker: boolean
  hasCollector: boolean
  policyRestriction: string | null
}
export type PluginSnapshot = {
  plugins: InstalledPlugin[]
  errors: PluginIssue[]
  trustConfigured: boolean
}
export type PluginMarketPackage = {
  pluginId: string
  name: string
  summary: string
  description: string
  publisher: string
  version: string
  permissions: PluginPermission[]
  knownApps?: string[]
  packageBytes: number
  packageSha256: string
  availability: string
  unavailableReason: string | null
}
export type PluginMarketSnapshot = {
  channel: string
  freshness: 'online' | 'cached' | 'offline' | 'expired' | 'unavailable'
  sequence: number
  issuedAtUnixMs: number
  expiresAtUnixMs: number
  checkedAtUnixMs: number
  packages: PluginMarketPackage[]
  errors: PluginIssue[]
}
export type PluginViewBounds = { x: number; y: number; width: number; height: number }
export type LogEventKind =
  | 'generic'
  | 'state'
  | 'recovery'
  | 'connectivity_recovery'
  | 'portal_auth'
  | 'wifi_action'
  | 'pause'
  | 'diagnostic'
export type LogTopic = 'dns' | 'http' | 'portal' | 'wifi' | 'pause' | 'auth'
export type LogEntry = {
  date: string
  time: string
  timestamp_ms: number
  level: 'INFO' | 'WARN' | 'ERROR'
  message: string
  kind: LogEventKind
  state: string | null
  state_code?: string | null
  wifi: string | null
  wifi_code?: string | null
  detail: string | null
  duration_seconds: number | null
  topics: LogTopic[]
  recovered: boolean
  fault: boolean
}
export type LogsReply = {
  requested_lines: number
  count: number
  entries: string[]
  events: LogEntry[]
}
export type CoreError = Error & { code?: string }

function extract<T>(envelope: Envelope<T>): T {
  if (!envelope.ok || envelope.data === undefined) {
    const error = new Error(envelope.error?.message ?? '读取结果失败') as CoreError
    error.code = envelope.error?.code
    throw error
  }
  return envelope.data
}

export const api = {
  status: async () => extract(await invoke<Envelope<GuardStatus>>('status')),
  wifi: async () => extract(await invoke<Envelope<{ profiles: WifiProfile[] }>>('wifi_profiles')).profiles,
  history: (query: HistoryQuery) => invoke<HistoryReply>('history', { query }),
  diagnose: async () => extract(await invoke<Envelope<PortalDiagnosis>>('diagnose')),
  logs: async () => extract(await invoke<Envelope<LogsReply>>('recent_logs')),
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
  plugins: () => invoke<PluginSnapshot>('plugin_manager_list'),
  pluginMarket: () => invoke<PluginMarketSnapshot>('plugin_market_snapshot'),
  refreshPluginMarket: (force: boolean) =>
    invoke<PluginMarketSnapshot>('plugin_market_refresh', { force }),
  installMarketPlugin: (pluginId: string, version: string, enable: boolean) =>
    invoke<PluginSnapshot>('plugin_market_install', { pluginId, version, enable }),
  pickPluginPackage: () => invoke<string | null>('plugin_manager_pick_package'),
  installPlugin: (packagePath: string, enable: boolean) =>
    invoke<PluginSnapshot>('plugin_manager_install_local', { packagePath, enable }),
  setPluginEnabled: (pluginId: string, enabled: boolean) =>
    invoke<PluginSnapshot>('plugin_manager_set_enabled', { pluginId, enabled }),
  rollbackPlugin: (pluginId: string) =>
    invoke<PluginSnapshot>('plugin_manager_rollback', { pluginId }),
  uninstallPlugin: (pluginId: string, deleteData: boolean) =>
    invoke<PluginSnapshot>('plugin_manager_uninstall', { pluginId, deleteData }),
  openPluginView: (pluginId: string, bounds: PluginViewBounds) =>
    invoke<void>('plugin_view_open', { pluginId, bounds }),
  setPluginViewBounds: (pluginId: string, bounds: PluginViewBounds) =>
    invoke<void>('plugin_view_bounds', { pluginId, bounds }),
  setPluginViewTheme: (pluginId: string, theme: string) =>
    invoke<void>('plugin_view_theme', { pluginId, theme }),
  closePluginView: (pluginId: string) => invoke<void>('plugin_view_close', { pluginId }),
}
