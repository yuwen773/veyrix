export type GuardSnapshot = {
  updated_at: string
  enabled: boolean
  direct_online: boolean
  wifi_profile: string
  wifi_state: string
  portal_state: string
  paused_reason: string | null
  paused_code?: string | null
  last_recovery_seconds: number | null
  last_recovery_at: string | null
  effective_config?: {
    reclaim_other_profiles: boolean
    allow_active_disconnect: boolean
    keep_awake_on_ac: boolean
    ignore_profiles_count: number
  }
}

export type GuardStatus = {
  service_state: 'NotInstalled' | 'Stopped' | 'Running' | 'Other'
  snapshot: GuardSnapshot | null
}

export type WifiProfile = {
  interface_id: string
  interface_name: string
  name: string
  all_users: boolean
  connected: boolean
}

export type Range = 'last_7_days' | 'today'
export type Availability = 'available' | 'partial' | 'unavailable'
export type Day = { date: string; interruptions: number | null; confirmed_recoveries: number | null }
export type Episode = {
  id: string
  started_at_ms: number
  finished_at_ms: number | null
  elapsed_ms: number | null
  origin: 'observed_transition' | 'initial_fault'
  state: string
}
export type Step = { seq: number; happened_at_ms: number; kind: string; result: string }
export type Cursor = Pick<Episode, 'started_at_ms' | 'id'>
export type HistoryQuery =
  | { type: 'overview'; range: Range }
  | { type: 'episodes'; range: Range; date: string | null; before: Cursor | null }
  | { type: 'episode_details'; id: string; after: number | null }
export type HistoryReply =
  | { type: 'overview'; days: Day[]; availability: Availability }
  | { type: 'episodes'; episodes: Episode[]; next: Cursor | null; availability: Availability }
  | { type: 'episode_details'; episode: Episode; steps: Step[]; next: number | null; availability: Availability }
  | { type: 'error'; code: string }

export type WifiTarget = { interface_id: string; profile_name: string }
export type Credentials = { username: string; password: string }
export type GuardChange =
  | { type: 'enable_guard'; target: WifiTarget; credentials: Credentials | null }
  | { type: 'update_credentials'; credentials: Credentials; unblock_after_save: boolean }
  | { type: 'update_settings'; settings: {
    target?: WifiTarget
    reclaim_other_profiles?: boolean
    allow_active_disconnect?: boolean
    keep_awake_on_ac?: boolean
    add_ignored_profiles?: string[]
    remove_ignored_profiles?: string[]
  }}
  | { type: 'set_enabled'; enabled: boolean }
  | { type: 'unblock' }

export type PortalDiagnosis = {
  target_found: boolean
  link: { state_label: string; profile_name: string } | null
  internet: { online: boolean; connectivity?: string } | null
  portal: {
    portal_state: 'Unknown' | 'LoggedIn' | 'NeedsLogin'
    summary: string
    gateway_ready_for_login: boolean
  } | null
  exported_path?: string | null
}

/** Rust `ConnectivityKind` / `PortalState` 枚举值到用户文案的映射（单一前端映射点）。 */
export const connectivityLabels: Record<string, string> = {
  Online: '外网在线',
  DnsFailure: 'DNS 解析故障（IP 链路可达）',
  ConnectivityUnknown: 'DNS 全部失败且连通性未知',
  MixedFailure: 'DNS/传输混合异常',
  HttpOrTlsFailure: 'HTTP/TLS 或门户拦截异常',
  TransportUnreachable: '外网传输不可达',
}

export function connectivityLabel(value: string | null | undefined): string | undefined {
  if (!value) return undefined
  return connectivityLabels[value] ?? value
}

export function portalStateLabel(value: string | null | undefined): string {
  switch (value) {
    case 'LoggedIn': return '已登录'
    case 'NeedsLogin': return '需要登录'
    case 'Unknown': return '未知'
    default: return value ?? '未知'
  }
}

/** 按 Rust 给出的 `portal_state` 判定门户卡片状态（不再依赖不存在的 `state` 字段）。 */
export function portalToneFor(
  diagnosis: PortalDiagnosis | null,
  diagnosing: boolean,
): 'running' | 'good' | 'warning' {
  if (diagnosing) return 'running'
  if (!diagnosis?.portal) return 'warning'
  if (diagnosis.portal.portal_state === 'LoggedIn') return 'good'
  if (diagnosis.portal.portal_state === 'NeedsLogin') return 'warning'
  return diagnosis.internet?.online ? 'good' : 'warning'
}

export function takePassword(field: { value: string }): string {
  const value = field.value
  field.value = ''
  return value
}

export function toggleDate(selectedDate: string | null, clickedDate: string): string | null {
  return selectedDate === clickedDate ? null : clickedDate
}

export function selectProfile(profiles: WifiProfile[]): WifiProfile | undefined {
  return profiles.find(profile => profile.all_users && profile.connected)
    ?? profiles.find(profile => profile.all_users)
}

export type NoticeTone = 'good' | 'warning' | 'info'
export type Notice = { message: string; tone: NoticeTone }

const STATUS_STALE_MS = 45_000

function isFresh(status: GuardStatus, now: number) {
  const updated = status.snapshot ? Date.parse(status.snapshot.updated_at) : NaN
  return Number.isFinite(updated) && Math.abs(now - updated) <= STATUS_STALE_MS
}

/** 手动重连只在确实可能有用时提供：服务在运行、认证未暂停、且当前不在线。 */
export function canReconnect(status: GuardStatus | null, now = Date.now()): boolean {
  if (status?.service_state !== 'Running' || !status.snapshot) return false
  if (status.snapshot.paused_reason) return false
  return !isFresh(status, now) || !status.snapshot.direct_online
}

export type PauseAdvice = {
  text: string
  /** 此刻最该按的那一个动作；none 表示系统无法替用户解决，只说明原因。 */
  primary: 'credentials' | 'unblock' | 'none'
}

/**
 * 把后台的暂停原因翻译成用户能照做的说明。只按关键词归类，不回显原因原文：
 * 原文里可能带着门户回声的内容。
 */
const pauseAdviceByCode: Record<string, PauseAdvice> = {
  storage_write: { text: 'Veyrix 无法保存守护状态，已暂停自动认证。请检查磁盘空间和目录权限后解除暂停。', primary: 'unblock' },
  state_unreadable: { text: '守护状态文件缺失或无法验证，已暂停自动认证。请恢复可信备份或重新安装 Veyrix。', primary: 'none' },
  login_unknown: { text: '多次认证结果未确认，已暂停自动认证。请核对账号密码后解除暂停。', primary: 'credentials' },
  credentials_rejected: { text: '账号或密码被拒绝，已暂停自动认证。请修改账号密码后解除暂停。', primary: 'credentials' },
  binding_rejected: { text: '门户拒绝了当前设备或 VLAN 绑定，已暂停自动认证。请在校园网管理页面核实绑定后解除暂停。', primary: 'unblock' },
  manual_verification: { text: '门户要求人工验证，已暂停自动认证。请在浏览器中完成验证后解除暂停。', primary: 'unblock' },
  protocol_changed: { text: '门户协议或配置发生变化，已暂停自动认证。请升级 Veyrix 后解除暂停。', primary: 'unblock' },
  legacy_conflict: { text: '检测到旧版守护服务冲突，已暂停自动认证。请关闭旧版守护后解除暂停。', primary: 'unblock' },
  legacy_record: { text: '检测到旧版或回退的守护记录，已暂停自动认证。请核验网络和账号状态后解除暂停。', primary: 'unblock' },
  portal_temporary: { text: '门户暂时异常，已暂停自动认证。请稍后解除暂停，Veyrix 会重新尝试。', primary: 'unblock' },
  unknown: { text: '自动认证已暂停。确认网络和账号状态后解除暂停，Veyrix 会重新尝试。', primary: 'unblock' },
}

export function pauseAdvice(reason: string | null | undefined, code?: string | null): PauseAdvice {
  if (code && pauseAdviceByCode[code]) return pauseAdviceByCode[code]
  // 旧快照无 paused_code 时的兼容回退；新快照一律走上面的稳定码。
  const value = reason ?? ''
  if (/写入|持久化/.test(value)) {
    return { text: 'Veyrix 无法保存守护状态，已暂停自动认证。请检查磁盘空间和目录权限后解除暂停。', primary: 'unblock' }
  }
  if (/缺失|损坏|不可读|无法验证/.test(value)) {
    return { text: '守护状态文件缺失或无法验证，已暂停自动认证。请恢复可信备份或重新安装 Veyrix。', primary: 'none' }
  }
  if (/未确认|结果未知/.test(value)) {
    return { text: '多次认证结果未确认，已暂停自动认证。请核对账号密码后解除暂停。', primary: 'credentials' }
  }
  if (/凭据|密码|账号/.test(value)) {
    return { text: '账号或密码被拒绝，已暂停自动认证。请修改账号密码后解除暂停。', primary: 'credentials' }
  }
  if (/VLAN|MAC|绑定/.test(value)) {
    return { text: '门户拒绝了当前设备或 VLAN 绑定，已暂停自动认证。请在校园网管理页面核实绑定后解除暂停。', primary: 'unblock' }
  }
  if (/人工验证|验证码/.test(value)) {
    return { text: '门户要求人工验证，已暂停自动认证。请在浏览器中完成验证后解除暂停。', primary: 'unblock' }
  }
  if (/协议|TLS/.test(value)) {
    return { text: '门户协议或配置发生变化，已暂停自动认证。请升级 Veyrix 后解除暂停。', primary: 'unblock' }
  }
  if (/旧版冲突/.test(value)) {
    return { text: '检测到旧版守护服务冲突，已暂停自动认证。请关闭旧版守护后解除暂停。', primary: 'unblock' }
  }
  if (/旧版|回退/.test(value)) {
    return { text: '检测到旧版或回退的守护记录，已暂停自动认证。请核验网络和账号状态后解除暂停。', primary: 'unblock' }
  }
  if (/暂时异常/.test(value)) {
    return { text: '门户暂时异常，已暂停自动认证。请稍后解除暂停，Veyrix 会重新尝试。', primary: 'unblock' }
  }
  return { text: '自动认证已暂停。确认网络和账号状态后解除暂停，Veyrix 会重新尝试。', primary: 'unblock' }
}

export function statusState(status: GuardStatus | null, now = Date.now(), coreError = false) {
  const snapshot = status?.snapshot
  if (!status) {
    return coreError
      ? { key: 'core_missing', name: '无法连接核心组件', tone: 'warning', text: 'Veyrix 核心组件不可用，请重新安装 Veyrix。' }
      : { key: 'waiting', name: '等待状态更新', tone: 'neutral', text: '守护状态暂不可用。' }
  }
  if (status.service_state === 'NotInstalled') {
    return { key: 'not_installed', name: '尚未启用', tone: 'neutral', text: '配置校园 Wi-Fi 后即可启用守护。' }
  }
  if (status.service_state !== 'Running') {
    return { key: 'service_down', name: '服务未运行', tone: 'warning', text: '后台服务未运行，重新配置守护后即可恢复。' }
  }
  if (!snapshot || !isFresh(status, now)) {
    return { key: 'waiting', name: '等待状态更新', tone: 'neutral', text: '正在等待后台服务报告当前连接。' }
  }
  if (snapshot.paused_reason) {
    return { key: 'paused', name: '需要处理', tone: 'warning', text: pauseAdvice(snapshot.paused_reason, snapshot.paused_code).text }
  }
  if (!snapshot.enabled) {
    return { key: 'guard_paused', name: '守护已暂停', tone: 'neutral', text: '自动守护已暂停，后台服务仍在运行，可随时恢复。' }
  }
  if (snapshot.direct_online) {
    return { key: 'online', name: '校园网在线', tone: 'good', text: '目标校园 Wi-Fi 已通过联网检查。' }
  }
  return { key: 'guarding', name: '正在守护', tone: 'accent', text: '后台服务正在检查目标校园 Wi-Fi 与联网状态。' }
}

export function reconnectText(code: string, status: GuardStatus | null): string {
  if (code === 'issued') return resultText.issued
  if (code === 'unavailable' && status?.service_state === 'Running') return '后台服务版本较旧，请升级 Veyrix 后再试'
  if (code === 'refused' && status?.snapshot?.direct_online) return '当前已连接校园网，无需重连'
  return resultText[code] ?? '重连暂不可用'
}

export function changeText(change: GuardChange, result: string, wasPaused = false): string {
  if (result !== 'applied') return resultText[result] ?? '操作结果暂不可用'
  switch (change.type) {
    case 'set_enabled': return change.enabled ? '已恢复自动守护' : '已暂停自动守护'
    case 'update_settings': return '设置已保存'
    case 'update_credentials': return wasPaused ? '账号密码已保存，认证暂停已解除' : '账号密码已保存'
    case 'unblock': return '已解除认证暂停'
    case 'enable_guard': return '守护已启用'
  }
}

export const resultText: Record<string, string> = {
  applied: '操作已完成',
  authorization_cancelled: '管理员授权已取消',
  wifi_changed: 'Wi-Fi 配置已变更，请重新选择',
  legacy_conflict: '检测到正在使用的旧版守护服务',
  configuration_save_failed: '配置保存失败',
  saved_but_service_unavailable: '配置已保存，后台服务尚未启动',
  saved_but_unblock_failed: '密码已保存，解除认证暂停失败',
  needs_administrator_review: '操作结果待确认，请检查服务状态',
  component_verification_failed: '安装组件验证未通过，请打开可信安装包',
  busy: '后台正在处理其他操作，请稍后重试',
  invalid_request: '请求无效，请检查表单后重试',
  issued: '已请求连接目标校园 Wi-Fi',
  refused: '服务未能发出重连请求',
  timed_out: '重连回执超时',
  unavailable: '后台服务暂不可用',
}

export const phases: Record<string, string> = {
  saving_configuration: '保存配置', installing_service: '启动后台服务', checking_service: '检查守护状态',
}

export const episodeLabels: Record<string, string> = {
  recovering: '正在恢复', attention_required: '需要处理', recovered_with_guard: '守护操作后恢复',
  recovered_observed: '已观察到恢复', recovered_with_user_action: '手动操作后恢复',
  observation_ended: '观察已结束', manual_reconnect: '手动重连',
}
