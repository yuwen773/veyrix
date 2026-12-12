import { useEffect, useId, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { Puzzle, RefreshCw } from 'lucide-react'
import { Button, Choice, Surface } from './ui/primitives'
import './plugin-market.css'

const scenarios = {
  traffic: '流量监控验收目录',
  traffic_update: '流量监控更新 · 0.2.0',
  traffic_health_failed: '流量监控新版健康检查超时',
  traffic_download_failed: '流量监控下载失败',
  traffic_bad_package: '流量监控包校验失败',
  traffic_cancelled: '流量监控取消管理员授权',
  host_rollback: '宿主回退至 0.3.0',
  host_upgrade: '宿主升级至 0.5.0',
  empty: '空目录',
  base: '初始目录 · 0.2.0',
  update: '提供更新 · 0.3.0',
  offline: '断网',
  expired: '断网且缓存过期',
  bad_signature: '目录签名失败',
  download_failed: '下载失败',
  bad_package: '包校验失败',
  cancelled: '取消管理员授权',
  health_failed: '新版健康检查超时',
  incompatible: '新版协议不兼容',
  delisted: '普通下架',
  disabled: '紧急停用',
} as const
type Scenario = keyof typeof scenarios
const scenarioItems = Object.entries(scenarios).map(([value, label]) => ({ value, label }))

const failures = {
  offline: '连接后刷新目录，即可安装或更新。',
  catalog_expired: '目录缓存已过期。连接后刷新目录，即可安装或更新。',
  catalog_signature: '目录签名或格式校验失败。',
  catalog_replay: '目录早于已验证版本，或序号与已验证内容冲突。',
  catalog_invalid: '目录内容或签发时间无效。',
  download_failed: '下载失败，可以重试。',
  invalid_package: '插件包完整性校验失败，可以重试。',
  incompatible: '插件与当前 Veyrix 版本或通信协议不兼容。',
  incompatible_data: '插件版本无法读取本机保留的数据。',
  authorization_cancelled: '已取消管理员授权，可以重试。',
  health_timeout: '新版健康检查超时，原有安装状态和数据已保留。',
  service_conflict: '另一个市场操作正在进行，请稍后重试。',
  blocked: '此版本已被紧急停用。',
  storage: '无法读写本机插件数据。',
  unavailable: '此版本或操作当前不可用。',
  internal: '暂时无法访问本机插件市场。',
  interrupted: '插件操作已中断。',
} as const
type Failure = keyof typeof failures

const phases = {
  downloading: '正在下载',
  staged: '正在校验',
  verified: '校验完成',
  stopped: '已暂停旧版',
  backed_up: '已准备数据副本',
  switched: '正在检查新版',
  healthy: '健康检查通过',
  committed: '已完成',
} as const
type Phase = keyof typeof phases
const phaseOrder = Object.keys(phases)

const permissionLabels = {
  background_service: '后台服务 · 需管理员授权',
  system_traffic: '系统流量采集',
} as const

const freshnessLabels = {
  online: '目录已验证',
  offline: '显示本机缓存',
  expired: '缓存已过期',
  unavailable: '目录暂不可用',
} as const

type Offer = {
  id: string
  name: string
  description: string
  version: string
  min_host: string
  max_host_exclusive: string
  permissions: (keyof typeof permissionLabels)[]
  compatible: boolean
  action: 'install' | 'update' | null
}

type Installed = {
  id: string
  version: string
  enabled: boolean
  blocked: boolean
  host_stopped: boolean
  compat: { min_host: string; max_host_exclusive: string } | null
  sample_bytes: number
  notified: boolean
  host_state: 'compatible' | 'host_too_old' | 'host_unsupported' | 'unverified'
}

type Snapshot = {
  host: string
  freshness: keyof typeof freshnessLabels
  checked_at: number | null
  warning: Failure | null
  recovered: boolean
  offers: Offer[]
  installed: Installed[]
}

type Action =
  | { type: 'install' | 'update'; id: string; version: string }
  | { type: 'set_enabled'; id: string; enabled: boolean }
  | { type: 'uninstall'; id: string; delete_data: boolean }

const scenarioKey = 'veyrix-market-lab-scenario'
const dateFormat = new Intl.DateTimeFormat('zh-CN', {
  dateStyle: 'short',
  timeStyle: 'short',
})

function initialScenario(): Scenario {
  const remembered = localStorage.getItem(scenarioKey)
  if (remembered && Object.hasOwn(scenarios, remembered)) return remembered as Scenario
  return import.meta.env.MODE === 'traffic-lab' ? 'traffic' : 'base'
}

function errorText(error: unknown) {
  return typeof error === 'string' && Object.hasOwn(failures, error)
    ? failures[error as Failure]
    : '无法连接桌面市场后端，请在内部验收版中重试。'
}

function hostHint(item: Installed, host: string) {
  if (item.host_state === 'unverified' || !item.compat) return '兼容范围未记录，重新安装后恢复运行。'
  if (item.host_state === 'host_too_old') {
    return `当前 Veyrix ${host}，此插件需要 ${item.compat.min_host} 或更高版本。升级 Veyrix 后恢复运行。`
  }
  return `当前 Veyrix ${host}，此插件仅支持 ${item.compat.min_host} 至 ${item.compat.max_host_exclusive} 之前。等待插件更新。`
}

export default function PluginMarket({ view, openMarket, openInstalled, openTraffic }: {
  view: 'market' | 'installed'
  openMarket: () => void
  openInstalled: () => void
  openTraffic: () => void
}) {
  const [scenario, setScenario] = useState<Scenario>(initialScenario)
  const scenarioId = useId()
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null)
  const [refreshes, setRefreshes] = useState(0)
  const [loading, setLoading] = useState(true)
  const [action, setAction] = useState<Action | null>(null)
  const [phase, setPhase] = useState<Phase | null>(null)
  const [notice, setNotice] = useState('')
  const [error, setError] = useState('')
  const [uninstallId, setUninstallId] = useState<string | null>(null)
  const [deleteData, setDeleteData] = useState(false)
  const busy = loading || action !== null
  const discovery = view === 'market'

  useEffect(() => {
    let alive = true
    const command = discovery || refreshes > 0 ? 'market_catalog' : 'market_installed'
    void invoke<Snapshot>(command, { scenario }).then(result => {
      if (alive) setSnapshot(result)
    }).catch(reason => {
      if (alive) {
        setError(errorText(reason))
        setSnapshot(current => current?.freshness === 'online'
          ? { ...current, freshness: 'offline' }
          : current)
      }
    }).finally(() => {
      if (alive) setLoading(false)
    })
    return () => { alive = false }
  }, [discovery, scenario, refreshes])

  useEffect(() => {
    const subscription = listen<Phase>('market-progress', event => setPhase(event.payload))
    void subscription.catch(() => undefined)
    return () => { void subscription.then(unlisten => unlisten()).catch(() => undefined) }
  }, [])

  async function apply(request: Action) {
    setAction(request)
    setError('')
    setNotice('')
    setPhase(null)
    try {
      const next = await invoke<Snapshot>('market_apply', { scenario, action: request })
      setSnapshot(next)
      setUninstallId(null)
      setNotice({
        install: '插件已安装。',
        update: '插件已更新。',
        set_enabled: request.type === 'set_enabled' && request.enabled ? '插件已启用。' : '插件已暂停。',
        uninstall: '插件已卸载。',
      }[request.type])
    } catch (reason) {
      setError(errorText(reason))
    } finally {
      setAction(null)
      setPhase(null)
    }
  }

  const warning = snapshot?.warning ? failures[snapshot.warning] : ''
  const state = snapshot ? freshnessLabels[snapshot.freshness] : '正在读取目录'
  function beginRefresh() {
    setLoading(true)
    setError('')
    setNotice('')
    setUninstallId(null)
  }

  return (
    <div className="market-layout" aria-busy={busy}>
      <Surface className="content-card market-toolbar" variant="clear">
        {(discovery || refreshes > 0 || snapshot?.checked_at != null) && <div className="market-status">
          <strong>{state}</strong>
          {snapshot && <span>Veyrix {snapshot.host}</span>}
          {snapshot?.checked_at != null && <span>上次验证 {dateFormat.format(snapshot.checked_at * 1000)}</span>}
          {warning && <span>{warning}</span>}
        </div>}
        {discovery && <div className="market-scenario">
          <label htmlFor={scenarioId}>内部验收场景</label>
          <Choice id={scenarioId} readOnly size="sm" value={scenario} disabled={busy}
            items={scenarioItems} onValueChange={value => {
              if (!value || value === scenario) return
              beginRefresh()
              localStorage.setItem(scenarioKey, value)
              setScenario(value as Scenario)
            }} />
        </div>}
        <Button size="sm" icon={<RefreshCw size={14} />} disabled={busy} onClick={() => {
          beginRefresh()
          setRefreshes(key => key + 1)
        }}>{discovery ? '刷新' : '检查更新'}</Button>
      </Surface>

      {error && <div className="notice notice-warning" role="alert">{error}</div>}
      {notice && <div className="notice notice-good" role="status">{notice}</div>}
      {snapshot?.recovered && <div className="notice notice-info" role="status">已恢复中断前的插件状态。</div>}
      {action && phase && (
        <div className="market-progress" role="status">
          <span>{phases[phase]}</span>
          <progress aria-label="插件操作进度" value={phaseOrder.indexOf(phase) + 1} max={phaseOrder.length} />
        </div>
      )}

      {discovery ? <section className="market-section" aria-label="官方目录">
        {snapshot?.offers.map(offer => (
          <Surface className="content-card market-plugin" variant="clear" key={offer.id}>
            <div className="hero-symbol" aria-hidden="true"><Puzzle size={20} /></div>
            <div className="market-plugin-copy">
              <h3>{offer.name}<small>v{offer.version}</small></h3>
              <p>{offer.description}</p>
              <p className="market-meta">Veyrix {offer.min_host} 至 {offer.max_host_exclusive} 之前</p>
              {offer.permissions.length > 0 && <p className="market-meta">
                {offer.permissions.map(permission => permissionLabels[permission]).join(' · ')}
              </p>}
              {!offer.compatible && <p className="market-meta">当前宿主或协议不兼容</p>}
            </div>
            {offer.action === 'install' ? <Button variant="filled" size="sm"
              disabled={busy || snapshot.freshness !== 'online' || !offer.compatible}
              onClick={() => { void apply({ type: 'install', id: offer.id, version: offer.version }) }}
            >安装</Button> : <Button size="sm" disabled={busy} onClick={openInstalled}>已安装</Button>}
          </Surface>
        ))}
        {!loading && snapshot?.offers.length === 0 && (
          <Surface className="content-card market-empty" variant="clear">
            {snapshot.freshness === 'unavailable' ? '连接后刷新，以取得官方目录。' : '暂无可安装的官方插件。'}
          </Surface>
        )}
      </section> : <section className="market-section" aria-label="本机插件">
        {snapshot?.installed.map(item => {
          const isTraffic = item.id === 'traffic-monitor'
          const offer = snapshot.offers.find(offer => offer.id === item.id)
          const update = offer?.action === 'update' ? offer : null
          const canUpdate = snapshot.freshness === 'online'
          const name = offer?.name
            ?? (isTraffic ? '流量监控' : item.id === 'fixture-worker' ? '插件生命周期测试' : item.id)
          const stopped = item.host_state !== 'compatible'
          return (
            <Surface className="content-card market-plugin market-local" variant="clear" key={item.id}>
              <div className="market-plugin-copy">
                <h3>{name}<small>v{item.version}</small></h3>
                <p>{item.blocked ? '已紧急停用'
                  : stopped ? '与当前 Veyrix 版本不兼容 · 已停止启动，数据已保留'
                  : item.enabled ? '已启用' : '已暂停'}</p>
                {stopped && !item.blocked && <p className="market-meta">{hostHint(item, snapshot.host)}</p>}
                {!isTraffic && <p className="market-meta">模拟记录 {item.sample_bytes / (1024 * 1024)} MiB
                  {item.notified ? ' · 1 条模拟提醒' : ''}
                </p>}
              </div>
              <div className="market-actions">
                {isTraffic && <Button size="sm" variant="filled" disabled={busy || item.blocked || stopped} onClick={openTraffic}>打开</Button>}
                {update && <Button size="sm" disabled={busy || !canUpdate || !update.compatible}
                  onClick={() => { void apply({ type: 'update', id: item.id, version: update.version }) }}
                >更新至 v{update.version}</Button>}
                <Button size="sm" disabled={busy || item.blocked || stopped} onClick={() => {
                  void apply({ type: 'set_enabled', id: item.id, enabled: !item.enabled })
                }}>{item.enabled ? '暂停' : '启用'}</Button>
                <Button size="sm" disabled={busy} onClick={() => {
                  setError('')
                  setNotice('')
                  setDeleteData(false)
                  setUninstallId(item.id)
                }}>卸载</Button>
              </div>
              {uninstallId === item.id && <div className="market-confirm">
                <label>
                  <input type="checkbox" checked={deleteData} disabled={busy} onChange={event => setDeleteData(event.target.checked)} />
                  同时删除记录和规则
                </label>
                <div className="market-actions">
                  <Button size="sm" disabled={busy} onClick={() => setUninstallId(null)}>取消</Button>
                  <Button size="sm" variant="filled" disabled={busy}
                    onClick={() => { void apply({ type: 'uninstall', id: item.id, delete_data: deleteData }) }}
                  >确认卸载</Button>
                </div>
              </div>}
            </Surface>
          )
        })}
        {!loading && snapshot?.installed.length === 0 && (
          <Surface className="content-card market-empty market-actions" variant="clear">
            <span>暂无已安装插件。</span>
            <Button size="sm" onClick={openMarket}>发现插件</Button>
          </Surface>
        )}
      </section>}
    </div>
  )
}
