import { lazy, Suspense, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { listen } from '@tauri-apps/api/event'
import {
  Activity, AlertTriangle, ArrowLeft, ArrowRight, Check, CheckCircle2, ChevronDown, CircleAlert,
  Compass, Copy, Download, FileText, Info, Minus, PackageCheck, Puzzle, RefreshCw, Settings2,
  Shield, ShieldCheck, Wifi, X,
} from 'lucide-react'
import mark from '../../assets/brand/png/mark/logo-iris-64.png'
import { About, useDesktopUpdate } from './About'
import { api, type LogsReply, type PluginMarketSnapshot, type PluginSnapshot, type ProjectLink } from './api'
import { buildActivityEvents, entriesToLogEntries, type ActivityEvent } from './logs'
import {
  PAGE_ORDER, STATIC_PAGES, isPluginSurfacePage, pageOrder, parsePageParam, pluginPageId, pluginTheme, surfaceBounds,
  type Page, type PluginPage, type StaticPage,
} from './plugin-surface'
import {
  canReconnect, changeText, connectivityLabel, episodeLabels, pauseAdvice, phases, portalStateLabel, portalToneFor, reconnectText, resultText, selectProfile,
  statusState, takePassword, toggleDate,
  type Cursor, type Day, type Episode, type GuardChange, type GuardStatus, type Notice, type PortalDiagnosis,
  type Range, type Step, type WifiProfile,
} from './model'
import { SmoothCollapse, StatusBanner, useActivePill } from './ui/motion'
import {
  Button, Choice, Input, PasswordField, RadioGroup, SegmentedControl, Sidebar,
  SidebarContent, SidebarFooter, SidebarHeader, SidebarMenu, SidebarMenuButton, SidebarMenuItem,
  SidebarMenuSub, SidebarMenuSubButton, SidebarMenuSubItem,
  Spinner, Surface, Switch,
} from './ui/primitives'
import './ui/primitives/styles.css'
import './app.css'

const Trend = lazy(() => import('./Trend'))
const TrayPopover = lazy(() => import('./TrayPopover'))
const PluginCenter = lazy(() => import('./PluginCenter'))
function initialPageFromUrl(): Page {
  return parsePageParam(new URLSearchParams(window.location.search).get('page'))
}

const PAGE_META: Record<StaticPage, { title: string; subtitle: string }> = {
  overview: { title: '守护概览', subtitle: '查看校园网实时状态与最近恢复记录' },
  diagnose: { title: '连接诊断', subtitle: '检查校园 Wi-Fi、直连外网与门户状态，浏览活动日志' },
  market: { title: '发现插件', subtitle: '浏览适用于 Veyrix 的官方插件' },
  installed: { title: '已安装', subtitle: '打开和管理本机插件' },
  settings: { title: '守护设置', subtitle: '管理校园网络目标、恢复策略与桌面外观' },
}

function pageMeta(page: Page) {
  return pluginPageId(page)
    ? { title: '插件', subtitle: '插件页面在当前 Veyrix 窗口内独立运行' }
    : PAGE_META[page as StaticPage]
}

const NAV_ITEMS = [
  ['overview', Shield, '守护概览'],
  ['diagnose', Activity, '连接诊断'],
  ['plugins', Puzzle, '插件'],
  ['settings', Settings2, '守护设置'],
] as const

const dateTime = new Intl.DateTimeFormat('zh-CN', {
  month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit', hour12: false,
})
const shortTime = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })
function formatTime(ms: number | null | undefined) {
  return typeof ms === 'number' && Number.isFinite(ms) ? dateTime.format(ms) : '—'
}

function wifiProfileKey(profile: WifiProfile) {
  return JSON.stringify([profile.interface_id, profile.name])
}

function prefersReducedTransparency() {
  const saved = localStorage.getItem('veyrix-reduced')
  return saved === null ? matchMedia('(prefers-reduced-transparency: reduce)').matches : saved === 'true'
}

/** 换主题时给整窗来一次短暂的颜色过渡，而不是所有颜色瞬间翻面；减少动态效果时直接换。 */
function fadeThemeChange(mutate: () => void) {
  const root = document.documentElement
  if (matchMedia('(prefers-reduced-motion: reduce)').matches) {
    mutate()
    return
  }
  root.classList.add('theme-fade')
  mutate()
  window.setTimeout(() => root.classList.remove('theme-fade'), 320)
}

function AmbientLayers({ current, previous }: { current: string; previous: string | null }) {
  return (
    <>
      {previous && (
        <div key={`prev-${previous}`} className={`ambient-backdrop ambient-${previous} ambient-exit`} data-glisse-backdrop aria-hidden="true">
          <div className="ambient-light" />
        </div>
      )}
      <div key={current} className={`ambient-backdrop ambient-${current} ambient-enter`} data-glisse-backdrop aria-hidden="true">
        <div className="ambient-light" />
      </div>
    </>
  )
}

function App() {
  const update = useDesktopUpdate()
  const [status, setStatus] = useState<GuardStatus | null>(null)
  const [profiles, setProfiles] = useState<WifiProfile[]>([])
  const [profileError, setProfileError] = useState(false)
  const [page, setPage] = useState<Page>(initialPageFromUrl)
  const [pluginSnapshot, setPluginSnapshot] = useState<PluginSnapshot | null>(null)
  const [pluginsLoading, setPluginsLoading] = useState(true)
  const [marketSnapshot, setMarketSnapshot] = useState<PluginMarketSnapshot | null>(null)
  const [marketLoading, setMarketLoading] = useState(true)
  const [marketError, setMarketError] = useState('')
  const [pluginsOpen, setPluginsOpen] = useState(true)
  const [pageDir, setPageDir] = useState<1 | -1>(1)
  const [notice, setNotice] = useState<Notice | null>(null)
  const [coreError, setCoreError] = useState(false)
  const [attention, setAttention] = useState(false)
  const [credentialRequest, setCredentialRequest] = useState(0)
  const [busy, setBusy] = useState(false)
  const [phase, setPhase] = useState('')
  const [initialized, setInitialized] = useState(false)
  const [overviewKey, setOverviewKey] = useState(0)
  const [refreshing, setRefreshing] = useState(false)
  const [configure, setConfigure] = useState(false)
  const [maximized, setMaximized] = useState(false)
  const [leaving, setLeaving] = useState<{ page: Page; dir: 1 | -1; id: number } | null>(null)
  const [prevAmbient, setPrevAmbient] = useState<string | null>(null)
  const [visited, setVisited] = useState<Set<Page>>(() => new Set([initialPageFromUrl()]))
  const pageRef = useRef(page)
  const mainPanelRef = useRef<HTMLElement>(null)
  const leaveTimer = useRef<number | null>(null)
  const leaveId = useRef(0)
  const ambientTimer = useRef<number | null>(null)
  const lastAmbient = useRef<string>('overview')
  const activePlugin = useRef<string | null>(null)
  const statusSeq = useRef(0)
  const pluginsSeq = useRef(0)
  const marketSeq = useRef(0)

  function openProjectLink(link: ProjectLink) {
    void api.openProjectLink(link).catch(() => setNotice({ message: '无法打开默认浏览器', tone: 'warning' }))
  }

  // 导航时旧页面留场 180ms 与新页面交叉淡出/淡入，方向跟导航次序一致；
  // 动画可打断：连点时新的 leaving 直接顶掉旧的，不会排队也不会卡住。
  const navigate = useCallback((next: Page) => {
    setConfigure(false)
    setAttention(false)
    if (next === 'market' || next === 'installed' || pluginPageId(next)) setPluginsOpen(true)
    const current = pageRef.current
    if (current === next) return
    const dir: 1 | -1 = pageOrder(next) >= pageOrder(current) ? 1 : -1
    setPageDir(dir)
    leaveId.current += 1
    setLeaving({ page: current, dir, id: leaveId.current })
    if (leaveTimer.current) clearTimeout(leaveTimer.current)
    leaveTimer.current = window.setTimeout(() => setLeaving(null), 190)
    pageRef.current = next
    setVisited(prev => (prev.has(next) ? prev : new Set(prev).add(next)))
    setPage(next)
  }, [])

  const refresh = useCallback(async () => {
    const seq = ++statusSeq.current
    try {
      const next = await api.status()
      if (seq !== statusSeq.current) return
      setStatus(next); setCoreError(false)
    } catch {
      if (seq !== statusSeq.current) return
      setStatus(null); setCoreError(true)
    }
  }, [])

  const loadProfiles = useCallback(async () => {
    setProfileError(false)
    try { setProfiles(await api.wifi()) } catch { setProfileError(true) }
  }, [])

  const refreshPlugins = useCallback(async () => {
    const seq = ++pluginsSeq.current
    setPluginsLoading(true)
    try {
      const next = await api.plugins()
      if (seq !== pluginsSeq.current) return
      setPluginSnapshot(next)
    } catch {
      if (seq !== pluginsSeq.current) return
      // 拉取失败不等于“未配置信任公钥”：保留上次快照的信任状态与插件列表，只提示不可用。
      setPluginSnapshot(prev => ({
        plugins: prev?.plugins ?? [],
        errors: [{ code: 'plugin_list_unavailable' }],
        trustConfigured: prev?.trustConfigured ?? true,
      }))
    } finally {
      if (seq === pluginsSeq.current) setPluginsLoading(false)
    }
  }, [])

  const refreshMarket = useCallback(async (force = false) => {
    const seq = ++marketSeq.current
    setMarketLoading(true)
    setMarketError('')
    try {
      const snapshot = await api.refreshPluginMarket(force)
      if (seq !== marketSeq.current) return
      setMarketSnapshot(snapshot)
      const local = await api.plugins().catch(() => null)
      if (local && seq === marketSeq.current) {
        pluginsSeq.current += 1
        setPluginSnapshot(local)
      }
    } catch (reason) {
      if (seq !== marketSeq.current) return
      setMarketError(reason instanceof Error ? reason.message : String(reason))
    } finally {
      if (seq === marketSeq.current) setMarketLoading(false)
    }
  }, [])

  useEffect(() => {
    void refresh().finally(() => setInitialized(true))
    void loadProfiles()
    void refreshPlugins()
    void refreshMarket(false)
    const timer = window.setInterval(() => { void refresh() }, 5000)
    let stop: undefined | (() => void)
    let cancelled = false
    void listen<{ type: string; phase: string }>('guard-progress', event => {
      if (event.payload.type === 'progress') setPhase(phases[event.payload.phase] ?? '')
    }).then(unlisten => {
      if (cancelled) unlisten()
      else stop = unlisten
    }).catch(() => undefined)
    return () => { cancelled = true; stop?.(); clearInterval(timer) }
  }, [refresh, loadProfiles, refreshPlugins, refreshMarket])

  useEffect(() => {
    // 用户点了系统通知才进来：只提醒，不把人从正在填的表单里拽走。
    const attention = listen('guard-attention', () => { setAttention(true); void refresh() })
    const navEvent = listen<string>('navigate-page', event => {
      const target = event.payload
      const parsed = parsePageParam(target)
      if (parsed === 'overview' && target !== 'overview') return
      navigate(parsed)
    })
    const maxEvent = listen<boolean>('window-maximized', event => {
      setMaximized(Boolean(event.payload))
    })
    void api.windowIsMaximized().then(setMaximized).catch(() => undefined)
    return () => {
      void attention.then(stop => stop()).catch(() => undefined)
      void navEvent.then(stop => stop()).catch(() => undefined)
      void maxEvent.then(stop => stop()).catch(() => undefined)
    }
  }, [navigate, refresh])

  useEffect(() => {
    if (!notice || notice.tone !== 'good') return
    const timer = window.setTimeout(() => setNotice(null), 4200)
    return () => clearTimeout(timer)
  }, [notice])

  async function operate(change: GuardChange): Promise<string> {
    setBusy(true)
    setNotice(null)
    setPhase('')
    const wasPaused = Boolean(status?.snapshot?.paused_reason)
    try {
      const result = await api.change(change)
      if (change.type !== 'enable_guard') {
        setNotice({ message: changeText(change, result, wasPaused), tone: result === 'applied' ? 'good' : 'warning' })
      }
      if (change.type === 'enable_guard' && result === 'applied' && localStorage.getItem('veyrix-autostart-set') === null) {
        try {
          await api.setAutostart(true)
          localStorage.setItem('veyrix-autostart-set', 'true')
        } catch { /* The installed service does not depend on tray startup preferences. */ }
      }
      await refresh()
      return result
    } catch {
      if (change.type !== 'enable_guard') setNotice({ message: '无法确认操作结果，请检查服务状态', tone: 'warning' })
      return 'needs_administrator_review'
    } finally { setBusy(false) }
  }

  async function reconnect() {
    setBusy(true)
    setNotice(null)
    try {
      const result = await api.reconnect()
      setNotice({ message: reconnectText(result, status), tone: result === 'issued' ? 'good' : 'warning' })
    }
    catch (reason) {
      const message = reason instanceof Error && reason.message === 'Veyrix 核心组件不可用'
        ? '无法连接核心组件，请重新安装 Veyrix'
        : '重连接口暂不可用'
      setNotice({ message, tone: 'warning' })
    }
    finally { setBusy(false); void refresh() }
  }

  useEffect(() => {
    if (initialized && status?.service_state === 'NotInstalled') setConfigure(true)
  }, [initialized, status?.service_state])

  useEffect(() => {
    const pluginId = pluginPageId(page)
    if (!pluginId) {
      if (activePlugin.current) {
        void api.closePluginView(activePlugin.current).catch(() => undefined)
        activePlugin.current = null
      }
      return
    }
    const panel = mainPanelRef.current
    if (!panel) return
    activePlugin.current = pluginId
    const rect = panel.getBoundingClientRect()
    let cancelled = false
    const opening = api.openPluginView(pluginId, surfaceBounds(rect)).then(() => {
      if (cancelled) return undefined
      return api.setPluginViewTheme(
        pluginId,
        pluginTheme(document.documentElement.dataset.theme),
      )
    }).catch(reason => {
      if (cancelled) return
      setNotice({
        message: reason instanceof Error ? `无法打开插件：${reason.message}` : '无法打开插件页面',
        tone: 'warning',
      })
      navigate('installed')
    })
    return () => {
      cancelled = true
      if (activePlugin.current === pluginId) activePlugin.current = null
      // 等 open 落地后再 close，避免并发命令乱序留下无人关闭的孤儿 WebView。
      void opening.catch(() => undefined)
        .then(() => api.closePluginView(pluginId))
        .catch(() => undefined)
    }
  }, [navigate, page])

  useEffect(() => {
    const pluginId = pluginPageId(page)
    if (!pluginId) return
    const panel = mainPanelRef.current
    if (!panel) return
    let frame = 0
    const update = () => {
      cancelAnimationFrame(frame)
      frame = requestAnimationFrame(() => {
        const rect = panel.getBoundingClientRect()
        void api.setPluginViewBounds(pluginId, surfaceBounds(rect)).catch(() => undefined)
      })
    }
    const observer = new ResizeObserver(update)
    observer.observe(panel)
    window.addEventListener('resize', update)
    update()
    return () => {
      cancelAnimationFrame(frame)
      observer.disconnect()
      window.removeEventListener('resize', update)
    }
  }, [page])

  useEffect(() => {
    const pluginId = pluginPageId(page)
    if (!pluginId) return
    const root = document.documentElement
    const sync = () => {
      void api.setPluginViewTheme(pluginId, pluginTheme(root.dataset.theme)).catch(() => undefined)
    }
    const observer = new MutationObserver(sync)
    observer.observe(root, { attributes: true, attributeFilter: ['data-theme'] })
    sync()
    return () => observer.disconnect()
  }, [page])

  useEffect(() => {
    const active = pluginPageId(page)
    if (!active || !pluginSnapshot) return
    if (!pluginSnapshot.plugins.some(plugin => plugin.id === active)) navigate('installed')
  }, [navigate, page, pluginSnapshot])

  const pluginPage = isPluginSurfacePage(page)
  const setup = configure && !pluginPage
  const signal = statusState(status, Date.now(), coreError)
  const snapshot = status?.snapshot ?? null
  const advice = signal.key === 'paused' ? pauseAdvice(snapshot?.paused_reason, snapshot?.paused_code) : null
  const showAttention = attention && signal.key === 'paused' && !setup && page !== 'overview'
  const activeNav = setup ? null : page
  const navPill = useActivePill(pluginPage ? (pluginsOpen ? null : 'plugins') : activeNav)
  const ambientKey = setup ? 'wizard' : (page === 'market' || page === 'installed') ? 'market' : pluginPage ? 'diagnose' : page

  // 切页立即回到顶部：沿用上页的滚动位置只会让人落在半截内容上。
  useLayoutEffect(() => {
    if (mainPanelRef.current) mainPanelRef.current.scrollTop = 0
  }, [page, setup])

  // 环境背景跟页面一起交叉：旧背景留场淡出，避免光晕硬切。
  useEffect(() => {
    if (lastAmbient.current === ambientKey) return
    const previous = lastAmbient.current
    lastAmbient.current = ambientKey
    setPrevAmbient(previous)
    if (ambientTimer.current) clearTimeout(ambientTimer.current)
    ambientTimer.current = window.setTimeout(() => setPrevAmbient(null), 300)
  }, [ambientKey])

  useEffect(() => () => {
    if (leaveTimer.current) clearTimeout(leaveTimer.current)
    if (ambientTimer.current) clearTimeout(ambientTimer.current)
  }, [])

  function renderPage(p: Page) {
    if (p === 'overview') {
      return (
        <>
          <Surface className="hero-card" variant="clear">
            <div className={`hero-symbol ${signal.tone}`}>
              <span key={signal.tone} className="symbol-pop">
                {signal.tone === 'warning' ? <CircleAlert size={24} /> : <ShieldCheck size={24} />}
              </span>
            </div>
            <div className="hero-body">
              <div key={`${signal.key}-${signal.name}`} className="fade-swap">
                <h2>{signal.name}</h2>
                <p>{signal.text}</p>
                <div className="hero-meta">
                  <span className="meta-item">
                    <Wifi size={14} aria-hidden="true" />
                    {snapshot?.wifi_profile || '尚无目标 Wi-Fi'}
                  </span>
                  {snapshot?.last_recovery_seconds != null && (
                    <>
                      <span className="separator" aria-hidden="true" />
                      <span className="meta-item tabular">
                        上次恢复 {snapshot.last_recovery_seconds.toFixed(1)} 秒
                      </span>
                    </>
                  )}
                </div>
              </div>
            </div>
            <div className="hero-actions">
              {advice?.primary === 'credentials' && (
                <Button size="sm" variant="filled" className="chip-enter" onClick={() => { setCredentialRequest(key => key + 1); navigate('settings') }}>修改密码</Button>
              )}
              {advice && advice.primary !== 'none' && (
                <Button
                  size="sm"
                  variant={advice.primary === 'unblock' ? 'filled' : undefined}
                  className="chip-enter"
                  loading={busy}
                  onClick={() => { void operate({ type: 'unblock' }) }}
                >解除认证暂停</Button>
              )}
              {!advice && canReconnect(status) && (
                <Button size="sm" className="chip-enter" icon={<RefreshCw size={14} />} loading={busy} onClick={() => { void reconnect() }}>立即重连</Button>
              )}
              {status && status.service_state !== 'Running' && (
                <Button size="sm" variant="filled" className="chip-enter" onClick={() => { void loadProfiles(); setConfigure(true) }}>配置守护</Button>
              )}
            </div>
          </Surface>
          <History key={overviewKey} />
        </>
      )
    }
    if (p === 'diagnose') return <Diagnosis />
    const installedPluginId = pluginPageId(p)
    if (installedPluginId) {
      return (
        <div className="plugin-webview-surface" aria-label="插件页面承载区">
          <Spinner size="sm" />
        </div>
      )
    }
    if (p === 'market' || p === 'installed') {
      return (
        <Suspense fallback={<Spinner size="sm" />}>
          <PluginCenter
            view={p}
            snapshot={pluginSnapshot}
            setSnapshot={setPluginSnapshot}
            loading={pluginsLoading}
            refresh={refreshPlugins}
            marketSnapshot={marketSnapshot}
            marketLoading={marketLoading}
            marketError={marketError}
            refreshMarket={refreshMarket}
            openPlugin={pluginId => navigate(`plugin:${pluginId}`)}
          />
        </Suspense>
      )
    }
    return (
      <>
        <Settings
          status={status}
          profiles={profiles}
          operate={operate}
          busy={busy}
          credentialRequest={credentialRequest}
          refreshProfiles={() => { void loadProfiles() }}
          configure={() => { void loadProfiles(); setConfigure(true) }}
        />
        <About update={update} openLink={openProjectLink} />
      </>
    )
  }

  return (
    <div className="app-frame" data-maximized={maximized ? 'true' : 'false'}>
      <Titlebar maximized={maximized} onMaximizedChange={setMaximized} />
      <div className="sidebar-stage">
        <div className="sidebar-backdrop" data-glisse-backdrop aria-hidden="true">
          <div className="sidebar-light" />
        </div>
        <Sidebar className="sidebar" collapsible="none" aria-label="主导航">
          <SidebarHeader className="brand-block">
            <img src={mark} width="38" height="38" alt="" />
            <div><strong>Veyrix</strong><span>校园网守护</span></div>
          </SidebarHeader>
          <SidebarContent>
            <div className="sidebar-nav-track" ref={navPill.containerRef}>
              <div
                className="sidebar-active-pill"
                aria-hidden="true"
                data-visible={navPill.pill.visible ? 'true' : 'false'}
                data-animate={navPill.pill.animate ? 'true' : 'false'}
                style={{
                  transform: `translate3d(0, ${navPill.pill.top}px, 0)`,
                  height: `${navPill.pill.height}px`,
                }}
              />
              <SidebarMenu className="sidebar-menu-list">
                {NAV_ITEMS.map(([key, Icon, label]) => key === 'plugins' ? (
                  <SidebarMenuItem key={key} className="plugin-nav-group" collapsible
                    open={pluginsOpen} onOpenChange={setPluginsOpen}>
                    <SidebarMenuButton data-nav-key={key} data-plugin-branch={pluginPage || undefined}>
                      <Icon size={17} aria-hidden="true" />
                      <span>{label}</span>
                    </SidebarMenuButton>
                    <SidebarMenuSub aria-label="插件">
                      <SidebarMenuSubItem>
                        <SidebarMenuSubButton data-nav-key="market" isActive={activeNav === 'market'}
                          onClick={() => navigate('market')}>
                          <Compass size={14} aria-hidden="true" />
                          <span>发现</span>
                        </SidebarMenuSubButton>
                      </SidebarMenuSubItem>
                      <SidebarMenuSubItem>
                        <SidebarMenuSubButton
                          data-nav-key="installed"
                          isActive={activeNav === 'installed' || Boolean(pluginPageId(page))}
                          onClick={() => navigate('installed')}
                        >
                          <PackageCheck size={14} aria-hidden="true" />
                          <span>已安装</span>
                        </SidebarMenuSubButton>
                      </SidebarMenuSubItem>
                    </SidebarMenuSub>
                  </SidebarMenuItem>
                ) : (
                  <SidebarMenuItem key={key}>
                    <SidebarMenuButton
                      data-nav-key={key}
                      isActive={activeNav === key}
                      onClick={() => navigate(key)}
                    >
                      <Icon size={17} aria-hidden="true" />
                      <span>{label}</span>
                    </SidebarMenuButton>
                  </SidebarMenuItem>
                ))}
              </SidebarMenu>
            </div>
          </SidebarContent>
          <SidebarFooter className="sidebar-footer">
            <span>后台服务</span>
            <p className={`service-pill tone-${signal.tone}`}>
              <i className={`dot ${signal.tone}`} aria-hidden="true" />
              <span key={signal.name} className="status-swap">{signal.name}</span>
            </p>
          </SidebarFooter>
        </Sidebar>
      </div>
      <main className="main-panel" ref={mainPanelRef}>
        <div className="page-shell">
          {update.showNotice && update.release && (
            <StatusBanner
              message={`Veyrix ${update.release.version} ${update.release.prerelease ? '预览版已发布' : '已发布'}`}
              onDismiss={update.dismiss}
              action={<Button size="sm" onClick={() => {
                if (update.release) openProjectLink({ release: update.release.tag })
              }}>前往下载</Button>}
            />
          )}
          {!initialized ? (
            <div className="waiting-shell" role="status" aria-live="polite">
              <div className="waiting-head">
                <Spinner size="sm" aria-hidden="true" />
                <span>正在读取守护状态…</span>
              </div>
              <div className="skeleton-card skeleton-hero" aria-hidden="true" />
              <div className="skeleton-card skeleton-body" aria-hidden="true" />
            </div>
          ) : setup ? (
            <div className="page-stage stage-wizard" data-dir={1}>
              <AmbientLayers current="wizard" previous={prevAmbient} />
              <div className="page-flow" data-state="enter" data-dir={1}>
                <Wizard
                  profiles={profiles}
                  profileError={profileError}
                  reload={loadProfiles}
                  operate={operate}
                  phase={phase}
                  busy={busy}
                  leave={() => { setConfigure(false); navigate('overview'); void refresh() }}
                />
              </div>
            </div>
          ) : (
            <>
              <header className="page-header">
                <div key={page} className="page-heading" data-dir={pageDir}>
                  <h1>{pageMeta(page).title}</h1>
                  <p>{pageMeta(page).subtitle}</p>
                </div>
                {page === 'overview' && (
                  <Button
                    size="sm"
                    icon={<RefreshCw size={14} className={refreshing ? 'spin-icon' : ''} />}
                    loading={refreshing}
                    onClick={() => {
                      setRefreshing(true)
                      void refresh().finally(() => { setRefreshing(false); setOverviewKey(key => key + 1) })
                    }}
                  >
                    刷新
                  </Button>
                )}
              </header>
              {showAttention && (
                <StatusBanner
                  tone="warning"
                  message="校园网认证已暂停，需要处理。"
                  onDismiss={() => setAttention(false)}
                  action={<Button size="sm" onClick={() => navigate('overview')}>查看</Button>}
                />
              )}
              <StatusBanner message={notice?.message ?? ''} tone={notice?.tone} onDismiss={() => setNotice(null)} />
              <div className={`page-stage stage-${ambientKey}`}>
                <AmbientLayers current={ambientKey} previous={prevAmbient} />
                {([...STATIC_PAGES, ...(pluginPageId(page) ? [page] : [])] as Page[]).map(p => {
                  if (!visited.has(p)) return null
                  const state = p === page ? 'enter' : p === leaving?.page ? 'exit' : 'hidden'
                  const dir = p === page ? pageDir : p === leaving?.page ? leaving.dir : 1
                  return (
                    <div
                      key={p}
                      className={`page-flow${state === 'exit' ? ' page-exit-pos' : ''}`}
                      data-state={state}
                      data-dir={dir}
                      aria-hidden={state !== 'enter' || undefined}
                      inert={state !== 'enter' || undefined}
                    >
                      {renderPage(p)}
                    </div>
                  )
                })}
              </div>
            </>
          )}
        </div>
      </main>
    </div>
  )
}

function Wizard({ profiles, profileError, reload, busy, operate, phase, leave }: {
  profiles: WifiProfile[]; profileError: boolean; reload: () => void; busy: boolean
  operate: (change: GuardChange) => Promise<string>; phase: string; leave: () => void
}) {
  const [step, setStep] = useState(1)
  const [stepDir, setStepDir] = useState<1 | -1>(1)
  const [choice, setChoice] = useState<string | null>(null)
  const [account, setAccount] = useState('')
  const [outcome, setOutcome] = useState('')
  const pass = useRef<HTMLInputElement>(null)
  const selected = choice ? profiles.find(profile => wifiProfileKey(profile) === choice) : selectProfile(profiles)
  const activeProfile = selected?.all_users ? selected : undefined

  function goStep(next: number) {
    setStepDir(next >= step ? 1 : -1)
    setStep(next)
  }

  function previous() {
    if (pass.current) takePassword(pass.current)
    goStep(Math.max(1, step - 1))
  }

  async function enable(event?: FormEvent, resume = false) {
    event?.preventDefault()
    if (!activeProfile) return
    const password = pass.current ? takePassword(pass.current) : ''
    if (!resume && (!password || !account.trim())) return
    goStep(3)
    setOutcome('')
    const target = { interface_id: activeProfile.interface_id, profile_name: activeProfile.name }
    const result = await operate({
      type: 'enable_guard', target,
      credentials: resume ? null : { username: account.trim(), password },
    })
    setOutcome(result)
    if (result === 'authorization_cancelled') goStep(2)
  }

  const titles = ['选择校园 Wi-Fi', '填写校园网账号', '确认守护状态']
  const subtitles = [
    '选择 Windows 中已保存、可供所有用户使用的校园 Wi-Fi。',
    '账号和密码将加密保存在这台电脑上，仅用于校园网认证。',
    '查看配置保存与后台开机服务的启动结果。',
  ]

  return (
    <div className="wizard">
      <header className="wiz-header">
        <p className="step-label tabular">开机守护配置 · 第 {step} 步，共 3 步</p>
        <div key={step} className="step-heading" data-dir={stepDir}>
          <h1>{titles[step - 1]}</h1>
          <p>{subtitles[step - 1]}</p>
        </div>
      </header>
      <ol className="steps" aria-label="配置进度">
        {['选择 Wi-Fi', '校园网账号', '守护状态'].map((label, index) => {
          const completed = step > index + 1
          const active = step === index + 1
          return (
            <li
              key={label}
              className={completed ? 'done active' : active ? 'active' : ''}
              aria-current={active ? 'step' : undefined}
            >
              <span className="step-badge">
                {completed ? <Check size={13} className="symbol-pop" /> : index + 1}
              </span>
              {label}
            </li>
          )
        })}
      </ol>
      <Surface className="wizard-panel">
        <div key={step} className="step-body" data-dir={stepDir}>
          {step === 1 && (
            <>
              <div className="section-line">
                <h2>已保存的 Wi-Fi</h2>
                <Button size="sm" icon={<RefreshCw size={14} />} onClick={reload}>重新读取</Button>
              </div>
              {profiles.length ? (
                <RadioGroup
                  className="profiles"
                  name="wifi"
                  aria-label="已保存的 Wi-Fi"
                  value={activeProfile ? wifiProfileKey(activeProfile) : null}
                  onValueChange={setChoice}
                  items={profiles.map(profile => ({
                    value: wifiProfileKey(profile),
                    disabled: !profile.all_users,
                    label: (
                      <>
                        <Wifi size={18} aria-hidden="true" />
                        <span><strong>{profile.name}</strong><small>{profile.interface_name}</small></span>
                        <span className="profile-tag">{profile.connected ? '当前连接' : profile.all_users ? '所有用户' : '仅当前用户'}</span>
                      </>
                    ),
                  }))}
                />
              ) : (
                <div className="empty-state">
                  <Wifi size={26} />
                  <h3>{profileError ? '暂时无法读取 Wi-Fi' : '没有已保存的 Wi-Fi'}</h3>
                  <p>在 Windows 的「网络和 Internet」设置中连接校园 Wi-Fi，然后重新读取。</p>
                </div>
              )}
              <div className="wizard-actions">
                <Button variant="filled" disabled={!activeProfile} onClick={() => goStep(2)}>
                  继续 <ArrowRight size={15} />
                </Button>
              </div>
            </>
          )}
          {step === 2 && (
            <form onSubmit={event => { void enable(event) }}>
              <h2>{activeProfile?.name || '校园 Wi-Fi'}</h2>
              <label className="field">校园网账号<Input value={account} onValueChange={setAccount} maxLength={256} required autoComplete="username" autoFocus /></label>
              <label className="field">校园网密码<PasswordField ref={pass} maxLength={1024} required autoComplete="current-password" /></label>
              <StatusBanner message={outcome === 'authorization_cancelled' ? '已取消授权，继续前请重新输入密码。' : ''} />
              <p className="hint">启用时 Windows 会请求一次管理员授权，用于保存机器级配置并注册开机服务。</p>
              <div className="wizard-actions">
                <Button icon={<ArrowLeft size={15} />} type="button" onClick={previous}>返回</Button>
                <Button variant="filled" type="submit" loading={busy}>启用开机守护</Button>
              </div>
            </form>
          )}
          {step === 3 && (
            <div className="result-step" aria-live="polite">
              <div className={`hero-symbol ${outcome === 'applied' ? 'good' : 'accent'}`}>
                <span key={outcome || 'pending'} className="symbol-pop">
                  {busy || !outcome ? <Spinner size="md" aria-hidden="true" /> : outcome === 'applied' ? <ShieldCheck size={26} /> : <Shield size={26} />}
                </span>
              </div>
              <h2>{busy || !outcome ? phase || '正在等待 Windows 授权…' : resultText[outcome] ?? '操作结果暂不可用'}</h2>
              {outcome === 'applied' && <p className="muted">账号已安全保存，联网结果可在守护概览中查看。</p>}
              <div className="wizard-actions">
                {outcome === 'applied' && <Button variant="filled" onClick={leave}>打开守护概览</Button>}
                {outcome === 'saved_but_service_unavailable' && <Button variant="filled" onClick={() => { void enable(undefined, true) }}>继续安装</Button>}
                {outcome && outcome !== 'applied' && outcome !== 'saved_but_service_unavailable' && <Button onClick={previous}>返回核对</Button>}
              </div>
            </div>
          )}
        </div>
      </Surface>
    </div>
  )
}

function History() {
  const [range, setRange] = useState<Range>('last_7_days')
  const [date, setDate] = useState<string | null>(null)
  const [days, setDays] = useState<Day[]>([])
  const [episodes, setEpisodes] = useState<Episode[]>([])
  const [next, setNext] = useState<Cursor | null>(null)
  const [availability, setAvailability] = useState('')
  const [loading, setLoading] = useState(true)
  const [loadingMore, setLoadingMore] = useState(false)

  useEffect(() => {
    let cancelled = false
    setLoading(true)
    setNext(null)
    void (async () => {
      try {
        const trend = await api.history({ type: 'overview', range })
        const timeline = await api.history({ type: 'episodes', range, date, before: null })
        if (cancelled) return
        setDays(trend.type === 'overview' ? trend.days : [])
        setEpisodes(timeline.type === 'episodes' ? timeline.episodes : [])
        setNext(timeline.type === 'episodes' ? timeline.next : null)
        setAvailability(trend.type === 'error' || timeline.type === 'error' ? 'unavailable'
          : trend.availability === 'partial' || timeline.availability === 'partial' ? 'partial' : '')
      } catch {
        if (!cancelled) { setAvailability('unavailable'); setDays([]); setEpisodes([]) }
      } finally { if (!cancelled) setLoading(false) }
    })()
    return () => { cancelled = true }
  }, [range, date])

  async function loadMore() {
    if (!next) return
    setLoadingMore(true)
    try {
      const page = await api.history({ type: 'episodes', range, date, before: next })
      if (page.type === 'episodes') { setEpisodes(items => [...items, ...page.episodes]); setNext(page.next) }
    } catch { setAvailability('partial') } finally { setLoadingMore(false) }
  }

  return (
    <>
      <Surface className="content-card">
        <div className="section-line">
          <h2>恢复趋势</h2>
          <SegmentedControl
            size="sm"
            aria-label="趋势时间范围"
            value={range}
            items={[{ value: 'last_7_days', label: '近 7 天' }, { value: 'today', label: '今天' }]}
            onValueChange={value => {
              if (value === 'today' || value === 'last_7_days') { setDate(null); setRange(value) }
            }}
          />
        </div>
        {days.length ? (
          <div className="fade-swap" key={`${range}-${days.length}`}>
            <div className="legend">
              <span><i />观察到起点的中断</span>
              <span><i />已确认恢复</span>
            </div>
            <Suspense fallback={<div className="trend-plot" aria-label="正在加载图表" />}><Trend days={days} /></Suspense>
            <div className="date-filters" aria-label="按自然日筛选时间线" role="group">
              {days.map(day => (
                <Button
                  size="sm"
                  key={day.date}
                  aria-label={`筛选 ${day.date}`}
                  aria-pressed={date === day.date}
                  variant={date === day.date ? 'filled' : 'glass'}
                  onClick={() => setDate(toggleDate(date, day.date))}
                >
                  {day.date.slice(5).replace('-', '/')}
                </Button>
              ))}
            </div>
          </div>
        ) : (
          <p className="small-empty">
            {loading ? '正在读取恢复历史…' : availability === 'unavailable' ? '历史暂不可用' : '暂无守护记录'}
          </p>
        )}
        {episodes.some(episode => episode.origin === 'initial_fault') && (
          <p className="hint">首次检查时已异常的记录见下方时间线。</p>
        )}
        {availability === 'partial' && <p className="hint">部分记录不可用。</p>}
      </Surface>
      <Surface className="content-card">
        <div className="section-line">
          <h2>守护时间线</h2>
          {date && (
            <button type="button" className="filter-pill" onClick={() => setDate(null)} aria-label={`清除日期筛选 ${date}`}>
              <span className="tabular">{date}</span>
              <X size={12} aria-hidden="true" />
            </button>
          )}
        </div>
        {episodes.length ? (
          <div className="episode-list fade-swap" key={`${range}-${date ?? 'all'}`}>
            {episodes.map(episode => <EpisodeRow key={episode.id} episode={episode} />)}
          </div>
        ) : (
          <p className="small-empty">
            {loading ? '正在读取记录…' : availability === 'unavailable' ? '历史暂不可用' : '暂无守护记录'}
          </p>
        )}
        {next && (
          <div className="load-more-row">
            <Button size="sm" loading={loadingMore} onClick={() => { void loadMore() }}>加载更多</Button>
          </div>
        )}
      </Surface>
    </>
  )
}

const stepLabels: Record<string, string> = {
  wifi_reconnect: '重连 Wi-Fi', wifi_reclaim: '拉回校园 Wi-Fi', wifi_disconnect: '主动断线',
  portal_auth: '门户认证', portal_recheck: '复检门户', internet_verified: '确认联网', safety_paused: '安全暂停',
  issued: '已提交', skipped: '已跳过', failed: '失败', accepted: '已接受', already_online: '已经在线',
  rejected_credentials: '凭据被拒绝', submission_unknown: '提交结果未知', login_required: '需要登录', online: '已联网', paused: '待处理',
}

function EpisodeRow({ episode }: { episode: Episode }) {
  const [open, setOpen] = useState(false)
  const [steps, setSteps] = useState<Step[] | null>(null)
  const [failed, setFailed] = useState(false)
  const title = episodeLabels[episode.state] ?? '守护记录'

  async function detail() {
    try {
      const value = await api.history({ type: 'episode_details', id: episode.id, after: null })
      if (value.type === 'episode_details') setSteps(value.steps)
      else setFailed(true)
    } catch { setFailed(true) }
  }

  function toggle() {
    const nextOpen = !open
    setOpen(nextOpen)
    if (nextOpen && !steps && !failed) void detail()
  }

  return (
    <div className="episode" data-open={open ? 'true' : 'false'}>
      <button type="button" className="episode-trigger" aria-expanded={open} onClick={toggle}>
        <span className="episode-title">
          <strong>{title}</strong>
          <small className="tabular">
            {formatTime(episode.started_at_ms)}
            {episode.origin === 'initial_fault' ? ' · 首次检查时已异常' : ''}
          </small>
        </span>
        <span className="episode-meta muted tabular">
          {episode.elapsed_ms != null && <span>{(episode.elapsed_ms / 1000).toFixed(1)} 秒</span>}
          <ChevronDown size={15} className="disclosure-chevron" aria-hidden="true" />
        </span>
      </button>
      <SmoothCollapse open={open}>
        <div className="episode-details">
          <div key={steps ? 'ready' : 'loading'} className="fade-swap">
            {steps ? (
              <ol>
                {steps.map(step => (
                  <li key={step.seq}>
                    <time>{shortTime.format(step.happened_at_ms)}</time>
                    <span>{stepLabels[step.kind] ?? step.kind}</span>
                    <small>{stepLabels[step.result] ?? step.result}</small>
                  </li>
                ))}
              </ol>
            ) : (
              <p className="hint">{failed ? '详情暂不可用' : '正在读取详情…'}</p>
            )}
          </div>
        </div>
      </SmoothCollapse>
    </div>
  )
}

type DiagTone = 'running' | 'good' | 'warning'

function Diagnosis() {
  const [result, setResult] = useState<PortalDiagnosis | null>(null)
  const [runId, setRunId] = useState(0)
  const [diagnosing, setDiagnosing] = useState(true)
  const [exporting, setExporting] = useState(false)
  const [notice, setNotice] = useState<Notice | null>(null)
  const [exported, setExported] = useState<string | null>(null)
  const started = useRef(false)

  // 打开页面就检查：诊断是只读的，不需要用户先点一下。
  useEffect(() => {
    if (started.current) return
    started.current = true
    void run()
  }, [])

  useEffect(() => {
    if (!notice || notice.tone !== 'good' || exported) return
    const timer = window.setTimeout(() => setNotice(null), 4200)
    return () => clearTimeout(timer)
  }, [notice, exported])

  async function run() {
    setDiagnosing(true)
    setNotice(null)
    try {
      setResult(await api.diagnose())
      setRunId(id => id + 1)
    } catch {
      setResult(null)
      setNotice({ message: '无法运行连接诊断，请稍后重试', tone: 'warning' })
    } finally {
      setDiagnosing(false)
    }
  }

  async function exportBundle() {
    setExporting(true)
    setNotice(null)
    try {
      const path = await api.exportDiagnostic()
      setExported(path)
      setNotice({ message: `诊断包已导出到桌面：${path.split(/[\\/]/).pop()}`, tone: 'good' })
    } catch {
      setExported(null)
      setNotice({ message: '诊断包导出失败', tone: 'warning' })
    } finally {
      setExporting(false)
    }
  }

  function reveal() {
    if (!exported) return
    void api.revealDiagnostic(exported).catch(() => setNotice({ message: '无法打开所在文件夹', tone: 'warning' }))
  }

  const incomplete = '检测未完成'
  const wifiTone: DiagTone = diagnosing ? 'running' : !result ? 'warning' : result.link ? 'good' : 'warning'
  const netTone: DiagTone = diagnosing ? 'running' : !result?.internet ? 'warning' : result.internet.online ? 'good' : 'warning'
  const portalTone: DiagTone = portalToneFor(result, diagnosing)

  return (
    <>
      <div className="flex-actions">
        <Button variant="filled" loading={diagnosing} disabled={exporting} icon={<RefreshCw size={15} />} onClick={() => { void run() }}>
          {diagnosing ? '正在诊断…' : '重新诊断'}
        </Button>
        <Button loading={exporting} disabled={diagnosing} icon={<Download size={15} />} onClick={() => { void exportBundle() }}>
          导出脱敏诊断包
        </Button>
      </div>
      <StatusBanner
        message={notice?.message ?? ''}
        tone={notice?.tone}
        onDismiss={() => { setNotice(null); setExported(null) }}
        action={exported ? <Button size="sm" onClick={reveal}>打开所在文件夹</Button> : undefined}
      />
      <div className="diagnostic-grid">
        <DiagnosticCard
          icon={<Wifi size={18} />}
          title="校园 Wi-Fi"
          value={result?.link?.state_label ?? (result ? '未发现目标网络' : incomplete)}
          detail={result?.link?.profile_name}
          tone={wifiTone}
          runId={runId}
          delayIndex={0}
        />
        <DiagnosticCard
          icon={<Activity size={18} />}
          title="网卡直连外网"
          value={result?.internet ? (result.internet.online ? '外网可达' : '外网检查未通过') : result ? '未取得外网检查结果' : incomplete}
          detail={connectivityLabel(result?.internet?.connectivity)}
          tone={netTone}
          runId={runId}
          delayIndex={1}
        />
        <DiagnosticCard
          icon={<Shield size={18} />}
          title="Dr.COM 门户"
          value={result?.portal?.summary ?? (result?.portal ? portalStateLabel(result.portal.portal_state) : result ? '未取得门户状态' : incomplete)}
          tone={portalTone}
          runId={runId}
          delayIndex={2}
        />
      </div>
      <RecentLogsCard />
    </>
  )
}

const DIAG_BADGE: Record<DiagTone, string> = {
  running: '检测中',
  good: '正常',
  warning: '需关注',
}

function DiagnosticCard({ icon, title, value, detail, tone, runId, delayIndex }: {
  icon: ReactNode; title: string; value: string; detail?: string; tone: DiagTone; runId: number; delayIndex: number
}) {
  return (
    <Surface className={`diagnostic-card diag-${tone}`} style={{ '--stagger': `${delayIndex * 45}ms` } as React.CSSProperties}>
      <div className="diag-top">
        <span className={`diag-icon diag-icon-${tone}`} aria-hidden="true">{icon}</span>
        <span className={`diag-badge diag-badge-${tone}`}>
          <span key={tone} className="status-swap">{DIAG_BADGE[tone]}</span>
        </span>
      </div>
      <h2>{title}</h2>
      <p key={`${runId}-${value}`} className="diag-value">{value}</p>
      {detail && <small className="diag-detail">{detail}</small>}
    </Surface>
  )
}

type LogViewMode = 'summary' | 'raw'
type RawFilter = 'all' | 'issues'

function RecentLogsCard() {
  const [open, setOpen] = useState(false)
  const [logs, setLogs] = useState<LogsReply | null>(null)
  const [loading, setLoading] = useState(false)
  const [view, setView] = useState<LogViewMode>('summary')
  const [rawFilter, setRawFilter] = useState<RawFilter>('all')
  const [copied, setCopied] = useState(false)
  const copyTimer = useRef<number | null>(null)

  const loadLogs = useCallback(async () => {
    setLoading(true)
    try { setLogs(await api.logs()) }
    catch { setLogs({ requested_lines: 0, count: 0, entries: [], events: [] }) }
    finally { setLoading(false) }
  }, [])

  // 概要徽标要靠日志才能算出来，所以进来就先读一遍，不必等用户展开。
  useEffect(() => { void loadLogs() }, [loadLogs])

  useEffect(() => () => {
    if (copyTimer.current) clearTimeout(copyTimer.current)
  }, [])

  function toggleOpen() {
    const next = !open
    setOpen(next)
    if (next && logs === null && !loading) void loadLogs()
  }

  const analyzed = useMemo(() => {
    const events = logs?.events ?? []
    // 旧核心没有 events 时回退解析 entries，避免日志面板整体空白。
    return buildActivityEvents(events.length > 0 ? events : entriesToLogEntries(logs?.entries ?? []))
  }, [logs])
  const filteredRaw = useMemo(() => {
    const ordered = [...analyzed.parsed].reverse()
    return rawFilter === 'issues' ? ordered.filter(line => line.fault) : ordered
  }, [analyzed.parsed, rawFilter])

  const issueRawCount = useMemo(
    () => analyzed.parsed.filter(line => line.fault).length,
    [analyzed.parsed],
  )

  async function copyLogs() {
    if (!logs?.entries.length) return
    try {
      await navigator.clipboard.writeText(logs.entries.join('\n'))
      setCopied(true)
      if (copyTimer.current) clearTimeout(copyTimer.current)
      copyTimer.current = window.setTimeout(() => setCopied(false), 1800)
    } catch { /* Clipboard permission unavailable */ }
  }

  const summaryBadge = logs === null
    ? '正在读取…'
    : analyzed.events.length === 0
      ? '暂无记录'
      : analyzed.issueCount > 0
        ? `${analyzed.events.length} 次活动 · ${analyzed.issueCount} 条需关注`
        : analyzed.recoveredCount > 0
          ? `${analyzed.events.length} 次活动 · 均已自动恢复`
          : `${analyzed.events.length} 条状态记录`

  return (
    <Surface className="content-card logs-card">
      <div className="logs-header">
        <button
          type="button"
          className="log-disclosure-btn"
          aria-expanded={open}
          onClick={toggleOpen}
        >
          <ChevronDown size={16} className="disclosure-chevron" data-open={open ? 'true' : 'false'} aria-hidden="true" />
          <span className="log-heading-group">
            <strong>最近运行日志</strong>
            <span className={`log-summary-chip${analyzed.issueCount > 0 ? ' tone-warning' : analyzed.recoveredCount > 0 ? ' tone-good' : ''}`}>
              <span key={summaryBadge} className="status-swap">{summaryBadge}</span>
            </span>
          </span>
        </button>
        <div className="logs-toolbar" data-visible={open ? 'true' : 'false'} aria-hidden={!open}>
          <SegmentedControl
            size="sm"
            aria-label="日志展示模式"
            value={view}
            items={[
              { value: 'summary', label: '活动摘要' },
              { value: 'raw', label: '原始日志' },
            ]}
            onValueChange={value => {
              if (value === 'summary' || value === 'raw') setView(value)
            }}
          />
          <Button
            size="sm"
            aria-label="刷新日志"
            icon={<RefreshCw size={13} className={loading ? 'spin-icon' : ''} />}
            disabled={!open || loading}
            onClick={() => { void loadLogs() }}
          />
          <Button
            size="sm"
            disabled={!open || !logs?.entries.length}
            icon={copied ? <Check size={13} className="symbol-pop" /> : <Copy size={13} />}
            onClick={() => { void copyLogs() }}
          >
            {copied ? '已复制' : '复制'}
          </Button>
        </div>
      </div>

      <SmoothCollapse open={open}>
        <div className="logs-body">
          {loading && logs === null ? (
            <div className="logs-empty fade-swap">
              <Spinner size="sm" aria-hidden="true" />
              <span>正在读取最近运行日志…</span>
            </div>
          ) : !logs?.entries.length ? (
            <div className="logs-empty fade-swap">
              <FileText size={20} aria-hidden="true" />
              <span>暂无运行日志</span>
              <small>后台服务记录到网络活动后会显示在这里。</small>
            </div>
          ) : view === 'summary' ? (
            <div key="summary" className="activity-feed fade-swap" role="list" aria-label="最近网络活动摘要">
              {analyzed.events.map(event => <ActivityRow key={event.id} event={event} />)}
            </div>
          ) : (
            <div key="raw" className="raw-log-pane fade-swap">
              <div className="raw-filter-bar">
                <button
                  type="button"
                  className={`raw-filter-btn${rawFilter === 'all' ? ' active' : ''}`}
                  onClick={() => setRawFilter('all')}
                >
                  全部 <span className="tabular">{analyzed.parsed.length}</span>
                </button>
                <button
                  type="button"
                  className={`raw-filter-btn${rawFilter === 'issues' ? ' active' : ''}`}
                  onClick={() => setRawFilter('issues')}
                >
                  仅异常 <span className="tabular">{issueRawCount}</span>
                </button>
                <span className="raw-order-hint">按最新时间倒序 · 共 {logs.entries.length} 行</span>
              </div>
              <div key={rawFilter} className="raw-log-scroll fade-swap" role="log" aria-label="原始运行日志">
                {filteredRaw.length ? filteredRaw.map(line => (
                  <div key={line.index} className={`raw-row level-${line.level.toLowerCase()}`}>
                    <span className="raw-time tabular">{line.time || '—'}</span>
                    <span className={`raw-level level-${line.level.toLowerCase()}`}>{line.level}</span>
                    <span className="raw-msg">{line.message}</span>
                  </div>
                )) : (
                  <p className="small-empty">当前筛选条件下没有匹配日志。</p>
                )}
              </div>
            </div>
          )}
        </div>
      </SmoothCollapse>
    </Surface>
  )
}

function ActivityRow({ event }: { event: ActivityEvent }) {
  const [expanded, setExpanded] = useState(false)
  const Icon = event.tone === 'good'
    ? CheckCircle2
    : event.tone === 'warning'
      ? AlertTriangle
      : event.tone === 'error'
        ? CircleAlert
        : event.tone === 'accent'
          ? Shield
          : Info

  return (
    <div className={`activity-item tone-${event.tone}`} role="listitem" data-open={expanded ? 'true' : 'false'}>
      <button
        type="button"
        className="activity-head"
        aria-expanded={expanded}
        onClick={() => setExpanded(current => !current)}
      >
        <span className={`activity-icon tone-${event.tone}`} aria-hidden="true">
          <Icon size={15} />
        </span>
        <span className="activity-main">
          <span className="activity-title-line">
            <strong>{event.title}</strong>
            <time className="activity-time tabular">{event.time || event.date || '—'}</time>
          </span>
          {event.summary && <span className="activity-summary">{event.summary}</span>}
          <span className="activity-tags">
            {event.tags.map(tag => <span key={tag} className="activity-tag tabular">{tag}</span>)}
            <span className="activity-trace-cue">
              {event.lines.length} 条记录
              <ChevronDown size={12} className="disclosure-chevron" aria-hidden="true" />
            </span>
          </span>
        </span>
      </button>
      <SmoothCollapse open={expanded}>
        <div className="activity-raw-trace">
          {event.lines.map(line => (
            <div key={line.index} className="trace-line">
              <span className="trace-time tabular">{line.time || '—'}</span>
              <span className={`trace-level level-${line.level.toLowerCase()}`}>{line.level}</span>
              <span className="trace-msg">{line.message}</span>
            </div>
          ))}
        </div>
      </SmoothCollapse>
    </div>
  )
}

function Settings({ status, profiles, busy, operate, credentialRequest, refreshProfiles, configure }: {
  status: GuardStatus | null; profiles: WifiProfile[]; busy: boolean; operate: (change: GuardChange) => Promise<string>
  credentialRequest: number; refreshProfiles: () => void; configure: () => void
}) {
  const serviceState = status?.service_state
  const available = serviceState === 'Running' && status?.snapshot != null
  return (
    <>
      {available ? (
        <NetworkSettings
          status={status}
          profiles={profiles}
          busy={busy}
          operate={operate}
          credentialRequest={credentialRequest}
          refreshProfiles={refreshProfiles}
        />
      ) : (
        <Surface className="content-card settings-card">
          <h2>校园网络与恢复策略</h2>
          <p className="hint">
            {!status ? 'Veyrix 核心组件不可用，请重新安装 Veyrix。'
              : serviceState === 'Running' ? '后台服务尚未发布守护状态，请稍后刷新。'
                : '后台服务未运行，配置和恢复策略暂时无法修改。'}
          </p>
          {status && serviceState !== 'Running' && <Button variant="filled" size="sm" onClick={configure}>配置守护</Button>}
        </Surface>
      )}
      <Preferences />
    </>
  )
}

const HOTSPOTS_STORAGE_KEY = 'veyrix-ignored-hotspots'

function loadRememberedHotspots(): string[] {
  try {
    const raw = localStorage.getItem(HOTSPOTS_STORAGE_KEY)
    if (!raw) return []
    const parsed: unknown = JSON.parse(raw)
    if (!Array.isArray(parsed)) return []
    return parsed.filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
  } catch {
    return []
  }
}

function NetworkSettings({ status, profiles, busy, operate, credentialRequest, refreshProfiles }: {
  status: GuardStatus | null; profiles: WifiProfile[]; busy: boolean; operate: (change: GuardChange) => Promise<string>
  credentialRequest: number; refreshProfiles: () => void
}) {
  const snapshot = status?.snapshot
  const effective = snapshot?.effective_config
  const wifiChoiceId = useId()
  const [form, setForm] = useState(false)
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [manualHotspotOpen, setManualHotspotOpen] = useState(false)
  const [hotspotFilter, setHotspotFilter] = useState('')
  const [editHotspot, setEditHotspot] = useState('')
  const [recentHotspots, setRecentHotspots] = useState<string[]>(loadRememberedHotspots)
  const pass = useRef<HTMLInputElement>(null)
  const account = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (effective && effective.ignore_profiles_count === 0 && recentHotspots.length > 0) {
      setRecentHotspots([])
      try { localStorage.removeItem(HOTSPOTS_STORAGE_KEY) } catch { /* ignore */ }
    }
  }, [effective, recentHotspots.length])

  const rememberedSet = useMemo(
    () => new Set(recentHotspots.map(name => name.toLowerCase())),
    [recentHotspots],
  )

  const candidateProfiles = useMemo(() => {
    const currentCampus = snapshot?.wifi_profile?.trim().toLowerCase() ?? ''
    const seen = new Set<string>()
    const list: string[] = []
    for (const profile of profiles) {
      const name = profile.name.trim()
      const lower = name.toLowerCase()
      if (!name || lower === currentCampus || seen.has(lower)) continue
      seen.add(lower)
      list.push(name)
    }
    for (const name of recentHotspots) {
      const lower = name.toLowerCase()
      if (!seen.has(lower) && lower !== currentCampus) {
        seen.add(lower)
        list.push(name)
      }
    }
    list.sort((a, b) => {
      const aSel = rememberedSet.has(a.toLowerCase()) ? 0 : 1
      const bSel = rememberedSet.has(b.toLowerCase()) ? 0 : 1
      return aSel - bSel || a.localeCompare(b, 'zh-CN')
    })
    return list
  }, [profiles, recentHotspots, rememberedSet, snapshot?.wifi_profile])

  const filteredCandidates = useMemo(() => {
    const q = hotspotFilter.trim().toLowerCase()
    if (!q) return candidateProfiles
    return candidateProfiles.filter(name => name.toLowerCase().includes(q))
  }, [candidateProfiles, hotspotFilter])

  function openForm() {
    setForm(true)
  }

  // 表单展开后把光标放到第一个输入框：用 effect 保证 inert 已经撤掉，聚焦才不会落空。
  useEffect(() => {
    if (form) account.current?.focus()
  }, [form])

  function toggleForm() {
    if (!form) {
      openForm()
      return
    }
    if (pass.current) takePassword(pass.current)
    setForm(false)
  }

  // 从概览的「修改密码」进来：表单直接展开并聚焦，不用再找入口。
  useEffect(() => {
    if (credentialRequest > 0) openForm()
  }, [credentialRequest])

  async function changeHotspot(name: string, add: boolean) {
    name = name.trim()
    if (!name) return
    const code = await operate({
      type: 'update_settings',
      settings: add ? { add_ignored_profiles: [name] } : { remove_ignored_profiles: [name] },
    })
    if (code === 'applied') {
      setEditHotspot('')
      setRecentHotspots(values => {
        const next = values.filter(value => value.toLowerCase() !== name.toLowerCase())
        const updated = add ? [...next, name] : next
        try { localStorage.setItem(HOTSPOTS_STORAGE_KEY, JSON.stringify(updated)) } catch { /* ignore */ }
        return updated
      })
    }
  }

  async function savePassword(event: FormEvent) {
    event.preventDefault()
    if (!pass.current || !account.current) return
    const password = takePassword(pass.current)
    const username = account.current.value.trim()
    if (!password || !username) return
    // 改密码的意图就是让认证恢复，所以保存后总是顺带解除暂停。
    const code = await operate({ type: 'update_credentials', credentials: { username, password }, unblock_after_save: true })
    if (code === 'applied') setForm(false)
  }

  return (
    <>
      <Surface className="content-card settings-card">
        <h2>校园网络</h2>
        <div className="field">
          <label htmlFor={wifiChoiceId}>主校园 Wi-Fi</label>
          <Choice
            id={wifiChoiceId}
            aria-label="主校园 Wi-Fi"
            disabled={busy || !snapshot}
            value=""
            items={[
              { value: '', label: snapshot?.wifi_profile || '尚未配置' },
              ...profiles.filter(profile => profile.all_users && profile.name !== snapshot?.wifi_profile)
                .map(profile => ({ value: wifiProfileKey(profile), label: profile.name })),
            ]}
            onValueChange={value => {
              if (!value) return
              const profile = profiles.find(item => item.all_users && wifiProfileKey(item) === value)
              if (profile) void operate({ type: 'update_settings', settings: { target: { interface_id: profile.interface_id, profile_name: profile.name } } })
            }}
          />
        </div>
        <div className="setting-row">
          <span>
            <strong>校园网账号</strong>
            <small>更新加密凭据时需要一次管理员授权。</small>
          </span>
          <Button size="sm" disabled={!snapshot || busy} onClick={toggleForm}>
            {form ? '取消' : '修改账号密码'}
          </Button>
        </div>
        <SmoothCollapse open={form}>
          <form onSubmit={event => { void savePassword(event) }} className="password-form">
            <label className="field">新账号<Input ref={account} required={form} maxLength={256} autoComplete="username" /></label>
            <label className="field">新密码<PasswordField ref={pass} required={form} maxLength={1024} autoComplete="new-password" /></label>
            <Button type="submit" variant="filled" size="sm" loading={busy}>保存账号密码</Button>
          </form>
        </SmoothCollapse>
      </Surface>

      <Surface className="content-card settings-card">
        <h2>恢复策略</h2>
        <Setting
          label="自动守护"
          description="允许后台服务在检测到异常时自动执行恢复策略。"
          checked={snapshot?.enabled}
          disabled={busy}
          change={value => { void operate({ type: 'set_enabled', enabled: value }) }}
        />
        <Setting
          label="自动拉回校园 Wi-Fi"
          description="当系统切到非礼让网络时自动切回主校园 Wi-Fi。"
          checked={effective?.reclaim_other_profiles}
          disabled={busy}
          change={value => { void operate({ type: 'update_settings', settings: { reclaim_other_profiles: value } }) }}
        />
        <Setting
          label="接通电源时保持守护"
          description="守护开启且插电运行时阻止系统自动休眠。"
          checked={effective?.keep_awake_on_ac}
          disabled={busy}
          change={value => { void operate({ type: 'update_settings', settings: { keep_awake_on_ac: value } }) }}
        />
        <div className="setting-row">
          <span>
            <strong>礼让热点</strong>
            <small className="tabular">
              {effective ? <>已配置 <span key={effective.ignore_profiles_count} className="status-swap">{effective.ignore_profiles_count}</span> 个热点，点击下方已连接过的 Wi-Fi 即可快速添加或移除。</> : '等待后台服务发布恢复策略。'}
            </small>
          </span>
          <Button size="sm" icon={<RefreshCw size={13} />} disabled={busy} onClick={refreshProfiles}>
            刷新列表
          </Button>
        </div>
        {candidateProfiles.length > 0 ? (
          <div className="hotspot-picker">
            {candidateProfiles.length > 8 && (
              <Input
                value={hotspotFilter}
                maxLength={128}
                placeholder={`筛选已保存的 ${candidateProfiles.length} 个 Wi-Fi…`}
                onValueChange={setHotspotFilter}
              />
            )}
            <div className="hotspot-chips" aria-label="本机已连接过的 Wi-Fi">
              {filteredCandidates.length > 0 ? filteredCandidates.map(name => {
                const selected = rememberedSet.has(name.toLowerCase())
                return (
                  <Button
                    size="sm"
                    key={name}
                    variant={selected ? 'filled' : undefined}
                    className={`hotspot-pill${selected ? ' is-selected' : ''}`}
                    disabled={busy || !effective}
                    icon={selected ? <Check size={13} /> : <Wifi size={13} />}
                    aria-pressed={selected}
                    aria-label={selected ? `移除礼让热点 ${name}` : `将 ${name} 设为礼让热点`}
                    onClick={() => { void changeHotspot(name, !selected) }}
                  >
                    {name}
                  </Button>
                )
              }) : (
                <span className="hotspot-empty">没有匹配「{hotspotFilter}」的已保存 Wi-Fi。</span>
              )}
            </div>
          </div>
        ) : (
          <p className="hotspot-empty">暂未检测到其他已保存的 Wi-Fi，可点击「刷新列表」或手动输入热点名称。</p>
        )}
        <div className="hotspot-manual">
          <button
            type="button"
            className="log-disclosure-btn compact"
            aria-expanded={manualHotspotOpen}
            onClick={() => setManualHotspotOpen(v => !v)}
          >
            <ChevronDown size={14} className="disclosure-chevron" data-open={manualHotspotOpen ? 'true' : 'false'} aria-hidden="true" />
            <span>手动输入其他热点名称</span>
          </button>
          <SmoothCollapse open={manualHotspotOpen}>
            <div className="hotspot-edit">
              <label className="field">
                <span>热点名称</span>
                <Input value={editHotspot} maxLength={256} placeholder="输入尚未连过的手机热点或 Wi-Fi 名称" onValueChange={setEditHotspot} />
              </label>
              <Button size="sm" disabled={busy || !effective || !editHotspot.trim()} onClick={() => { void changeHotspot(editHotspot, true) }}>添加</Button>
              <Button size="sm" disabled={busy || !effective || !editHotspot.trim()} onClick={() => { void changeHotspot(editHotspot, false) }}>移除</Button>
            </div>
          </SmoothCollapse>
        </div>
        <div className="advanced-disclosure" data-open={advancedOpen ? 'true' : 'false'}>
          <button type="button" className="log-disclosure-btn compact" aria-expanded={advancedOpen} onClick={() => setAdvancedOpen(v => !v)}>
            <ChevronDown size={15} className="disclosure-chevron" data-open={advancedOpen ? 'true' : 'false'} aria-hidden="true" />
            <span>高级恢复策略</span>
          </button>
          <SmoothCollapse open={advancedOpen}>
            <Setting
              label="允许主动断线恢复"
              description="仅在满足独立准入条件与写入预算时才会执行主动断开重连。"
              checked={effective?.allow_active_disconnect}
              disabled={busy}
              change={value => { void operate({ type: 'update_settings', settings: { allow_active_disconnect: value } }) }}
            />
          </SmoothCollapse>
        </div>
      </Surface>

    </>
  )
}

function Preferences() {
  const [theme, setTheme] = useState(() => localStorage.getItem('veyrix-theme') ?? 'system')
  const [reduced, setReduced] = useState(prefersReducedTransparency)
  const themeChoiceId = useId()
  const [autostart, setAutostart] = useState(false)
  const [notice, setNotice] = useState('')

  const themeApplied = useRef(false)
  useEffect(() => {
    const apply = () => {
      document.documentElement.dataset.theme = theme
      if (reduced) document.documentElement.setAttribute('data-glisse-refraction', 'off')
      else document.documentElement.removeAttribute('data-glisse-refraction')
    }
    // 首次只是把已保存的外观落上去，不播过渡；之后每次切换都短暂地交叉过去。
    if (themeApplied.current) fadeThemeChange(apply)
    else { apply(); themeApplied.current = true }
    localStorage.setItem('veyrix-theme', theme)
    localStorage.setItem('veyrix-reduced', String(reduced))
    void api.syncPreferences(theme, reduced).catch(() => undefined)
  }, [theme, reduced])
  useEffect(() => { void api.autostart().then(setAutostart).catch(() => undefined) }, [])

  return (
    <Surface className="content-card settings-card">
      <h2>桌面偏好</h2>
      <Setting
        label="登录时启动托盘"
        description="开机登录后在系统托盘常驻快捷入口。"
        checked={autostart}
        change={value => {
          void api.setAutostart(value).then(() => {
            setAutostart(value)
            localStorage.setItem('veyrix-autostart-set', 'true')
          }).catch(() => setNotice('登录启动设置保存失败'))
        }}
      />
      <div className="field">
        <label htmlFor={themeChoiceId}>外观</label>
        <Choice
          id={themeChoiceId}
          aria-label="外观"
          readOnly
          value={theme}
          items={[{ value: 'system', label: '跟随系统' }, { value: 'light', label: '浅色' }, { value: 'dark', label: '深色' }]}
          onValueChange={value => { if (value) setTheme(value) }}
        />
      </div>
      <Setting
        label="减少透明与折射"
        description="关闭液态玻璃背景与边缘光学折射，使用实色高对比面板。"
        checked={reduced}
        change={setReduced}
      />
      <StatusBanner message={notice} onDismiss={() => setNotice('')} />
    </Surface>
  )
}

function Setting({ label, description, checked, disabled, change }: {
  label: string; description?: string; checked?: boolean; disabled?: boolean; change: (value: boolean) => void
}) {
  const id = useId()
  return (
    <label className="setting-row" htmlFor={id}>
      <span>
        <strong>{label}</strong>
        {description && <small id={`${id}-description`}>{description}</small>}
      </span>
      <Switch
        id={id}
        aria-label={label}
        aria-describedby={description ? `${id}-description` : undefined}
        checked={checked ?? false}
        disabled={disabled || checked === undefined}
        onCheckedChange={change}
      />
    </label>
  )
}

function Titlebar({ maximized, onMaximizedChange }: {
  maximized: boolean
  onMaximizedChange: (next: boolean) => void
}) {
  function handleDragStart(event: React.MouseEvent<HTMLDivElement>) {
    if (event.button !== 0 || event.detail >= 2) return
    if ((event.target as HTMLElement).closest('button')) return
    void api.windowStartDragging().catch(() => undefined)
  }

  async function handleToggleMaximize() {
    try { onMaximizedChange(await api.windowToggleMaximize()) }
    catch { /* Browser preview fallback */ }
  }

  return (
    <div
      className="titlebar"
      onMouseDown={handleDragStart}
      onDoubleClick={event => {
        if ((event.target as HTMLElement).closest('button')) return
        void handleToggleMaximize()
      }}
    >
      <div className="titlebar-drag-region" aria-hidden="true" />
      <div className="window-controls" role="group" aria-label="窗口控制">
        <button
          type="button"
          className="win-btn"
          aria-label="最小化"
          title="最小化"
          onClick={() => { void api.windowMinimize().catch(() => undefined) }}
        >
          <Minus size={14} strokeWidth={1.75} aria-hidden="true" />
        </button>
        <button
          type="button"
          className="win-btn"
          aria-label={maximized ? '向下还原' : '最大化'}
          title={maximized ? '向下还原' : '最大化'}
          onClick={() => { void handleToggleMaximize() }}
        >
          {maximized ? (
            <svg width="11" height="11" viewBox="0 0 11 11" fill="none" aria-hidden="true">
              <path d="M3.2 3.2V1.8C3.2 1.47 3.47 1.2 3.8 1.2H9.2C9.53 1.2 9.8 1.47 9.8 1.8V7.2C9.8 7.53 9.53 7.8 9.2 7.8H7.8" stroke="currentColor" strokeWidth="1.25" strokeLinecap="round" />
              <rect x="1.2" y="3.2" width="6.6" height="6.6" rx="1.1" stroke="currentColor" strokeWidth="1.25" />
            </svg>
          ) : (
            <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
              <rect x="1.1" y="1.1" width="7.8" height="7.8" rx="1.35" stroke="currentColor" strokeWidth="1.25" />
            </svg>
          )}
        </button>
        <button
          type="button"
          className="win-btn win-btn-close"
          aria-label="关闭窗口"
          title="关闭窗口"
          onClick={() => { void api.windowClose().catch(() => undefined) }}
        >
          <X size={14} strokeWidth={1.75} aria-hidden="true" />
        </button>
      </div>
    </div>
  )
}

document.documentElement.dataset.theme = localStorage.getItem('veyrix-theme') ?? 'system'
if (prefersReducedTransparency()) {
  document.documentElement.setAttribute('data-glisse-refraction', 'off')
}
const isTrayView = new URLSearchParams(window.location.search).get('view') === 'tray'
createRoot(document.getElementById('root')!).render(
  isTrayView ? <Suspense fallback={null}><TrayPopover /></Suspense> : <App />,
)
