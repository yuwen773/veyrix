import { useEffect, useId, useState, type FormEvent } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { ArrowLeft, ArrowDown, ArrowUp } from 'lucide-react'
import { Button, Choice, Surface } from './ui/primitives'
import './traffic-monitor.css'

type Kind = 'physical_total' | 'application' | 'interface'
type Direction = 'total' | 'upload' | 'download'
type Target = { kind: Kind; target: string }
type TrafficTotal = { target: string; upload: number; download: number; physical: boolean }
type Hour = {
  start: number
  end: number
  app_minutes: number
  interface_minutes: number
  physical_upload: number
  physical_download: number
}
type Detail = { app_minutes: number; interface_minutes: number; applications: TrafficTotal[]; interfaces: TrafficTotal[] }
type Rule = Target & { id: number; direction: Direction; threshold_mib: number; latched: boolean }
type Alert = Target & { rule_id: number; direction: Direction; minute: number; bytes: number }
type Summary = { enabled: boolean; clock: number; hours: Hour[]; targets: Target[]; rules: Rule[]; alerts: Alert[] }
type SampleMode = 'spike' | 'idle' | 'gap'
type Mutation =
  | { type: 'sample'; mode: SampleMode }
  | (Target & { type: 'add_rule'; direction: Direction; threshold_mib: number })
  | { type: 'delete_rule'; id: number }
  | { type: 'clear' }

const dateTime = new Intl.DateTimeFormat('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' })
const time = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' })
const date = new Intl.DateTimeFormat('zh-CN', { month: 'numeric', day: 'numeric' })
const number = new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 1 })
const directionText: Record<Direction, string> = { total: '上传和下载合计', upload: '上传', download: '下载' }
const directionItems = Object.entries(directionText).map(([value, label]) => ({ value, label }))
const sampleItems = [
  { value: 'spike', label: '上传突增' },
  { value: 'idle', label: '零流量' },
  { value: 'gap', label: '采集缺口' },
]
const physicalTotal: Target = { kind: 'physical_total', target: '' }
const targetKey = ({ kind, target }: Target) => `${kind}:${target}`
const targetName = ({ kind, target }: Target) => kind === 'physical_total' ? '整机总流量' : target
const localDay = (hour: Hour) => date.format(hour.start * 60_000)

function bytes(amount: number): string {
  if (amount < 1024) return `${number.format(amount)} B`
  if (amount < 1024 ** 2) return `${number.format(amount / 1024)} KiB`
  if (amount < 1024 ** 3) return `${number.format(amount / 1024 ** 2)} MiB`
  return `${number.format(amount / 1024 ** 3)} GiB`
}

function displayCoverage(covered: number, expected: number) {
  if (!covered) return '缺少数据'
  if (covered === expected) return `${covered} 分钟均有记录`
  return `${covered}/${expected} 分钟有记录 · 其余缺少数据`
}

function startOfRange(days: 1 | 7, referenceMs: number) {
  const local = new Date(referenceMs)
  return Math.floor(new Date(local.getFullYear(), local.getMonth(), local.getDate() - days + 1).getTime() / 60_000)
}

function preferredHour(hours: Hour[]) {
  const covered = hours.filter(hour => hour.app_minutes || hour.interface_minutes)
  return covered.reduce<Hour | undefined>((best, hour) =>
    !best || hour.physical_upload + hour.physical_download >= best.physical_upload + best.physical_download
      ? hour : best, undefined) ?? hours.at(-1)
}

async function readRange(days: 1 | 7, preferred?: number) {
  const from = startOfRange(days, Date.now())
  let summary = await invoke<Summary>('traffic_summary', { start: from })
  const simulatedFrom = startOfRange(days, summary.clock * 60_000)
  if (simulatedFrom !== from) summary = await invoke<Summary>('traffic_summary', { start: simulatedFrom })
  const selected = summary.hours.find(hour => hour.start === preferred) ?? preferredHour(summary.hours)
  const detail = selected ? await invoke<Detail>('traffic_hour', { start: selected.start, end: selected.end }) : null
  return { summary, selected, detail }
}

function errorText(error: unknown) {
  if (error === 'unavailable') return '请在插件市场确认流量监控的安装或启用状态。'
  if (error === 'service_conflict') return '另一项插件操作正在进行，请稍后重试。'
  return '暂时无法访问流量记录，请刷新重试。'
}

export default function TrafficMonitor({ back }: { back: () => void }) {
  const [days, setDays] = useState<1 | 7>(1)
  const [view, setView] = useState<Awaited<ReturnType<typeof readRange>> | null>(null)
  const [busy, setBusy] = useState(true)
  const [status, setStatus] = useState('')
  const [error, setError] = useState('')
  const [target, setTarget] = useState(targetKey(physicalTotal))
  const [direction, setDirection] = useState<Direction>('total')
  const [threshold, setThreshold] = useState('100')
  const [mode, setMode] = useState<SampleMode>('spike')
  const [confirmClear, setConfirmClear] = useState(false)
  const targetId = useId()
  const directionId = useId()
  const sampleId = useId()

  useEffect(() => {
    let active = true
    void readRange(1).then(next => { if (active) setView(next) })
      .catch(reason => { if (active) setError(errorText(reason)) })
      .finally(() => { if (active) setBusy(false) })
    return () => { active = false }
  }, [])

  async function run(operation: () => Promise<void>) {
    setBusy(true)
    setError('')
    setStatus('')
    try {
      await operation()
    } catch (reason) {
      setError(errorText(reason))
    } finally {
      setBusy(false)
    }
  }

  function changeRange(next: 1 | 7) {
    void run(async () => {
      setView(await readRange(next, next === days ? view?.selected?.start : undefined))
      setDays(next)
    })
  }

  function apply(mutation: Mutation, notice: string) {
    void run(async () => {
      await invoke('traffic_change', { mutation })
      setView(await readRange(days, view?.selected?.start))
      setConfirmClear(false)
      setStatus(notice)
    })
  }

  function select(hour: Hour) {
    if (!view) return
    void run(async () => {
      const detail = await invoke<Detail>('traffic_hour', { start: hour.start, end: hour.end })
      setView({ summary: view.summary, selected: hour, detail })
    })
  }

  function addRule(event: FormEvent) {
    event.preventDefault()
    const chosen = ruleTargets.find(entry => targetKey(entry) === target)
    const threshold_mib = Number(threshold)
    if (!chosen || !Number.isInteger(threshold_mib) || threshold_mib < 1 || threshold_mib > 4294967295) {
      setError('请输入正整数 MiB 阈值。')
      return
    }
    apply({ type: 'add_rule', ...chosen, direction: chosen.kind === 'physical_total' ? 'total' : direction,
      threshold_mib }, '提醒规则已保存。')
  }

  const hour = view?.selected
  const summary = view?.summary
  const detail = view?.detail
  const ruleTargets = [physicalTotal, ...(summary?.targets ?? [])]
  const ruleTargetItems = ruleTargets.map(entry => ({
    value: targetKey(entry),
    label: entry.kind === 'physical_total' ? targetName(entry)
      : `${entry.kind === 'application' ? '应用' : '网卡'} · ${entry.target}`,
  }))
  const scopeIsTotal = target === targetKey(physicalTotal)
  const hours = [...(summary?.hours ?? [])].reverse()
  const activeDay = hour ? localDay(hour) : undefined
  const availableDays = [...new Set(hours.map(localDay))]
  const visibleHours = days === 1 ? hours : hours.filter(entry => localDay(entry) === activeDay)
  const physicalUpload = summary?.hours.reduce((total, entry) => total + entry.physical_upload, 0) ?? 0
  const physicalDownload = summary?.hours.reduce((total, entry) => total + entry.physical_download, 0) ?? 0
  const hasInterfaceData = summary?.hours.some(entry => entry.interface_minutes > 0)
  const physicalPeak = Math.max(1, ...(summary?.hours.map(entry => entry.physical_upload + entry.physical_download) ?? []))

  return (
    <div className="traffic-monitor" aria-busy={busy}>
      <div className="traffic-toolbar">
        <Button size="sm" icon={<ArrowLeft size={14} />} onClick={back}>返回已安装</Button>
        <div className="traffic-toolbar-actions">
          <Button size="sm" disabled={busy} aria-pressed={days === 1} onClick={() => changeRange(1)}>今天</Button>
          <Button size="sm" disabled={busy} aria-pressed={days === 7} onClick={() => changeRange(7)}>近 7 天</Button>
          <Button size="sm" disabled={busy} onClick={() => changeRange(days)}>刷新</Button>
        </div>
      </div>
      {error && <div className="notice notice-warning" role="alert">{error}</div>}
      {status && <div className="notice notice-good" role="status">{status}</div>}

      <Surface className="content-card traffic-card" variant="clear">
        <header className="traffic-card-heading">
          <h2>物理网卡用量</h2>
          <span>模拟采集{summary && (summary.enabled ? ' · 已启用' : ' · 已暂停')}</span>
        </header>
        <div className="traffic-totals">
          <div><ArrowUp size={17} aria-hidden="true" /><span>上传</span><strong>{hasInterfaceData ? bytes(physicalUpload) : '—'}</strong></div>
          <div><ArrowDown size={17} aria-hidden="true" /><span>下载</span><strong>{hasInterfaceData ? bytes(physicalDownload) : '—'}</strong></div>
        </div>
        {days === 7 && availableDays.length > 0 && (
          <div className="traffic-days" role="group" aria-label="按日期查看小时流量">
            {availableDays.map(day => <Button key={day} size="sm" disabled={busy} aria-pressed={day === activeDay}
              onClick={() => {
                const selected = preferredHour(summary?.hours.filter(entry => localDay(entry) === day) ?? [])
                if (selected) select(selected)
              }}>{day}</Button>)}
          </div>
        )}
        {visibleHours.length > 0 && (
          <div className="traffic-timeline" role="group" aria-label="小时流量">
            {visibleHours.map(entry => {
              const covered = entry.interface_minutes || entry.app_minutes
              const amount = entry.physical_upload + entry.physical_download
              return <button key={entry.start} type="button" aria-pressed={hour?.start === entry.start}
                disabled={busy} onClick={() => select(entry)}>
                <span>{time.format(entry.start * 60_000)}</span>
                <strong>{entry.interface_minutes ? bytes(amount) : covered ? '网卡缺少数据' : '缺少数据'}</strong>
                <span className="traffic-bar" aria-hidden="true">
                  <i style={{ width: `${amount / physicalPeak * 100}%` }} />
                </span>
              </button>
            })}
          </div>
        )}
      </Surface>

      {hour && detail && <section className="traffic-hour" aria-labelledby="traffic-hour-heading">
        <header>
          <h2 id="traffic-hour-heading">{dateTime.format(hour.start * 60_000)} – {time.format(hour.end * 60_000)}</h2>
          <p>代理或 TUN 可能让同一批字节同时计入应用与代理进程。物理网卡用量按网卡计数。</p>
        </header>
        <div className="traffic-columns">
          <Totals title="应用排行（按上传量）" entries={detail.applications} covered={detail.app_minutes} expected={hour.end - hour.start} />
          <Totals title="网卡用量" entries={detail.interfaces} covered={detail.interface_minutes}
            expected={hour.end - hour.start} interfaces />
        </div>
      </section>}

      {summary && <div className="traffic-columns">
        <Surface className="content-card traffic-card" variant="clear">
          <header className="traffic-card-heading"><h2>用量提醒</h2></header>
          <p className="traffic-muted">整机总流量合计物理网卡的上传与下载。最近 60 分钟连续有记录且超过阈值时提醒一次。</p>
          <form className="traffic-form" onSubmit={addRule}>
            <div className="traffic-choice">
              <label htmlFor={targetId}>统计对象</label>
              <Choice id={targetId} readOnly size="sm" value={target} disabled={busy}
                items={ruleTargetItems} onValueChange={value => { if (value) setTarget(value) }} />
            </div>
            {!scopeIsTotal && <div className="traffic-choice">
              <label htmlFor={directionId}>方向</label>
              <Choice id={directionId} readOnly size="sm" value={direction} disabled={busy} items={directionItems}
                onValueChange={value => { if (value) setDirection(value as Direction) }} />
            </div>}
            <label>阈值（MiB）<input value={threshold} disabled={busy} onChange={event => setThreshold(event.target.value)}
              inputMode="numeric" type="number" min={1} max={4294967295} step={1} required /></label>
            <Button size="sm" type="submit" variant="filled" disabled={busy}>添加规则</Button>
          </form>
          {summary.rules.length > 0 && <ul className="traffic-list" aria-label="提醒规则">
            {summary.rules.map(rule => <li key={rule.id}>
              <span>{targetName(rule)} · {directionText[rule.direction]} &gt; {rule.threshold_mib} MiB
                {rule.latched && <small>本轮已提醒</small>}</span>
              <Button size="sm" disabled={busy} onClick={() => apply({ type: 'delete_rule', id: rule.id }, '规则已删除。')}>删除</Button>
            </li>)}
          </ul>}
          <h3>最近提醒</h3>
          {summary.alerts.length ? <ul className="traffic-list" aria-label="最近提醒">
            {summary.alerts.map(alert => <li key={`${alert.rule_id}:${alert.minute}`}>
              <span>{targetName(alert)} · {directionText[alert.direction]} {bytes(alert.bytes)}</span>
              <time>{dateTime.format(alert.minute * 60_000)}</time>
            </li>)}
          </ul> : <p className="traffic-muted">暂无提醒。</p>}
        </Surface>

        <Surface className="content-card traffic-card" variant="clear">
          <header className="traffic-card-heading"><h2>模拟采集</h2></header>
          <p className="traffic-muted">用样例数据验证提醒、零流量和采集缺口。</p>
          <div className="traffic-form">
            <div className="traffic-choice">
              <label htmlFor={sampleId}>下一分钟</label>
              <Choice id={sampleId} readOnly size="sm" value={mode} disabled={busy || !summary.enabled}
                items={sampleItems} onValueChange={value => { if (value) setMode(value as SampleMode) }} />
            </div>
            <Button size="sm" disabled={busy || !summary.enabled}
              onClick={() => apply({ type: 'sample', mode }, '已推进 1 分钟模拟采集。')}>推进 1 分钟</Button>
          </div>
          <div className="traffic-clear">
            <p className="traffic-muted">记录滚动保留 14 天。清空记录会保留提醒规则。</p>
            {confirmClear ? <div className="traffic-toolbar-actions">
              <Button size="sm" disabled={busy} onClick={() => setConfirmClear(false)}>取消</Button>
              <Button size="sm" disabled={busy} onClick={() => apply({ type: 'clear' }, '记录已清空，提醒规则已保留。')}>确认清空</Button>
            </div> : <Button size="sm" disabled={busy} onClick={() => setConfirmClear(true)}>清空记录</Button>}
          </div>
        </Surface>
      </div>}
    </div>
  )
}

function Totals({ title, entries, covered, expected, interfaces = false }: {
  title: string
  entries: TrafficTotal[]
  covered: number
  expected: number
  interfaces?: boolean
}) {
  return <Surface className="content-card traffic-card" variant="clear">
    <header className="traffic-card-heading"><h3>{title}</h3><span>{displayCoverage(covered, expected)}</span></header>
    {entries.length ? <table className="traffic-table">
      <thead><tr><th scope="col">{interfaces ? '网卡' : '应用'}</th><th scope="col">上传</th><th scope="col">下载</th></tr></thead>
      <tbody>{entries.map(entry => <tr key={entry.target}>
        <th scope="row">{entry.target}{interfaces && <small>{entry.physical ? '物理' : '虚拟'}</small>}</th>
        <td>{bytes(entry.upload)}</td><td>{bytes(entry.download)}</td>
      </tr>)}</tbody>
    </table> : <p className="traffic-muted">{covered ? '该时段未记录到流量。' : '该时段缺少数据。'}</p>}
  </Surface>
}
