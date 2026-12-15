import { useEffect, useState, type ReactNode } from 'react'
import { Button, Glass, SegmentedControl, Switch } from 'glisse'
import {
  Activity,
  AlertTriangle,
  AppWindow,
  BookOpen,
  Check,
  Code2,
  Copy,
  Download,
  Globe,
  KeyRound,
  Menu,
  Moon,
  Puzzle,
  Radio,
  RefreshCw,
  Rocket,
  Search,
  ShieldCheck,
  Sun,
  Terminal,
  Wifi,
  WifiOff,
  X,
} from 'lucide-react'

type Theme = 'light' | 'dark'
type ScenarioId = 'online' | 'expired' | 'dns' | 'blackhole'
type CmdId = 'install' | 'diagnose' | 'verify'

interface TraceNode {
  icon: ReactNode
  title: string
  desc: string
  tag: string
  tone: 'ok' | 'warn' | 'act'
}

interface ScenarioView {
  action: string
  title: string
  body: string
  connectivity: string
  portal: string
  budget: string
  cadence: string
  nodes: TraceNode[]
}

const RELEASES_URL = 'https://github.com/yuwen773/veyrix/releases'
const REPO_URL = 'https://github.com/yuwen773/veyrix'
const DOCS_URL = 'https://github.com/yuwen773/veyrix/blob/main/README.md'
const PLUGINS_REPO_URL = 'https://github.com/yuwen773/veyrix-plugins'
const PRIVACY_URL = 'https://github.com/yuwen773/veyrix/blob/main/PRIVACY.md'
const SIGNING_URL = 'https://github.com/yuwen773/veyrix/blob/main/docs/CODE_SIGNING.md'
const SECURITY_URL = 'https://github.com/yuwen773/veyrix/blob/main/SECURITY.md'

function buildScenario(id: ScenarioId, allowActiveDisconnect: boolean): ScenarioView {
  switch (id) {
    case 'online':
      return {
        action: 'RecoveryAction::None',
        title: '物理网卡直连在线，与 TUN 代理和平共处',
        body: '外网探针经物理 Wi-Fi 网卡直出，绕过 Mihomo 或 nekotun 虚拟网卡。双源 HTTPS robots.txt 正文校验通过后，后台保持静默，不触发任何网络改动。',
        connectivity: 'Online',
        portal: 'LoggedIn',
        budget: '0 / 3（在线 60s 重置）',
        cadence: '静默巡检',
        nodes: [
          {
            icon: <Wifi size={18} aria-hidden="true" />,
            title: '物理 Wi-Fi 网卡',
            desc: '已关联主校园 SSID 并持有有效 IPv4',
            tag: 'WifiState::Ready',
            tone: 'ok',
          },
          {
            icon: <Globe size={18} aria-hidden="true" />,
            title: '绑网卡双源外网探测',
            desc: 'HTTPS 内容校验通过，绕过系统 TUN 路由',
            tag: 'Online',
            tone: 'ok',
          },
          {
            icon: <ShieldCheck size={18} aria-hidden="true" />,
            title: '校园门户与安全状态',
            desc: '认证会话有效，无待决提交与安全暂停',
            tag: 'LoggedIn',
            tone: 'ok',
          },
        ],
      }
    case 'expired':
      return {
        action: 'RecoveryAction::Authenticate',
        title: '公网被网关拦截时，依然立即完成门户重登',
        body: 'Dr.COM 认证过期后，公网 DNS 与 223.5.5.5 / 1.1.1.1 会同时被校园网关阻断。校园域名始终走网卡本地 DNS，查明未登录后先写前落盘，再安全提交加密凭据。',
        connectivity: 'ConnectivityUnknown',
        portal: 'NeedsLogin',
        budget: '写前落盘（上限 3 次）',
        cadence: '立即认证',
        nodes: [
          {
            icon: <Wifi size={18} aria-hidden="true" />,
            title: '物理 Wi-Fi 网卡',
            desc: '无线关联正常，外网流量被认证网关拦截',
            tag: 'WifiState::Ready',
            tone: 'ok',
          },
          {
            icon: <AlertTriangle size={18} aria-hidden="true" />,
            title: '公网探测与双 IP 存活',
            desc: '公网域名与双公网 IP 均被网关阻断',
            tag: 'ConnectivityUnknown',
            tone: 'warn',
          },
          {
            icon: <KeyRound size={18} aria-hidden="true" />,
            title: '本地校园 DNS 门户认证',
            desc: 'login.csust.edu.cn 返回未登录，立即触发写前落盘认证',
            tag: 'NeedsLogin -> Auth',
            tone: 'act',
          },
        ],
      }
    case 'dns':
      return {
        action: 'RecoveryAction::None',
        title: '识别为纯 DNS 故障，坚决不误断 Wi-Fi',
        body: '当 TUN 的 WFP 规则拦截 53 端口或上游 DNS 抖动时，域名解析失败但无域名公网 IP 仍有响应。策略层将其归类为 DnsFailure，绝不消耗主动断线额度。',
        connectivity: 'DnsFailure',
        portal: 'LoggedIn',
        budget: '0 / 3（保留额度）',
        cadence: '清零防误判',
        nodes: [
          {
            icon: <AlertTriangle size={18} aria-hidden="true" />,
            title: '三级域名解析链',
            desc: 'UDP:53 失败后自动退避，切换系统解析与跨厂商 DoH',
            tag: 'DnsError',
            tone: 'warn',
          },
          {
            icon: <Globe size={18} aria-hidden="true" />,
            title: '无域名双公网 IP 存活',
            desc: '223.5.5.5 或 1.1.1.1 有响应，证明 IP 数据面正常',
            tag: 'IP 可达',
            tone: 'ok',
          },
          {
            icon: <ShieldCheck size={18} aria-hidden="true" />,
            title: '策略防误断线闸门',
            desc: '纯 DNS 异常绝不累计假死窗口，零破坏性动作',
            tag: '保留连接',
            tone: 'act',
          },
        ],
      }
    case 'blackhole':
      if (!allowActiveDisconnect) {
        return {
          action: 'RecoveryAction::None',
          title: '已识别链路黑洞，但主动断线兜底处于关闭状态',
          body: '双公网 IP 均确认不可达且门户已佐证黑洞。由于「允许主动断线恢复」当前关闭，Veyrix 仅持续观察而不主动断开 Wi-Fi；拨动上方开关即可看到开启后的受控自愈行为。',
          connectivity: '双 IP 均不可达',
          portal: 'LoggedIn / 不可达',
          budget: '已关闭兜底（0 / 3）',
          cadence: '仅只读观察',
          nodes: [
            {
              icon: <WifiOff size={18} aria-hidden="true" />,
              title: '外网双探针与双公网 IP',
              desc: '223.5.5.5 与 1.1.1.1 均确认 TCP 不可达',
              tag: 'IP 均不可达',
              tone: 'warn',
            },
            {
              icon: <Search size={18} aria-hidden="true" />,
              title: '门户侧独立黑洞佐证',
              desc: '门户报告已登录黑洞，或同关联旧 IP 不可达',
              tag: '黑洞已佐证',
              tone: 'warn',
            },
            {
              icon: <ShieldCheck size={18} aria-hidden="true" />,
              title: '主动断线开关拦截',
              desc: 'allow_active_disconnect = false，跳过断线动作',
              tag: '保守观察',
              tone: 'ok',
            },
          ],
        }
      }
      return {
        action: 'RecoveryAction::DisconnectWifi',
        title: '双 IP 与门户共证黑洞，30 秒后受控重连',
        body: 'Wi-Fi 已连接但数据面彻底无响应时，即便 30 秒内公网 DNS 缓存陆续过期，双公网 IP 与门户黑洞佐证仍保持准入；满 30 秒与 3 轮后先落盘额度，再断开重连并清空旧缓存。',
        connectivity: '双 IP 均不可达',
        portal: 'LoggedIn / 不可达',
        budget: '1 / 3（冷却 120s）',
        cadence: '30s 且满 3 轮触发',
        nodes: [
          {
            icon: <WifiOff size={18} aria-hidden="true" />,
            title: '外网双探针与双公网 IP',
            desc: '223.5.5.5 与 1.1.1.1 均确认 TCP 不可达',
            tag: 'IP 均不可达',
            tone: 'warn',
          },
          {
            icon: <Search size={18} aria-hidden="true" />,
            title: '门户侧独立黑洞佐证',
            desc: '门户报告已登录黑洞，或同关联旧 IP 不可达',
            tag: '黑洞已佐证',
            tone: 'warn',
          },
          {
            icon: <RefreshCw size={18} aria-hidden="true" />,
            title: '受控断开并重置客户端',
            desc: '持久化额度后断开重连主 SSID，立即丢弃旧 DNS 缓存',
            tag: 'DisconnectWifi',
            tone: 'act',
          },
        ],
      }
  }
}

const COMMANDS: Record<CmdId, { label: string; text: string }> = {
  install: {
    label: 'PowerShell (管理员终端)',
    text: `$exe = "C:\\Program Files\\Veyrix\\veyrix.exe"
& ".\\veyrix.exe" setup
& ".\\veyrix.exe" install
& $exe config set --allow-active-disconnect true
& $exe status`,
  },
  diagnose: {
    label: 'PowerShell (普通终端只读诊断)',
    text: `$exe = "C:\\Program Files\\Veyrix\\veyrix.exe"
& $exe diagnose
& $exe logs -n 50`,
  },
  verify: {
    label: 'PowerShell (核验下载哈希)',
    text: `Get-Content SHA256SUMS.txt
Get-FileHash -Algorithm SHA256 ".\\Veyrix_0.4.2_x64-setup.exe"`,
  },
}

const SCENARIO_ITEMS = [
  { value: 'online', label: '正常在线' },
  { value: 'expired', label: 'Dr.COM 过期' },
  { value: 'dns', label: '纯 DNS 故障' },
  { value: 'blackhole', label: 'Wi-Fi 假死' },
]

const CMD_ITEMS = [
  { value: 'install', label: '安装服务' },
  { value: 'diagnose', label: '只读诊断' },
  { value: 'verify', label: '核验哈希' },
]

export function App() {
  const [theme, setTheme] = useState<Theme>(() =>
    window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light',
  )
  const [mobileOpen, setMobileOpen] = useState(false)
  const [scenario, setScenario] = useState<ScenarioId>('blackhole')
  const [allowDisconnect, setAllowDisconnect] = useState(true)
  const [cmdTab, setCmdTab] = useState<CmdId>('install')
  const [copied, setCopied] = useState(false)
  const [copyMsg, setCopyMsg] = useState('')

  useEffect(() => {
    document.documentElement.dataset.theme = theme
  }, [theme])

  function toggleTheme() {
    const next = theme === 'dark' ? 'light' : 'dark'
    // 切换外观时给整页一次短暂的颜色过渡，而不是所有颜色瞬间翻面。
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      setTheme(next)
      return
    }
    document.documentElement.classList.add('theme-fade')
    setTheme(next)
    window.setTimeout(() => document.documentElement.classList.remove('theme-fade'), 320)
  }

  const activeScenario = buildScenario(scenario, allowDisconnect)
  const activeCmd = COMMANDS[cmdTab]
  const lockupSrc =
    theme === 'dark'
      ? './assets/brand/lockup-horizontal-dark.svg'
      : './assets/brand/lockup-horizontal.svg'
  const logoSrc =
    theme === 'dark' ? './assets/brand/logo-dark.svg' : './assets/brand/logo.svg'

  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(activeCmd.text)
      setCopied(true)
      setCopyMsg('命令已复制到剪贴板。')
      window.setTimeout(() => setCopied(false), 2000)
    } catch {
      setCopied(false)
      setCopyMsg('当前浏览器未授予剪贴板权限，请手动选中上方命令复制。')
    }
  }

  return (
    <div className="page-root">
      <a className="skip-link" href="#main-content">
        跳至正文
      </a>
      <div className="caustic-hero" aria-hidden="true" />

      <header className="nav-dock">
        <Glass variant="clear" className="nav-glass">
          <a className="brand-link" href="#top" aria-label="Veyrix 首页">
            <img src={lockupSrc} alt="Veyrix" width={120} height={26} />
          </a>

          <nav aria-label="主导航">
            <ul className="nav-links">
              <li>
                <a href="#architecture">核心原理</a>
              </li>
              <li>
                <a href="#bench">自愈推演</a>
              </li>
              <li>
                <a href="#editions">两种形态</a>
              </li>
              <li>
                <a href="#plugins">插件生态</a>
              </li>
              <li>
                <a href="#deploy">快速部署</a>
              </li>
            </ul>
          </nav>

          <div className="nav-actions">
            <Button
              variant="glass"
              size="md"
              className="icon-glass-btn"
              aria-label={theme === 'dark' ? '切换浅色外观' : '切换深色外观'}
              icon={theme === 'dark' ? <Sun size={16} /> : <Moon size={16} />}
              onClick={toggleTheme}
            />
            <a className="btn-link-wrap nav-download" href={RELEASES_URL}>
              <Button
                variant="filled"
                tint="#683ba2"
                size="md"
                className="cta-compact"
                icon={<Download size={15} />}
                tabIndex={-1}
              >
                下载发行版
              </Button>
            </a>
            <Button
              variant="glass"
              size="md"
              className="icon-glass-btn nav-menu-btn"
              aria-label={mobileOpen ? '关闭导航菜单' : '展开导航菜单'}
              aria-expanded={mobileOpen}
              icon={mobileOpen ? <X size={17} /> : <Menu size={17} />}
              onClick={() => setMobileOpen((o) => !o)}
            />
          </div>
        </Glass>

        {mobileOpen && (
          <div className="mobile-glass-wrap">
            <Glass variant="regular" className="mobile-glass">
              <ul>
                <li>
                  <a href="#architecture" onClick={() => setMobileOpen(false)}>
                    核心原理
                  </a>
                </li>
                <li>
                  <a href="#bench" onClick={() => setMobileOpen(false)}>
                    自愈推演
                  </a>
                </li>
                <li>
                  <a href="#editions" onClick={() => setMobileOpen(false)}>
                    两种形态
                  </a>
                </li>
                <li>
                  <a href="#plugins" onClick={() => setMobileOpen(false)}>
                    插件生态
                  </a>
                </li>
                <li>
                  <a href="#deploy" onClick={() => setMobileOpen(false)}>
                    快速部署
                  </a>
                </li>
              </ul>
              <a className="btn-link-wrap" href={RELEASES_URL}>
                <Button
                  variant="filled"
                  tint="#683ba2"
                  size="lg"
                  className="cta-btn"
                  icon={<Download size={16} />}
                  tabIndex={-1}
                >
                  下载发行版
                </Button>
              </a>
            </Glass>
          </div>
        )}
      </header>

      <main id="main-content">
        <section id="top" className="hero">
          <div className="wrap">
            <div className="hero-top">
              <h1 className="hero-headline">
                断网无感重连，
                <br />
                后台静默守护。
              </h1>
              <div className="hero-aside">
                <p className="hero-lead">
                  面向 Windows 的原生 Rust 校园网自愈守护服务、Glisse 液态玻璃桌面端与官方签名插件平台。绕过 TUN 代理干扰，无人值守恢复校园 Wi-Fi 与 Dr.COM 认证。
                </p>
                <div className="hero-cta">
                  <a className="btn-link-wrap" href={RELEASES_URL}>
                    <Button
                      variant="filled"
                      tint="#683ba2"
                      size="lg"
                      className="cta-btn"
                      icon={<Download size={16} />}
                      tabIndex={-1}
                    >
                      下载发行版
                    </Button>
                  </a>
                  <a className="btn-link-wrap" href={REPO_URL}>
                    <Button
                      variant="glass"
                      size="lg"
                      className="cta-btn"
                      icon={<Code2 size={16} />}
                      tabIndex={-1}
                    >
                      查看源码
                    </Button>
                  </a>
                </div>
              </div>
            </div>

            <figure className="hero-frame">
              <img
                src="./assets/hero-studio.jpg"
                alt="运行 Veyrix 的 Windows 笔记本电脑静置在暖雾白工作台上"
                width={1280}
                height={720}
                fetchPriority="high"
                decoding="async"
              />
            </figure>
          </div>
        </section>

        <section id="architecture" className="band">
          <div className="wrap editorial-split">
            <div className="editorial-visual">
              <Glass variant="regular" className="veyrix-glass prism-glass">
                <img
                  src="./assets/signal-prism.jpg"
                  alt="穿透磨砂玻璃屏障的直连光束象征物理网卡硬绑定绕过虚拟网卡"
                  width={1280}
                  height={720}
                  loading="lazy"
                  decoding="async"
                />
              </Glass>
              <p className="visual-note">
                所有外网探针与校园门户请求经目标物理 Wi-Fi 网卡直出，不改写系统代理，也不被 TUN 虚拟网卡劫持。
              </p>
            </div>

            <div>
              <h2 className="section-heading">只解决一件事，把每一道边界做扎实。</h2>

              <div className="pillar-list">
                <article className="pillar">
                  <h3>
                    <Radio size={19} aria-hidden="true" />
                    物理网卡硬绑定与三级 DNS
                  </h3>
                  <p>
                    探测与认证全程使用 <code className="inline-code">IP_UNICAST_IF</code> 与源地址绑定直出物理 Wi-Fi，搭配网卡 UDP:53、去 Fake-IP 系统解析与跨厂商 HTTPS DoH（
                    <code className="inline-code">223.5.5.5</code> 与 <code className="inline-code">1.1.1.1</code>
                    ）。开启 Mihomo 或 nekotun 时仍准确感知真实校园链路。
                  </p>
                </article>

                <article className="pillar">
                  <h3>
                    <Wifi size={19} aria-hidden="true" />
                    智能拉回主网，礼让手机热点
                  </h3>
                  <p>
                    开机停留在 Windows 登录界面即以系统服务运行。系统漂移到其他校内热点时自动拉回主校园 SSID；桌面端可从已保存 Wi-Fi 列表中一键勾选礼让热点（同步写入{' '}
                    <code className="inline-code">ignore_profiles</code>），切回手机热点时主动让权。
                  </p>
                </article>

                <article className="pillar">
                  <h3>
                    <ShieldCheck size={19} aria-hidden="true" />
                    最小暴露凭据与写前安全闸门
                  </h3>
                  <p>
                    凭据仅经 Windows DPAPI 加密写入受保护目录（仅 SYSTEM 与 Administrators 可读），内存中即时零化，绝不写入日志或脱敏诊断包。每次认证先写前落盘，明确拒绝立即安全暂停。
                  </p>
                </article>
              </div>
            </div>
          </div>
        </section>

        <section id="bench" className="band">
          <div className="wrap">
            <div className="bench-head">
              <h2 className="section-heading">校园网异常时，Veyrix 如何决策。</h2>
              <p className="section-sub">
                拖拽或点击液态玻璃分段控制器切换四种真实故障，拨动右侧开关实时观察策略分支变化。
              </p>
            </div>

            <div className="bench-stage">
              <div className="bench-caustic" aria-hidden="true" />
              <div className="bench-content">
                <div className="bench-controls">
                  <div className="bench-segment">
                    <SegmentedControl
                      aria-label="校园网故障场景切换"
                      size="lg"
                      items={SCENARIO_ITEMS}
                      value={scenario}
                      onValueChange={(v) => setScenario(v as ScenarioId)}
                    />
                  </div>
                  <Glass variant="regular" className="bench-switch-pill">
                    <span className="bench-switch-label">允许主动断线恢复</span>
                    <Switch
                      aria-label="允许主动断线恢复"
                      checked={allowDisconnect}
                      onCheckedChange={setAllowDisconnect}
                    />
                  </Glass>
                </div>

                <div
                  key={`${scenario}-${String(allowDisconnect)}`}
                  className="bench-grid"
                  aria-live="polite"
                >
                  <Glass variant="regular" className="veyrix-glass trace-panel">
                    <div className="trace-rail">
                      {activeScenario.nodes.map((node) => (
                        <div className="trace-node" data-tone={node.tone} key={node.title}>
                          <span className="trace-icon">{node.icon}</span>
                          <div>
                            <span className="trace-title">{node.title}</span>
                            <span className="trace-desc">{node.desc}</span>
                          </div>
                          <span className="trace-tag">{node.tag}</span>
                        </div>
                      ))}
                    </div>
                  </Glass>

                  <Glass variant="regular" className="veyrix-glass verdict-panel">
                    <div>
                      <p className="verdict-code">{activeScenario.action}</p>
                      <h3 className="verdict-title">{activeScenario.title}</h3>
                      <p className="verdict-body">{activeScenario.body}</p>
                    </div>
                    <dl className="verdict-kv">
                      <div>
                        <dt>外网分类</dt>
                        <dd>{activeScenario.connectivity}</dd>
                      </div>
                      <div>
                        <dt>门户状态</dt>
                        <dd>{activeScenario.portal}</dd>
                      </div>
                      <div>
                        <dt>安全额度</dt>
                        <dd>{activeScenario.budget}</dd>
                      </div>
                      <div>
                        <dt>响应节奏</dt>
                        <dd>{activeScenario.cadence}</dd>
                      </div>
                    </dl>
                  </Glass>
                </div>
              </div>
            </div>
          </div>
        </section>

        <section id="editions" className="band">
          <div className="wrap">
            <div className="editions-head">
              <h2 className="section-heading">两种形态，共用同一颗 Rust 内核。</h2>
              <p className="section-sub">
                后台服务永不引入 WebView2 或前端运行时。按习惯选择 Glisse 液态玻璃桌面端，或只部署单一原生可执行文件。
              </p>
            </div>

            <div className="editions-stage">
              <Glass variant="regular" interactive className="veyrix-glass edition-glass">
                <div className="edition-header">
                  <div>
                    <h3>桌面客户端与紧凑托盘</h3>
                    <p>Tauri 2 + React + Glisse 独立外壳，日常使用零门槛</p>
                  </div>
                  <span className="edition-badge" aria-hidden="true">
                    <AppWindow size={20} />
                  </span>
                </div>
                <ul className="edition-list">
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>向导式选择主校园 Wi-Fi 与凭据，全程仅需批准一次 UAC。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>关闭窗口后自动回收 WebView2 进程，托盘常驻内存约 2 至 3 MiB。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>只读管道呈现 14 日恢复趋势、守护时间线与结构化活动日志。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>内置官方签名插件市场，ECDSA P-256 本地验签，支持在线安装与拖放 <code className="inline-code">.vxp</code> 验证。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>支持礼让热点一键勾选与一键受控重连，打破假死且不消耗自动额度。</span>
                  </li>
                </ul>
                <div className="artifact-strip">
                  <span>当前用户安装包 / 绿色便携包（v0.4.2）</span>
                  <code>Veyrix_0.4.2_x64-setup.exe</code>
                  <code>veyrix-desktop-portable-x64.zip</code>
                </div>
              </Glass>

              <Glass variant="regular" interactive className="veyrix-glass edition-glass">
                <div className="edition-header">
                  <div>
                    <h3>纯核心 CLI 与 Windows 服务</h3>
                    <p>单一原生可执行文件，零外部运行时依赖</p>
                  </div>
                  <span className="edition-badge" aria-hidden="true">
                    <Terminal size={20} />
                  </span>
                </div>
                <ul className="edition-list">
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>仅依赖 Windows 原生 API，适合极客部署与无人值守远程主机。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>
                      内置只读 <code className="inline-code">diagnose</code>、白名单脱敏导出与{' '}
                      <code className="inline-code">config set</code> 局部改配。
                    </span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>升级前自动采集完整 SCM 快照并备份旧二进制，异常自动回滚。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>GitHub Actions 双独立目录确定性构建，原始 SHA-256 逐字节一致。</span>
                  </li>
                </ul>
                <div className="artifact-strip">
                  <span>独立核心包与统一校验清单（v0.4.2）</span>
                  <code>veyrix-v0.4.2-x86_64-pc-windows-msvc.zip</code>
                  <code>SHA256SUMS.txt</code>
                </div>
              </Glass>
            </div>
          </div>
        </section>

        <section id="plugins" className="band">
          <div className="wrap">
            <div className="plugins-head">
              <div>
                <h2 className="section-heading">官方签名插件，按需扩展桌面能力。</h2>
                <p className="section-sub">
                  插件与核心守护服务完全解耦并运行在独立进程中。桌面端内置 <code className="inline-code">official-v1</code>（ECDSA P-256）信任根，安装前自动校验签名、哈希与权限清单。
                </p>
              </div>
              <a className="btn-link-wrap" href={PLUGINS_REPO_URL}>
                <Button
                  variant="glass"
                  size="md"
                  className="cta-compact"
                  icon={<Puzzle size={15} />}
                  tabIndex={-1}
                >
                  浏览插件仓库
                </Button>
              </a>
            </div>

            <div className="editions-stage">
              <Glass variant="regular" interactive className="veyrix-glass edition-glass">
                <div className="edition-header">
                  <div>
                    <h3>流量监控</h3>
                    <p>按当前登录用户观察 TUN 应用实时流量与异常事件</p>
                  </div>
                  <span className="edition-badge" aria-hidden="true">
                    <Activity size={20} />
                  </span>
                </div>
                <ul className="edition-list">
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>实时概览、应用速率排行、24 小时历史趋势与异常连接记录一目了然。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>只汇总已归属应用，不伪造零值，也不修改任何代理规则。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>同样采用 Glisse 液态玻璃界面，与主应用视觉与交互语言保持一致。</span>
                  </li>
                </ul>
                <div className="artifact-strip">
                  <span>官方签名插件 · official-v1</span>
                  <code>official.traffic-monitor · v1.0.0</code>
                </div>
              </Glass>

              <Glass variant="regular" interactive className="veyrix-glass edition-glass">
                <div className="edition-header">
                  <div>
                    <h3>远程开发启动器</h3>
                    <p>按每日计划在后台可靠唤醒本地远程与开发工具</p>
                  </div>
                  <span className="edition-badge" aria-hidden="true">
                    <Rocket size={20} />
                  </span>
                </div>
                <ul className="edition-list">
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>受监管后台按时间点自动拉起已识别的 UU远程、T3 Code 等授权应用。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>支持自定义液态玻璃时间选择器、随时清除计划或一键立即启动。</span>
                  </li>
                  <li>
                    <Check size={16} aria-hidden="true" />
                    <span>严格最小权限：仅启动已核验本地程序，不登录账号，也不改动网络配置。</span>
                  </li>
                </ul>
                <div className="artifact-strip">
                  <span>官方签名插件 · official-v1</span>
                  <code>official.remote-dev-launcher · v0.1.0</code>
                </div>
              </Glass>
            </div>
          </div>
        </section>

        <section id="deploy" className="band">
          <div className="wrap deploy-grid">
            <div className="deploy-copy">
              <h2 className="section-heading">
                三分钟部署，
                <br />
                断网焦虑交给后台。
              </h2>
              <p>
                所有发行产物均由 GitHub Actions 双独立目录确定性构建，附带统一{' '}
                <code className="inline-code">SHA256SUMS.txt</code> 校验清单与官方插件{' '}
                <code className="inline-code">ECDSA P-256</code> 签名（详见{' '}
                <a className="inline-link" href={SIGNING_URL}>签名与校验说明</a>）。零遥测、零静默更新，配置、加密凭据与 14 日恢复记录全部留在你的本机（详见{' '}
                <a className="inline-link" href={PRIVACY_URL}>隐私声明</a>）。
              </p>
              <div className="hero-cta">
                <a className="btn-link-wrap" href={RELEASES_URL}>
                  <Button
                    variant="filled"
                    tint="#683ba2"
                    size="lg"
                    className="cta-btn"
                    icon={<Download size={16} />}
                    tabIndex={-1}
                  >
                    下载发行版
                  </Button>
                </a>
                <a className="btn-link-wrap" href={DOCS_URL}>
                  <Button
                    variant="glass"
                    size="lg"
                    className="cta-btn"
                    icon={<BookOpen size={16} />}
                    tabIndex={-1}
                  >
                    阅读完整文档
                  </Button>
                </a>
              </div>
            </div>

            <div className="cmd-panel">
              <SegmentedControl
                aria-label="部署命令切换"
                size="md"
                items={CMD_ITEMS}
                value={cmdTab}
                onValueChange={(v) => {
                  setCmdTab(v as CmdId)
                  setCopied(false)
                  setCopyMsg('')
                }}
              />
              <div className="terminal">
                <div className="terminal-bar">
                  <span key={cmdTab} className="terminal-swap">{activeCmd.label}</span>
                  <button
                    className="copy-btn"
                    type="button"
                    data-copied={copied ? 'true' : 'false'}
                    onClick={() => void handleCopy()}
                  >
                    <span key={copied ? 'done' : 'idle'} className="copy-swap">
                      {copied ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
                      {copied ? '已复制' : '复制命令'}
                    </span>
                  </button>
                </div>
                <pre key={cmdTab} className="terminal-swap">
                  <code>{activeCmd.text}</code>
                </pre>
              </div>
              <p className="copy-status" aria-live="polite">
                {copyMsg}
              </p>
            </div>
          </div>
        </section>
      </main>

      <footer className="footer">
        <div className="wrap footer-inner">
          <div className="footer-left">
            <img src={logoSrc} alt="Veyrix" width={22} height={22} />
            <span>Veyrix</span>
            <span>Quietly resilient.</span>
            <span>MIT License</span>
          </div>

          <div className="footer-nav">
            <a href={REPO_URL}>GitHub</a>
            <a href={RELEASES_URL}>Releases</a>
            <a href={PLUGINS_REPO_URL}>官方插件</a>
            <a href={SIGNING_URL}>代码签名</a>
            <a href={PRIVACY_URL}>隐私声明</a>
            <a href={SECURITY_URL}>安全策略</a>
          </div>
        </div>
      </footer>
    </div>
  )
}
