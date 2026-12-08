export type LogLevel = 'INFO' | 'WARN' | 'ERROR'
export type LogTone = 'good' | 'warning' | 'error' | 'accent' | 'neutral'

export type ParsedLogLine = {
  index: number
  raw: string
  date: string
  time: string
  timestampMs: number | null
  level: LogLevel
  message: string
  state?: string
  wifi?: string
  detail?: string
}

export type ActivityEvent = {
  id: string
  tone: LogTone
  title: string
  summary: string
  date: string
  time: string
  durationSeconds: number | null
  tags: string[]
  lines: ParsedLogLine[]
  hasIssue: boolean
}

const LINE_RE = /^\[(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2}:\d{2})\]\s+\[(INFO|WARN|ERROR)\]\s+(.*)$/
const STATUS_RE = /^状态=([^|]+?)\s*\|\s*Wi-Fi=([^|]+?)(?:\s*\|\s*(.*))?$/
const RECOVERED_RE = /恢复在线(?:，本次耗时\s*([\d.]+)\s*秒)?/

export function parseLogLine(raw: string, index: number): ParsedLogLine {
  const trimmed = raw.trim()
  const match = LINE_RE.exec(trimmed)
  if (!match) {
    return {
      index,
      raw,
      date: '',
      time: '',
      timestampMs: null,
      level: 'INFO',
      message: trimmed,
    }
  }
  const [, date, time, levelRaw, message] = match
  const level = levelRaw as LogLevel
  const parsedMs = Date.parse(`${date}T${time}`)
  const timestampMs = Number.isFinite(parsedMs) ? parsedMs : null
  const statusMatch = STATUS_RE.exec(message)
  if (statusMatch) {
    return {
      index,
      raw,
      date,
      time,
      timestampMs,
      level,
      message,
      state: statusMatch[1].trim(),
      wifi: statusMatch[2].trim(),
      detail: statusMatch[3]?.trim() || undefined,
    }
  }
  return { index, raw, date, time, timestampMs, level, message }
}

function isOnlineState(line: ParsedLogLine): boolean {
  return line.state === '校园网在线'
}

function isRecoveryMessage(line: ParsedLogLine): boolean {
  return RECOVERED_RE.test(line.message) || line.message.includes('连通性已恢复')
}

function isFaultLine(line: ParsedLogLine): boolean {
  if (line.level === 'WARN' || line.level === 'ERROR') return true
  if (line.state && !isOnlineState(line)) return true
  return /(异常|故障|断线|断开|失败|超时|暂停|重连|认证)/.test(line.message)
}

function withinWindow(a: ParsedLogLine, b: ParsedLogLine, maxMs: number): boolean {
  if (a.timestampMs == null || b.timestampMs == null) return false
  const delta = b.timestampMs - a.timestampMs
  return delta >= 0 && delta <= maxMs
}

function extractDuration(lines: ParsedLogLine[]): number | null {
  for (let i = lines.length - 1; i >= 0; i--) {
    const match = RECOVERED_RE.exec(lines[i].message)
    if (match?.[1]) {
      const value = Number.parseFloat(match[1])
      if (Number.isFinite(value)) return value
    }
  }
  return null
}

function summarizeGroup(lines: ParsedLogLine[], groupIndex: number): ActivityEvent {
  const first = lines[0]
  const last = lines[lines.length - 1]
  const joined = lines.map(line => line.message).join(' ')
  const durationSeconds = extractDuration(lines)
  const recovered = lines.some(isRecoveryMessage) || (lines.length > 1 && isOnlineState(last))
  const hasError = lines.some(line => line.level === 'ERROR')
  const hasWarn = lines.some(line => line.level === 'WARN')
  const mentionsHttp = /HTTP\/TLS/i.test(joined)
  const mentionsDns = /DNS\s*(?:解析(?:故障|异常|失败)|与外网)/.test(joined) || lines.some(line => line.state === 'DNS 解析异常')
  const mentionsPortal = /(门户|认证|Dr\.COM)/i.test(joined)
  const mentionsWifi = /(Wi-Fi.*断开|重连|拉回|假死)/.test(joined)
  const mentionsPaused = /暂停/.test(joined)
  const wifiConnected = lines.some(line => line.wifi === '已连接')

  let tone: LogTone = 'neutral'
  let title = '运行状态记录'
  let summary = last.detail ?? last.message

  if (recovered) {
    tone = 'good'
    if (mentionsHttp) {
      title = '网络短暂波动后已恢复'
      summary = 'HTTP/TLS 响应短暂异常，期间未触发主动断线，已自动恢复在线。'
    } else if (mentionsDns) {
      title = 'DNS 波动后已自动恢复'
      summary = '域名解析短暂异常，IP 链路保持畅通并已自行恢复在线。'
    } else if (mentionsPortal) {
      title = '门户认证后已恢复在线'
      summary = '后台已完成校园网认证并确认外网恢复连通。'
    } else if (mentionsWifi) {
      title = 'Wi-Fi 重连后已恢复在线'
      summary = '后台重新建立校园 Wi-Fi 连接并确认外网可达。'
    } else {
      title = '校园网已恢复在线'
      summary = '后台已确认当前校园网与外网连通正常。'
    }
  } else if (hasError) {
    tone = 'error'
    title = mentionsPaused ? '守护已安全暂停' : '运行异常'
    summary = lines.find(line => line.level === 'ERROR')?.message ?? last.message
  } else if (mentionsPaused) {
    tone = 'warning'
    title = '认证已安全暂停'
    summary = last.detail ?? last.message
  } else if (mentionsDns) {
    tone = 'warning'
    title = '检测到 DNS 解析异常'
    summary = '无域名 IP 链路仍可达，未计入断网判定，保留主动断线额度。'
  } else if (mentionsHttp) {
    tone = 'warning'
    title = '检测到 HTTP/TLS 响应异常'
    summary = 'DNS 解析正常，暂不视为物理链路假死，保留主动断线额度。'
  } else if (mentionsPortal) {
    tone = 'accent'
    title = '正在处理门户认证'
    summary = last.detail ?? last.message
  } else if (isOnlineState(last)) {
    tone = 'good'
    title = '校园网在线'
    summary = last.detail || '目标校园 Wi-Fi 与外网连通正常。'
  } else if (hasWarn) {
    tone = 'warning'
    title = '网络状态提醒'
    summary = last.detail ?? last.message
  } else {
    tone = 'neutral'
    title = last.state ? `状态更新：${last.state}` : compactTitle(last.message)
    summary = last.detail ?? (last.state ? last.message : '')
  }

  const tags: string[] = []
  if (durationSeconds != null) tags.push(`耗时 ${durationSeconds.toFixed(2)} 秒`)
  if (wifiConnected) tags.push('Wi-Fi 保持连接')
  if (mentionsDns) tags.push('DNS')
  else if (mentionsHttp) tags.push('HTTP/TLS')
  else if (mentionsPortal) tags.push('门户')

  return {
    id: `${last.date}-${last.time}-${first.index}-${groupIndex}`,
    tone,
    title,
    summary,
    date: last.date || first.date,
    time: last.time || first.time,
    durationSeconds,
    tags,
    lines,
    hasIssue: !recovered && (hasError || hasWarn || tone === 'warning'),
  }
}

function compactTitle(message: string): string {
  const clean = message.replace(/[。！]$/, '')
  return clean.length > 26 ? `${clean.slice(0, 26)}…` : clean
}

export function buildActivityEvents(rawLines: string[]): {
  parsed: ParsedLogLine[]
  events: ActivityEvent[]
  recoveredCount: number
  issueCount: number
} {
  const parsed = rawLines
    .map((line, index) => parseLogLine(line, index))
    .filter(line => line.message.length > 0)

  const groups: ParsedLogLine[][] = []
  let current: ParsedLogLine[] | null = null
  let currentRecoveredAt: ParsedLogLine | null = null

  for (const line of parsed) {
    if (!current) {
      current = [line]
      currentRecoveredAt = isRecoveryMessage(line) ? line : null
      continue
    }

    const prev = current[current.length - 1]
    const groupHasFault = current.some(isFaultLine)

    // After a recovery line, only absorb its immediate trailing "状态=校园网在线" confirmation (<= 3s)
    // or another recovery line at the same moment (e.g. "DNS 与外网连通性已恢复" + "校园网已恢复在线").
    if (currentRecoveredAt) {
      if ((isOnlineState(line) || isRecoveryMessage(line)) && withinWindow(currentRecoveredAt, line, 3_000)) {
        current.push(line)
        if (isRecoveryMessage(line)) currentRecoveredAt = line
        continue
      }
      groups.push(current)
      current = [line]
      currentRecoveredAt = isRecoveryMessage(line) ? line : null
      continue
    }

    // Group fault progression -> recovery within 90 seconds.
    if (groupHasFault && withinWindow(prev, line, 90_000)) {
      if (isRecoveryMessage(line)) {
        current.push(line)
        currentRecoveredAt = line
        continue
      }
      // Same-second or closely paired fault diagnostics (e.g. WARN DNS + INFO 状态=DNS)
      if (isFaultLine(line) && withinWindow(prev, line, 4_000)) {
        current.push(line)
        continue
      }
      if (isOnlineState(line) && withinWindow(prev, line, 15_000)) {
        current.push(line)
        currentRecoveredAt = line
        continue
      }
    }

    groups.push(current)
    current = [line]
    currentRecoveredAt = isRecoveryMessage(line) ? line : null
  }
  if (current) groups.push(current)

  const events = groups.map((lines, index) => summarizeGroup(lines, index)).reverse()
  const recoveredCount = events.filter(event => event.tone === 'good' && event.durationSeconds != null).length
  const issueCount = events.filter(event => event.hasIssue).length

  return { parsed, events, recoveredCount, issueCount }
}
