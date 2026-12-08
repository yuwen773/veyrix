export type GuardSnapshot = {
  updated_at: string
  enabled: boolean
  direct_online: boolean
  wifi_profile: string
  wifi_state: string
  portal_state: string
  paused_reason: string | null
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
  portal: { summary?: string; state?: string } | null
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

export function statusState(status: GuardStatus | null, now = Date.now()) {
  const snapshot = status?.snapshot
  if (!status) return { name: '等待状态更新', tone: 'neutral', text: '守护状态暂不可用。' }
  if (status.service_state === 'NotInstalled') return { name: '尚未启用', tone: 'neutral', text: '配置校园 Wi-Fi 后即可启用守护。' }
  if (status.service_state !== 'Running') return { name: '服务未运行', tone: 'warning', text: '运行连接诊断以查看后台服务状态。' }
  const updated = snapshot ? Date.parse(snapshot.updated_at) : NaN
  if (!snapshot || !Number.isFinite(updated) || Math.abs(now - updated) > 45_000) {
    return { name: '等待状态更新', tone: 'neutral', text: '正在等待后台服务报告当前连接。' }
  }
  if (snapshot.paused_reason) return { name: '需要处理', tone: 'warning', text: '认证已安全暂停，请核对账号和密码后解除暂停。' }
  if (!snapshot.enabled) return { name: '守护已暂停', tone: 'neutral', text: '服务仍在运行，可以随时恢复自动守护。' }
  if (snapshot.direct_online) return { name: '校园网在线', tone: 'good', text: '目标校园 Wi-Fi 已通过联网检查。' }
  return { name: '正在守护', tone: 'accent', text: '后台服务正在检查目标校园 Wi-Fi 与联网状态。' }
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
