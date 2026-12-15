import { describe, expect, it } from 'vitest'
import type { LogEntry } from './api'
import { buildActivityEvents, entriesToLogEntries } from './logs'

function entry(partial: Partial<LogEntry> & Pick<LogEntry, 'time' | 'message' | 'level'>): LogEntry {
  return {
    date: '2026-12-07',
    timestamp_ms: Date.parse(`2026-12-07T${partial.time}`),
    kind: 'generic',
    state: null,
    wifi: null,
    detail: null,
    duration_seconds: null,
    topics: [],
    recovered: false,
    fault: partial.level !== 'INFO',
    ...partial,
  }
}

const DNS_SEQUENCE: LogEntry[] = [
  entry({
    time: '19:26:56',
    level: 'WARN',
    message: 'DNS 解析故障（无域名 IP 仍可达）：不计入断网判定，不消耗主动断线额度。',
    kind: 'diagnostic',
    topics: ['dns'],
    fault: true,
  }),
  entry({
    time: '19:26:56',
    level: 'INFO',
    message: '状态=DNS 解析异常 | Wi-Fi=已连接 | DNS 解析故障（IP 链路可达）：不计入断网判定，保留主动断线额度',
    kind: 'state',
    state: 'DNS 解析异常',
    wifi: '已连接',
    detail: 'DNS 解析故障（IP 链路可达）：不计入断网判定，保留主动断线额度',
    topics: ['dns'],
    fault: true,
  }),
  entry({
    time: '19:26:59',
    level: 'INFO',
    message: 'DNS 与外网连通性已恢复。',
    kind: 'connectivity_recovery',
    topics: ['dns'],
    recovered: true,
  }),
  entry({
    time: '19:26:59',
    level: 'INFO',
    message: '校园网已恢复在线，本次耗时 6.55 秒。',
    kind: 'recovery',
    duration_seconds: 6.55,
    recovered: true,
  }),
  entry({
    time: '19:26:59',
    level: 'INFO',
    message: '状态=校园网在线 | Wi-Fi=已连接 | 外网在线',
    kind: 'state',
    state: '校园网在线',
    wifi: '已连接',
    detail: '外网在线',
    fault: false,
  }),
]

function httpSequence(start: string, duration: number): LogEntry[] {
  const [h, m, s] = start.split(':').map(Number)
  const at = (delta: number) => {
    const total = h * 3600 + m * 60 + s + delta
    const pad = (value: number) => String(value).padStart(2, '0')
    return `${pad(Math.floor(total / 3600) % 24)}:${pad(Math.floor(total / 60) % 60)}:${pad(total % 60)}`
  }
  return [
    entry({
      time: at(0),
      level: 'INFO',
      message: '状态=HTTP/TLS 异常 | Wi-Fi=已连接 | DNS 已解析但 HTTP/TLS 响应异常：不视为物理链路假死，保留主动断线额度',
      kind: 'state',
      state: 'HTTP/TLS 异常',
      wifi: '已连接',
      detail: 'DNS 已解析但 HTTP/TLS 响应异常：不视为物理链路假死，保留主动断线额度',
      topics: ['http'],
      fault: true,
    }),
    entry({
      time: at(2),
      level: 'INFO',
      message: `校园网已恢复在线，本次耗时 ${duration.toFixed(2)} 秒。`,
      kind: 'recovery',
      duration_seconds: duration,
      recovered: true,
    }),
    entry({
      time: at(2),
      level: 'INFO',
      message: '状态=校园网在线 | Wi-Fi=已连接 | 外网在线',
      kind: 'state',
      state: '校园网在线',
      wifi: '已连接',
      detail: '外网在线',
      fault: false,
    }),
  ]
}

const SAMPLE_LOGS = [...DNS_SEQUENCE, ...httpSequence('19:27:48', 2.46), ...httpSequence('20:45:55', 3.46)]

describe('recent run log grouping', () => {
  it('groups structured recovery sequences into concise newest-first activity events', () => {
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

  it('keeps structured fields on parsed lines without text parsing', () => {
    const result = buildActivityEvents(SAMPLE_LOGS)
    const stateLine = result.parsed[1]
    expect(stateLine.state).toBe('DNS 解析异常')
    expect(stateLine.wifi).toBe('已连接')
    expect(stateLine.detail).toContain('保留主动断线额度')
  })

  it('groups by state_code even when the Chinese state label differs', () => {
    const result = buildActivityEvents([
      entry({
        time: '21:00:01',
        level: 'INFO',
        message: 'state changed',
        kind: 'state',
        state: '已变更的中文文案',
        state_code: 'other',
        wifi_code: 'connected',
        detail: 'x',
        fault: true,
      }),
      entry({
        time: '21:00:02',
        level: 'INFO',
        message: 'state changed',
        kind: 'state',
        state: '另一个自定义文案',
        state_code: 'online',
        detail: '外网在线',
        fault: false,
      }),
    ])
    expect(result.events[0].tone).toBe('good')
    expect(result.events[0].tags).toContain('Wi-Fi 保持连接')
  })

  it('parses legacy text entries when a core returns no events', () => {
    const parsed = entriesToLogEntries([
      '[2026-12-07 19:26:56] [WARN] DNS 解析故障',
      'not a structured line',
    ])
    expect(parsed).toHaveLength(2)
    expect(parsed[0]).toMatchObject({ date: '2026-12-07', time: '19:26:56', level: 'WARN', fault: true })
    expect(parsed[0].message).toBe('DNS 解析故障')
    expect(parsed[1].message).toBe('not a structured line')
    expect(buildActivityEvents(parsed).events.length).toBeGreaterThan(0)
  })

  it('keeps unrecovered faults and generic lines visible without dropping data', () => {
    const result = buildActivityEvents([
      entry({
        time: '21:00:01',
        level: 'ERROR',
        message: '后台服务管道连接失败',
        fault: true,
      }),
      entry({
        time: '21:00:02',
        level: 'INFO',
        message: 'raw unstructured trace line',
        timestamp_ms: 0,
        fault: false,
      }),
    ])
    expect(result.events).toHaveLength(2)
    expect(result.issueCount).toBe(1)
    expect(result.events[1].tone).toBe('error')
    expect(result.events[0].lines[0].message).toBe('raw unstructured trace line')
  })
})
