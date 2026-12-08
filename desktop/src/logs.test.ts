import { describe, expect, it } from 'vitest'
import { buildActivityEvents, parseLogLine } from './logs'

const SAMPLE_LOGS = [
  '[2026-12-07 19:26:56] [WARN] DNS 解析故障（无域名 IP 仍可达）：不计入断网判定，不消耗主动断线额度。',
  '[2026-12-07 19:26:56] [INFO] 状态=DNS 解析异常 | Wi-Fi=已连接 | DNS 解析故障（IP 链路可达）：不计入断网判定，保留主动断线额度',
  '[2026-12-07 19:26:59] [INFO] DNS 与外网连通性已恢复。',
  '[2026-12-07 19:26:59] [INFO] 校园网已恢复在线，本次耗时 6.55 秒。',
  '[2026-12-07 19:26:59] [INFO] 状态=校园网在线 | Wi-Fi=已连接 | 外网在线',
  '[2026-12-07 19:27:48] [INFO] 状态=HTTP/TLS 异常 | Wi-Fi=已连接 | DNS 已解析但 HTTP/TLS 响应异常：不视为物理链路假死，保留主动断线额度',
  '[2026-12-07 19:27:50] [INFO] 校园网已恢复在线，本次耗时 2.46 秒。',
  '[2026-12-07 19:27:50] [INFO] 状态=校园网在线 | Wi-Fi=已连接 | 外网在线',
  '[2026-12-07 20:45:55] [INFO] 状态=HTTP/TLS 异常 | Wi-Fi=已连接 | DNS 已解析但 HTTP/TLS 响应异常：不视为物理链路假死，保留主动断线额度',
  '[2026-12-07 20:45:57] [INFO] 校园网已恢复在线，本次耗时 3.46 秒。',
  '[2026-12-07 20:45:57] [INFO] 状态=校园网在线 | Wi-Fi=已连接 | 外网在线',
]

describe('recent run log parsing and grouping', () => {
  it('parses structured status lines cleanly', () => {
    const line = parseLogLine(SAMPLE_LOGS[5], 5)
    expect(line.date).toBe('2026-12-07')
    expect(line.time).toBe('19:27:48')
    expect(line.level).toBe('INFO')
    expect(line.state).toBe('HTTP/TLS 异常')
    expect(line.wifi).toBe('已连接')
    expect(line.detail).toContain('保留主动断线额度')
  })

  it('groups noisy recovery sequences into concise newest-first activity events', () => {
    const result = buildActivityEvents(SAMPLE_LOGS)
    expect(result.events).toHaveLength(3)
    expect(result.recoveredCount).toBe(3)
    expect(result.issueCount).toBe(0)

    expect(result.events[0].time).toBe('20:45:57')
    expect(result.events[0].title).toBe('网络短暂波动后已恢复')
    expect(result.events[0].durationSeconds).toBeCloseTo(3.46)
    expect(result.events[0].lines).toHaveLength(3)

    expect(result.events[2].time).toBe('19:26:59')
    expect(result.events[2].title).toBe('DNS 波动后已自动恢复')
    expect(result.events[2].durationSeconds).toBeCloseTo(6.55)
    expect(result.events[2].lines).toHaveLength(5)
  })

  it('keeps unrecovered warnings and malformed lines visible without dropping data', () => {
    const result = buildActivityEvents([
      '[2026-12-07 21:00:01] [ERROR] 后台服务管道连接失败',
      'raw unstructured trace line',
    ])
    expect(result.events).toHaveLength(2)
    expect(result.issueCount).toBe(1)
    expect(result.events[1].tone).toBe('error')
    expect(result.events[0].lines[0].raw).toBe('raw unstructured trace line')
  })
})
