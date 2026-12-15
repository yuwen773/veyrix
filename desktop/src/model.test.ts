import { describe, expect, it } from 'vitest'
import {
  canReconnect, changeText, connectivityLabel, pauseAdvice, portalStateLabel, portalToneFor, reconnectText, selectProfile, statusState, takePassword, toggleDate,
  type GuardSnapshot, type GuardStatus, type PortalDiagnosis,
} from './model'

const live: GuardSnapshot = {
  updated_at: '2026-12-07T10:00:00.000Z',
  enabled: true, direct_online: true, wifi_profile: 'Campus', wifi_state: 'Ready',
  portal_state: 'Online', paused_reason: null, last_recovery_seconds: null, last_recovery_at: null,
}
const now = Date.parse(live.updated_at)
const running = (snapshot: GuardSnapshot): GuardStatus => ({ service_state: 'Running', snapshot })

describe('guard status', () => {
  it('gives safety pause precedence and marks old status as unknown', () => {
    expect(statusState(running(live), now).name).toBe('校园网在线')
    expect(statusState(running({ ...live, paused_reason: 'rejected' }), now).name).toBe('需要处理')
    expect(statusState(running(live), now + 50_000).name).toBe('等待状态更新')
  })

  it('tells a missing core apart from a status that is still on its way', () => {
    expect(statusState(null, now).key).toBe('waiting')
    expect(statusState(null, now, true).key).toBe('core_missing')
    expect(statusState({ service_state: 'Stopped', snapshot: null }, now).key).toBe('service_down')
  })

  it('uses an eligible saved profile in preference to a private connected profile', () => {
    const privateProfile = { interface_id: 'a', interface_name: 'Wi-Fi', connected: true, name: 'Solo', all_users: false }
    const publicProfile = { ...privateProfile, connected: false, name: 'Campus', all_users: true }
    expect(selectProfile([privateProfile, publicProfile])).toBe(publicProfile)
  })
})

describe('pause advice', () => {
  it('asks for new credentials only when credentials are the likely cause', () => {
    expect(pauseAdvice('凭据被拒绝：upstream echo TopSecretPwd!').primary).toBe('credentials')
    expect(pauseAdvice('连续凭据提交结果均未确认且达到上限，已暂停认证').primary).toBe('credentials')
    expect(pauseAdvice('本次断网的认证提交次数已达上限').primary).toBe('unblock')
    expect(pauseAdvice('写入守卫状态失败，已安全暂停：磁盘已满').primary).toBe('unblock')
    expect(pauseAdvice('守卫状态文件缺失或无法验证').primary).toBe('none')
  })

  it('prefers the stable paused_code over the free-text reason', () => {
    expect(pauseAdvice('写入失败', 'state_unreadable').primary).toBe('none')
    expect(pauseAdvice('whatever raw echo', 'credentials_rejected').primary).toBe('credentials')
    expect(pauseAdvice('whatever', 'unknown_code').primary).toBe('unblock')
  })

  it('explains the pause without echoing the raw reason', () => {
    const advice = pauseAdvice('凭据被拒绝：upstream echo TopSecretPwd! 2023123456')
    expect(advice.text).toBe('账号或密码被拒绝，已暂停自动认证。请修改账号密码后解除暂停。')
    expect(advice.text).not.toContain('TopSecretPwd')
    expect(pauseAdvice(null).primary).toBe('unblock')
  })
})

describe('manual reconnect', () => {
  it('is offered only when it can still do something', () => {
    expect(canReconnect(running(live), now)).toBe(false)
    expect(canReconnect(running({ ...live, direct_online: false }), now)).toBe(true)
    expect(canReconnect(running({ ...live, paused_reason: '凭据被拒绝' }), now)).toBe(false)
    expect(canReconnect({ service_state: 'Stopped', snapshot: null }, now)).toBe(false)
    expect(canReconnect(null, now)).toBe(false)
    expect(canReconnect(running(live), now + 50_000)).toBe(true)
  })

  it('says the same thing in the window and in the tray', () => {
    expect(reconnectText('unavailable', running(live))).toBe('后台服务版本较旧，请升级 Veyrix 后再试')
    expect(reconnectText('refused', running(live))).toBe('当前已连接校园网，无需重连')
    expect(reconnectText('issued', running(live))).toBe('已请求连接目标校园 Wi-Fi')
    expect(reconnectText('timed_out', running(live))).toBe('重连回执超时')
  })
})

describe('change results', () => {
  it('names what was changed instead of a generic done', () => {
    expect(changeText({ type: 'set_enabled', enabled: false }, 'applied')).toBe('已暂停自动守护')
    expect(changeText({ type: 'set_enabled', enabled: true }, 'applied')).toBe('已恢复自动守护')
    expect(changeText({ type: 'update_settings', settings: {} }, 'applied')).toBe('设置已保存')
    expect(changeText({ type: 'update_credentials', credentials: { username: 'u', password: 'p' }, unblock_after_save: true }, 'applied', true))
      .toBe('账号密码已保存，认证暂停已解除')
    expect(changeText({ type: 'update_credentials', credentials: { username: 'u', password: 'p' }, unblock_after_save: true }, 'applied'))
      .toBe('账号密码已保存')
    expect(changeText({ type: 'unblock' }, 'applied')).toBe('已解除认证暂停')
    expect(changeText({ type: 'unblock' }, 'busy')).toBe('后台正在处理其他操作，请稍后重试')
  })
})

it('selects and clears a zero-event day with the same date toggle', () => {
  expect(toggleDate(null, '2026-12-07')).toBe('2026-12-07')
  expect(toggleDate('2026-12-07', '2026-12-07')).toBeNull()
})

describe('portal diagnosis rendering', () => {
  const diagnosis = (portal_state: NonNullable<PortalDiagnosis['portal']>['portal_state'], online: boolean): PortalDiagnosis => ({
    target_found: true,
    link: null,
    internet: { online, connectivity: 'DnsFailure' },
    portal: { portal_state, summary: '', gateway_ready_for_login: portal_state === 'NeedsLogin' },
  })

  it('tones purely by portal_state, using internet only when unknown', () => {
    expect(portalToneFor(diagnosis('LoggedIn', false), false)).toBe('good')
    expect(portalToneFor(diagnosis('NeedsLogin', true), false)).toBe('warning')
    expect(portalToneFor(diagnosis('Unknown', true), false)).toBe('good')
    expect(portalToneFor(diagnosis('Unknown', false), false)).toBe('warning')
    expect(portalToneFor(null, false)).toBe('warning')
    expect(portalToneFor(diagnosis('LoggedIn', true), true)).toBe('running')
  })

  it('labels connectivity kinds and portal states in Chinese', () => {
    expect(connectivityLabel('DnsFailure')).toBe('DNS 解析故障（IP 链路可达）')
    expect(connectivityLabel('Online')).toBe('外网在线')
    expect(connectivityLabel(undefined)).toBeUndefined()
    expect(portalStateLabel('NeedsLogin')).toBe('需要登录')
    expect(portalStateLabel('LoggedIn')).toBe('已登录')
  })
})

it('clears the password field synchronously when taking its value', () => {
  const field = { value: 'test password' }
  expect(takePassword(field)).toBe('test password')
  expect(field.value).toBe('')
})
