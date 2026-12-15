import { useEffect, useState } from 'react'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import {
  AlertTriangle,
  Box,
  CheckCircle2,
  CloudDownload,
  Clock,
  FileArchive,
  FolderArchive,
  FolderOpen,
  Gauge,
  LoaderCircle,
  Pause,
  Play,
  RefreshCw,
  ShieldCheck,
  Terminal,
  Upload,
  X,
} from 'lucide-react'
import {
  api,
  type InstalledPlugin,
  type PluginMarketPackage,
  type PluginMarketSnapshot,
  type PluginPermission,
  type PluginSnapshot,
} from './api'
import { Button, Surface } from './ui/primitives'
import './plugin-market.css'

const permissionText: Record<PluginPermission, string> = {
  storage_private: '私有存储',
  notifications: '系统通知',
  network_traffic_observe: '观察网络流量',
  background_run: '后台运行',
  apps_launch_known: '启动已授权应用',
  windows_service: '安装 Windows 服务',
}

const freshnessText: Record<PluginMarketSnapshot['freshness'], string> = {
  online: '在线目录已更新',
  cached: '正在使用可信缓存',
  offline: '网络不可用，显示最近可信目录',
  expired: '目录已过期，仅展示历史信息',
  unavailable: '暂无可用目录',
}

const availabilityText: Record<string, string> = {
  available: '可安装',
  yanked: '已下架',
  plugin_delisted: '已下架',
  plugin_incompatible: '当前宿主不兼容',
  plugin_version_blocked: '此版本已被紧急停用',
  plugin_version_below_minimum: '低于允许的最低版本',
  catalog_expired: '目录已过期',
}

const marketMessages: Array<[string, string]> = [
  ['no trusted plugin catalog signing key', '当前构建未配置官方插件信任公钥，无法检查或安装市场插件。'],
  ['no trusted official plugin signing key', '当前构建未配置官方插件信任公钥，无法安装市场插件。'],
  ['plugin_catalog_cache_empty', '尚未缓存官方插件目录。'],
  ['plugin_market_refresh_busy', '插件市场正在刷新，请稍后重试。'],
  ['plugin_market_operation_busy', '插件市场正在处理其他操作，请稍后重试。'],
  ['plugin_catalog_changed_during_download', '官方插件目录在下载期间已更新，请重试。'],
  ['plugin_package_cache_invalid', '插件包缓存无效，请重试。'],
  ['plugin_catalog_security_floor_corrupt', '插件目录安全基线损坏，已阻止自动修复。'],
  ['plugin catalog download failed', '官方插件目录下载失败，请检查网络后重试。'],
  ['plugin catalog verification failed', '官方插件目录校验失败。'],
  ['plugin catalog cache failed verification', '本机插件目录缓存校验失败，已保留上次有效目录。'],
  ['plugin catalog cache is unavailable', '本机插件目录缓存不可用。'],
  ['plugin catalog could not be repaired', '插件目录缓存修复失败。'],
  ['plugin catalog could not be committed', '插件目录缓存提交失败。'],
  ['plugin catalog policy could not be published', '插件目录策略保存失败。'],
  ['plugin market cache failed', '插件市场缓存失败。'],
  ['plugin package download failed', '插件包下载失败，请检查网络后重试。'],
  ['plugin download directory is unavailable', '插件下载目录不可用。'],
  ['plugin download file is unavailable', '插件下载文件不可用。'],
]

function marketMessage(value: string) {
  const match = marketMessages.find(([prefix]) => value.includes(prefix))
  return match ? match[1] : value
}

function pluginStatus(plugin: InstalledPlugin) {
  if (plugin.enabled) return '已启用'
  return plugin.pausedAtUnixMs == null ? '未启用' : '已暂停'
}

function launchScope(plugin: InstalledPlugin | PluginMarketPackage) {
  if (!plugin.knownApps?.length) return null
  const background = plugin.permissions.includes('background_run')
  return <strong>允许启动 {plugin.knownApps.join('、')}{background && ' · 启用后随登录启动并在后台调度'} · </strong>
}

function formatBytes(bytes: number) {
  return bytes >= 1024 * 1024 ? `${(bytes / 1024 / 1024).toFixed(1)} MB` : `${Math.ceil(bytes / 1024)} KB`
}

function fileBasename(path: string) {
  const parts = path.split(/[\\/]/)
  return parts[parts.length - 1] || path
}

function pluginSymbol(pluginId: string, fallback: 'local' | 'market') {
  if (pluginId === 'official.traffic-monitor') return <Gauge size={20} />
  if (pluginId === 'official.remote-dev-launcher') return <Terminal size={20} />
  return fallback === 'market' ? <CloudDownload size={20} /> : <Box size={20} />
}

function MarketPackageCard({
  item,
  installed,
  busy,
  enable,
  onInstall,
  onOpen,
}: {
  item: PluginMarketPackage
  installed?: InstalledPlugin
  busy: boolean
  enable: boolean
  onInstall: () => void
  onOpen: () => void
}) {
  const current = installed?.version === item.version
  const available = item.availability === 'available'
  return (
    <Surface className="content-card market-plugin market-remote" variant="clear">
      <div className="plugin-mark" data-tone={installed?.enabled ? 'live' : 'market'} aria-hidden="true">
        {pluginSymbol(item.pluginId, 'market')}
      </div>
      <div className="market-plugin-copy">
        <div className="plugin-title">
          <strong>{item.name}</strong>
          <span className="count-badge">{item.version}</span>
          {current && <span className="count-badge">已安装</span>}
          {installed && <span className="count-badge">{pluginStatus(installed)}</span>}
        </div>
        <p className="market-meta">{item.summary}</p>
        <p className="market-meta">
          {item.publisher} · {formatBytes(item.packageBytes)} · 稳定通道
        </p>
        <p className="market-meta">
          {launchScope(item)}
          {item.permissions.length
            ? item.permissions.map(value => permissionText[value]).join(' · ')
            : '未声明额外权限'}
        </p>
        {!available && (
          <p className="market-warning">
            <AlertTriangle size={14} />
            {availabilityText[item.availability] ?? '当前版本不可安装'}
          </p>
        )}
      </div>
      <div className="market-actions">
        {installed && (
          <Button size="sm" disabled={busy} onClick={onOpen}>
            打开
          </Button>
        )}
        <Button
          size="sm"
          variant="filled"
          disabled={busy || current || !available}
          icon={busy ? <LoaderCircle className="spin-icon" size={14} /> : <CloudDownload size={14} />}
          onClick={onInstall}
        >
          {current ? '已安装' : installed ? '更新' : enable ? '安装并启用' : '仅安装'}
        </Button>
      </div>
    </Surface>
  )
}

function PluginCard({
  plugin,
  busy,
  onOpen,
  onEnabled,
  onUninstall,
}: {
  plugin: InstalledPlugin
  busy: boolean
  onOpen: () => void
  onEnabled: (enabled: boolean) => void
  onUninstall: (deleteData: boolean) => void
}) {
  const [confirm, setConfirm] = useState(false)
  const [deleteData, setDeleteData] = useState(false)
  return (
    <Surface className="content-card market-plugin market-local" variant="clear">
      <div className="plugin-mark" data-tone={plugin.enabled ? 'live' : 'idle'} aria-hidden="true">
        {pluginSymbol(plugin.id, 'local')}
      </div>
      <div className="market-plugin-copy">
        <div className="plugin-title">
          <strong>{plugin.name}</strong>
          <span className="count-badge">{plugin.version}</span>
          <span className="count-badge">{pluginStatus(plugin)}</span>
        </div>
        <p className="market-meta">
          {plugin.publisher} · {plugin.id}
        </p>
        <p className="market-meta">
          {launchScope(plugin)}
          {plugin.permissions.length
            ? plugin.permissions.map(value => permissionText[value]).join(' · ')
            : '未声明额外权限'}
        </p>
        {!plugin.hasWorker && <p className="market-meta">此插件只提供页面，没有独立 Worker。</p>}
        {plugin.policyRestriction && (
          <p className="market-warning">
            <AlertTriangle size={14} />
            {availabilityText[plugin.policyRestriction] ?? '该版本已被目录策略停用'}
          </p>
        )}
      </div>
      <div className="market-actions">
        <Button size="sm" variant="filled" disabled={busy || Boolean(plugin.policyRestriction)} onClick={onOpen}>
          打开
        </Button>
        <Button
          size="sm"
          disabled={busy || Boolean(plugin.policyRestriction)}
          icon={plugin.enabled ? <Pause size={14} /> : <Play size={14} />}
          onClick={() => onEnabled(!plugin.enabled)}
        >
          {plugin.enabled ? '暂停' : '启用'}
        </Button>
        <Button size="sm" disabled={busy} onClick={() => setConfirm(true)}>
          卸载
        </Button>
      </div>
      {confirm && (
        <div className="plugin-confirm" role="alertdialog" aria-label={`确认卸载${plugin.name}`}>
          <p>卸载后页面和后台程序会移除。默认保留本机数据，重新安装后可继续使用。</p>
          <label className="plugin-check">
            <input
              type="checkbox"
              checked={deleteData}
              onChange={event => setDeleteData(event.target.checked)}
            />
            同时删除插件数据和配置
          </label>
          <div className="market-actions">
            <Button size="sm" disabled={busy} onClick={() => setConfirm(false)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="filled"
              disabled={busy}
              onClick={() => {
                setConfirm(false)
                onUninstall(deleteData)
              }}
            >
              确认卸载
            </Button>
          </div>
        </div>
      )}
    </Surface>
  )
}

export default function PluginCenter({
  view,
  snapshot,
  setSnapshot,
  loading,
  refresh,
  marketSnapshot,
  marketLoading,
  marketError,
  refreshMarket,
  openPlugin,
}: {
  view: 'market' | 'installed'
  snapshot: PluginSnapshot | null
  setSnapshot: (snapshot: PluginSnapshot) => void
  loading: boolean
  refresh: () => Promise<void>
  marketSnapshot: PluginMarketSnapshot | null
  marketLoading: boolean
  marketError: string
  refreshMarket: (force?: boolean) => Promise<void>
  openPlugin: (pluginId: string) => void
}) {
  const [packagePath, setPackagePath] = useState('')
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [dragActive, setDragActive] = useState(false)
  const [picking, setPicking] = useState(false)
  const [enableAfterInstall, setEnableAfterInstall] = useState(true)
  const [busyId, setBusyId] = useState('')
  const [installing, setInstalling] = useState(false)
  const [installingMarketId, setInstallingMarketId] = useState('')
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')

  useEffect(() => {
    setError('')
    setNotice('')
    setDragActive(false)
  }, [view])

  useEffect(() => {
    if (view !== 'market') return
    let active = true
    let stop: (() => void) | undefined
    void getCurrentWebview()
      .onDragDropEvent(event => {
        if (!active) return
        const payload = event.payload
        if (payload.type === 'enter') {
          setDragActive(true)
          if (payload.paths.some(path => path.toLowerCase().endsWith('.vxp'))) {
            setAdvancedOpen(true)
          }
        } else if (payload.type === 'over') {
          setDragActive(true)
        } else if (payload.type === 'leave') {
          setDragActive(false)
        } else if (payload.type === 'drop') {
          setDragActive(false)
          const match = payload.paths.find(path => path.toLowerCase().endsWith('.vxp'))
          if (match) {
            setAdvancedOpen(true)
            setPackagePath(match)
            setError('')
          } else if (payload.paths.length > 0) {
            setAdvancedOpen(true)
            setError('仅支持导入 .vxp 插件包文件。')
          }
        }
      })
      .then(unlisten => {
        if (active) stop = unlisten
        else unlisten()
      })
      .catch(() => undefined)
    return () => {
      active = false
      stop?.()
    }
  }, [view])

  async function pickPackage() {
    if (picking || installing) return
    setPicking(true)
    setError('')
    try {
      const selected = await api.pickPluginPackage()
      if (selected) {
        if (!selected.toLowerCase().endsWith('.vxp')) {
          setError('仅支持导入 .vxp 插件包文件。')
        } else {
          setPackagePath(selected)
        }
      }
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason))
    } finally {
      setPicking(false)
    }
  }

  async function mutate(id: string, operation: () => Promise<PluginSnapshot>, success: string) {
    if (busyId) return
    setBusyId(id)
    setError('')
    setNotice('')
    try {
      setSnapshot(await operation())
      setNotice(success)
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason))
      await refresh().catch(() => undefined)
    } finally {
      setBusyId('')
    }
  }

  async function install() {
    if (installing || !packagePath.trim()) return
    setInstalling(true)
    setError('')
    setNotice('')
    try {
      setSnapshot(await api.installPlugin(packagePath.trim(), enableAfterInstall))
      setPackagePath('')
      setNotice('插件已安装。请在「已安装」中查看状态和授权范围。')
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason))
      await refresh().catch(() => undefined)
    } finally {
      setInstalling(false)
    }
  }

  async function installFromMarket(item: PluginMarketPackage) {
    if (installingMarketId) return
    setInstallingMarketId(`${item.pluginId}@${item.version}`)
    setError('')
    setNotice('')
    try {
      setSnapshot(await api.installMarketPlugin(item.pluginId, item.version, enableAfterInstall && !item.knownApps?.length))
      setNotice(`${item.name} ${item.version} 已从签名目录安装。`)
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason))
      await refresh().catch(() => undefined)
    } finally {
      setInstallingMarketId('')
    }
  }

  const plugins = snapshot?.plugins ?? []
  const installedById = new Map(plugins.map(plugin => [plugin.id, plugin]))

  if (view === 'market') {
    const hasPackages = Boolean(marketSnapshot?.packages.length)
    const visibleMarketErrors = (marketSnapshot?.errors ?? []).filter(
      value => hasPackages || !value.includes('plugin_catalog_cache_empty'),
    )
    const showTopMarketError =
      Boolean(marketError) &&
      snapshot?.trustConfigured !== false &&
      (hasPackages || !marketError.includes('plugin_catalog_cache_empty'))
    return (
      <div className="market-layout" aria-busy={loading || marketLoading || installing || Boolean(installingMarketId)}>
        <Surface className="content-card market-toolbar" variant="clear">
          <div className="market-toolbar-copy">
            <h2>官方插件市场</h2>
            <div className="market-toolbar-meta">
              <span><Clock size={13} aria-hidden="true" /> {marketSnapshot ? freshnessText[marketSnapshot.freshness] : '正在读取签名目录'}</span>
              {marketSnapshot && (
                <>
                  <span>通道 {marketSnapshot.channel}</span>
                  <span>目录序号 {marketSnapshot.sequence || '—'}</span>
                  {marketSnapshot.expiresAtUnixMs > 0 && (
                    <span>有效期至 {new Date(marketSnapshot.expiresAtUnixMs).toLocaleString('zh-CN')}</span>
                  )}
                </>
              )}
            </div>
          </div>
          <Button
            size="sm"
            icon={marketLoading ? <LoaderCircle className="spin-icon" size={14} /> : <RefreshCw size={14} />}
            disabled={marketLoading || snapshot?.trustConfigured === false}
            title={snapshot?.trustConfigured === false ? '当前构建未配置官方插件信任公钥' : undefined}
            onClick={() => void refreshMarket(true)}
          >
            检查更新
          </Button>
        </Surface>

        {!snapshot?.trustConfigured && (
          <div className="notice warning" role="alert">
            <AlertTriangle size={15} /> 当前构建没有配置官方插件信任公钥，因此只能查看已安装插件，不能安装新包。
          </div>
        )}
        {showTopMarketError && (
          <div className="notice warning" role="alert">
            {marketMessage(marketError)}
          </div>
        )}
        {visibleMarketErrors.map(value => (
          <div className="notice warning" role="alert" key={value}>
            {marketMessage(value)}
          </div>
        ))}
        {snapshot?.errors.map(value => (
          <div className="notice warning" role="alert" key={value}>
            {value}
          </div>
        ))}
        {error && (
          <div className="notice warning" role="alert">
            {error}
          </div>
        )}
        {notice && (
          <div className="notice good" role="status">
            <CheckCircle2 size={15} /> {notice}
          </div>
        )}

        <section className="market-section" aria-label="可安装的官方插件">
          <div className="market-section-head">
            <h2>官方插件</h2>
            <label className="plugin-check">
              <input
                type="checkbox"
                checked={enableAfterInstall}
                onChange={event => setEnableAfterInstall(event.target.checked)}
              />
              安装后自动启用（启动应用类插件需单独启用）
            </label>
          </div>
          {marketLoading && !marketSnapshot ? (
            <Surface className="content-card market-empty" variant="clear">
              <LoaderCircle className="spin-icon" size={18} /> 正在读取签名目录…
            </Surface>
          ) : marketSnapshot?.packages.length ? (
            marketSnapshot.packages.map(item => {
              const key = `${item.pluginId}@${item.version}`
              const installed = installedById.get(item.pluginId)
              return (
                <MarketPackageCard
                  key={key}
                  item={item}
                  installed={installed}
                  busy={installingMarketId === key}
                  enable={enableAfterInstall && !item.knownApps?.length}
                  onInstall={() => void installFromMarket(item)}
                  onOpen={() => installed && openPlugin(installed.id)}
                />
              )
            })
          ) : (
            <Surface className="content-card market-empty" variant="clear">
              {snapshot?.trustConfigured === false
                ? '当前构建未配置官方插件信任公钥，无法拉取远端目录。'
                : '尚未获取官方插件目录。点击右上角「检查更新」拉取签名目录，或展开下方高级发行验证导入本地包。'}
            </Surface>
          )}
        </section>

        <details
          className="market-advanced"
          open={advancedOpen}
          onToggle={event => setAdvancedOpen(event.currentTarget.open)}
        >
          <summary><FolderArchive size={16} /> 高级发行验证</summary>
          <Surface className="content-card market-local-install" variant="clear">
            <header className="market-card-head">
              <div>
                <h2>从本地 .vxp 安装</h2>
                <p className="market-meta">用于官方发行流水线验收，不代替正常市场安装。</p>
              </div>
              <span className="market-head-badge" aria-hidden="true">
                <ShieldCheck size={18} />
              </span>
            </header>

            {packagePath ? (
              <div className={`vxp-dropzone is-selected${dragActive ? ' is-dragging' : ''}`}>
                <div className="vxp-selected-file">
                  <span className="vxp-file-icon" aria-hidden="true">
                    <FileArchive size={20} />
                  </span>
                  <div className="vxp-file-meta">
                    <strong title={packagePath}>{fileBasename(packagePath)}</strong>
                    <span title={packagePath}>{packagePath}</span>
                  </div>
                  <div className="vxp-file-actions">
                    <Button
                      size="sm"
                      disabled={picking || installing}
                      icon={<FolderOpen size={14} />}
                      onClick={() => void pickPackage()}
                    >
                      更换
                    </Button>
                    <Button
                      size="sm"
                      disabled={installing}
                      icon={<X size={14} />}
                      aria-label="清除已选插件包"
                      onClick={() => setPackagePath('')}
                    >
                      清除
                    </Button>
                  </div>
                </div>
              </div>
            ) : (
              <button
                type="button"
                className={`vxp-dropzone${dragActive ? ' is-dragging' : ''}`}
                disabled={picking || installing}
                onClick={() => void pickPackage()}
              >
                <span className="vxp-drop-icon" aria-hidden="true">
                  {picking ? <LoaderCircle className="spin-icon" size={20} /> : <Upload size={20} />}
                </span>
                <strong>{dragActive ? '松开鼠标以导入 .vxp 插件包' : '拖拽 .vxp 插件包到此处，或点击浏览文件'}</strong>
                <span>将通过官方签名校验，仅接受 .vxp 插件包</span>
              </button>
            )}

            <div className="plugin-install-footer">
              <label className="plugin-check">
                <input
                  type="checkbox"
                  checked={enableAfterInstall}
                  onChange={event => setEnableAfterInstall(event.target.checked)}
                />
                安装后启用（启动应用类插件需单独启用）
              </label>
              <Button
                size="sm"
                variant="filled"
                disabled={
                  installing ||
                  !packagePath.trim() ||
                  snapshot?.trustConfigured !== true
                }
                icon={installing ? <LoaderCircle className="spin-icon" size={14} /> : <ShieldCheck size={14} />}
                onClick={() => void install()}
              >
                验证并安装
              </Button>
            </div>
          </Surface>
        </details>

        <section className="market-section" aria-label="已安装插件">
          <h2>本机插件</h2>
          {plugins.length ? (
            plugins.map(plugin => (
              <PluginCard
                key={plugin.id}
                plugin={plugin}
                busy={busyId === plugin.id}
                onOpen={() => openPlugin(plugin.id)}
                onEnabled={enabled =>
                  void mutate(
                    plugin.id,
                    () => api.setPluginEnabled(plugin.id, enabled),
                    enabled ? '插件已启用。' : '插件已暂停，历史仍可打开。',
                  )
                }
                onUninstall={deleteData =>
                  void mutate(
                    plugin.id,
                    () => api.uninstallPlugin(plugin.id, deleteData),
                    deleteData ? '插件和数据已删除。' : '插件已卸载，数据已保留。',
                  )
                }
              />
            ))
          ) : (
            <Surface className="content-card market-empty" variant="clear">
              尚未安装插件。
            </Surface>
          )}
        </section>
      </div>
    )
  }

  return (
    <div className="market-layout" aria-busy={loading || Boolean(busyId)}>
      <Surface className="content-card market-toolbar" variant="clear">
        <div className="market-toolbar-copy">
          <h2>本机插件</h2>
          <p className="market-meta">插件页面会嵌入当前主窗口，随安装出现，随卸载移除。</p>
        </div>
        <Button
          size="sm"
          icon={<RefreshCw size={14} />}
          disabled={loading}
          onClick={() => void refresh()}
        >
          刷新
        </Button>
      </Surface>
      {error && (
        <div className="notice warning" role="alert">
          {error}
        </div>
      )}
      {notice && (
        <div className="notice good" role="status">
          <CheckCircle2 size={15} /> {notice}
        </div>
      )}
      {snapshot?.errors.map(value => (
        <div className="notice warning" role="alert" key={value}>
          {value}
        </div>
      ))}
      <section className="market-section">
        {plugins.length ? (
          plugins.map(plugin => (
            <PluginCard
              key={plugin.id}
              plugin={plugin}
              busy={busyId === plugin.id}
              onOpen={() => openPlugin(plugin.id)}
              onEnabled={enabled =>
                void mutate(
                  plugin.id,
                  () => api.setPluginEnabled(plugin.id, enabled),
                  enabled ? '插件已启用。' : '插件已暂停，历史仍可打开。',
                )
              }
              onUninstall={deleteData =>
                void mutate(
                  plugin.id,
                  () => api.uninstallPlugin(plugin.id, deleteData),
                  deleteData ? '插件和数据已删除。' : '插件已卸载，数据已保留。',
                )
              }
            />
          ))
        ) : (
          <Surface className="content-card market-empty" variant="clear">
            尚未安装插件。前往插件市场安装官方签名包。
          </Surface>
        )}
      </section>
    </div>
  )
}
