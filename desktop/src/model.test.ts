import { describe, expect, it } from 'vitest'
import { selectProfile, statusState, takePassword, toggleDate, type GuardSnapshot } from './model'

const live: GuardSnapshot = {
  updated_at: '2026-12-07T10:00:00.000Z',
  enabled: true, direct_online: true, wifi_profile: 'Campus', wifi_state: 'Ready',
  portal_state: 'Online', paused_reason: null, last_recovery_seconds: null, last_recovery_at: null,
}
const now = Date.parse(live.updated_at)

describe('guard status', () => {
  it('gives safety pause precedence and marks old status as unknown', () => {
    expect(statusState({ service_state: 'Running', snapshot: live }, now).name).toBe('校园网在线')
    expect(statusState({ service_state: 'Running', snapshot: { ...live, paused_reason: 'rejected' } }, now).name).toBe('需要处理')
    expect(statusState({ service_state: 'Running', snapshot: live }, now + 50_000).name).toBe('等待状态更新')
  })

  it('uses an eligible saved profile in preference to a private connected profile', () => {
    const privateProfile = { interface_id: 'a', interface_name: 'Wi-Fi', connected: true, name: 'Solo', all_users: false }
    const publicProfile = { ...privateProfile, connected: false, name: 'Campus', all_users: true }
    expect(selectProfile([privateProfile, publicProfile])).toBe(publicProfile)
  })
})

it('selects and clears a zero-event day with the same date toggle', () => {
  expect(toggleDate(null, '2026-12-07')).toBe('2026-12-07')
  expect(toggleDate('2026-12-07', '2026-12-07')).toBeNull()
})

it('clears the password field synchronously when taking its value', () => {
  const field = { value: 'test password' }
  expect(takePassword(field)).toBe('test password')
  expect(field.value).toBe('')
})
