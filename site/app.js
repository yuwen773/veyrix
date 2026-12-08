(() => {
  /* Mobile navigation drawer */
  const menuBtn = document.getElementById("menu-btn");
  const mobileNav = document.getElementById("mobile-nav");
  if (menuBtn && mobileNav) {
    menuBtn.addEventListener("click", () => {
      const open = mobileNav.classList.toggle("is-open");
      menuBtn.setAttribute("aria-expanded", String(open));
    });
    mobileNav.querySelectorAll("a").forEach((a) => {
      a.addEventListener("click", () => {
        mobileNav.classList.remove("is-open");
        menuBtn.setAttribute("aria-expanded", "false");
      });
    });
  }

  /* Interactive Self-Healing State Bench (reflects actual Veyrix state machine) */
  const scenarios = {
    online: {
      action: "RecoveryAction::None",
      title: "物理网卡直连在线，与 TUN 代理和平共处",
      text: "外网探针经物理 Wi-Fi 网卡直接发出，绕过 Mihomo 或 nekotun 虚拟网卡。双源 HTTPS robots.txt 正文验证通过后，守护循环保持静默，不触发任何网络改动。",
      connectivity: "Online",
      portal: "LoggedIn",
      budget: "0 / 3（在线 60s 重置）",
      window: "静默巡检",
      rows: [
        { icon: "ph-wifi-high", label: "物理 Wi-Fi 网卡", detail: "已关联主校园 SSID 并持有有效 IPv4", badge: "WifiState::Ready", tone: "ok" },
        { icon: "ph-globe-hemisphere-east", label: "绑网卡双源外网探测", detail: "HTTPS 内容校验通过，绕过系统 TUN 路由", badge: "Online", tone: "ok" },
        { icon: "ph-shield-check", label: "校园门户与安全状态", detail: "认证会话有效，无待决提交与安全暂停", badge: "LoggedIn", tone: "ok" },
      ],
    },
    expired: {
      action: "RecoveryAction::Authenticate",
      title: "公网被网关拦截时，依然立即完成门户重登",
      text: "Dr.COM 认证过期后，公网 DNS 与 223.5.5.5 / 1.1.1.1 均会被校园网关阻断。Veyrix 不会因此停摆：校园域名始终独立走网卡本地 DNS，查明未登录后先写前落盘，再安全提交加密凭据。",
      connectivity: "ConnectivityUnknown",
      portal: "NeedsLogin",
      budget: "写前落盘（上限 3 次）",
      window: "立即认证",
      rows: [
        { icon: "ph-wifi-high", label: "物理 Wi-Fi 网卡", detail: "无线连接正常，外网流量被认证网关拦截", badge: "WifiState::Ready", tone: "ok" },
        { icon: "ph-warning-circle", label: "公网探测与双 IP 存活", detail: "公网 DNS 与公网 IP 均被网关拦截", badge: "ConnectivityUnknown", tone: "warn" },
        { icon: "ph-key", label: "本地校园 DNS 门户探测", detail: "login.csust.edu.cn 返回未登录，触发写前落盘认证", badge: "NeedsLogin -> Auth", tone: "act" },
      ],
    },
    dns: {
      action: "RecoveryAction::None",
      title: "识别为纯 DNS 故障，坚决不误断 Wi-Fi",
      text: "当 TUN 的 WFP 规则拦截 53 端口或上游 DNS 抖动时，域名解析失败但无域名公网 IP 仍有响应。Veyrix 明确将其归类为 DnsFailure，保留主动断线额度，避免破坏正常连接。",
      connectivity: "DnsFailure",
      portal: "LoggedIn",
      budget: "0 / 3（保留额度）",
      window: "清零防误判",
      rows: [
        { icon: "ph-warning-circle", label: "域名解析阶段", detail: "UDP:53 失败后自动退避，切换系统解析与跨厂商 DoH", badge: "DnsError", tone: "warn" },
        { icon: "ph-check-circle", label: "无域名双公网 IP 存活探针", detail: "223.5.5.5 或 1.1.1.1 直接响应，证明数据面活着", badge: "IP 可达", tone: "ok" },
        { icon: "ph-shield-check", label: "策略防误断线闸门", detail: "纯 DNS 异常绝不累计假死窗口，零破坏性动作", badge: "保留连接", tone: "act" },
      ],
    },
    blackhole: {
      action: "RecoveryAction::DisconnectWifi",
      title: "双 IP 与门户共证黑洞，30 秒后受控重连",
      text: "Wi-Fi 显示已连接但数据面彻底无响应时，即便 30 秒内公网 DNS 缓存陆续过期，只要双公网 IP 均确认 TCP 不可达且门户已登录或同样不可达，就会连续累计 30 秒与 3 轮窗口，先落盘额度再断开重连并清空旧缓存。",
      connectivity: "双 IP 均不可达",
      portal: "LoggedIn / 不可达",
      budget: "1 / 3（冷却 120s）",
      window: "30s 且满 3 轮触发",
      rows: [
        { icon: "ph-wifi-slash", label: "外网双探针与双公网 IP", detail: "223.5.5.5 与 1.1.1.1 均确认 TCP 不可达", badge: "IP 均不可达", tone: "warn" },
        { icon: "ph-magnifying-glass", label: "门户侧独立黑洞佐证", detail: "门户报告已登录数据面黑洞，或同关联 IP 不可达", badge: "黑洞已佐证", tone: "warn" },
        { icon: "ph-arrows-clockwise", label: "受控断开并重置客户端", detail: "持久化额度后断开重连主 SSID，立即丢弃旧 DNS 缓存", badge: "DisconnectWifi", tone: "act" },
      ],
    },
  };

  const scenarioBtns = document.querySelectorAll(".scenario-btn");
  const traceContainer = document.getElementById("trace-nodes");
  const verdictAction = document.getElementById("verdict-action");
  const verdictTitle = document.getElementById("verdict-title");
  const verdictText = document.getElementById("verdict-text");
  const kvConn = document.getElementById("kv-conn");
  const kvPortal = document.getElementById("kv-portal");
  const kvBudget = document.getElementById("kv-budget");
  const kvWindow = document.getElementById("kv-window");

  function renderScenario(key) {
    const data = scenarios[key];
    if (!data || !traceContainer) return;

    scenarioBtns.forEach((btn) => {
      btn.setAttribute("aria-selected", String(btn.dataset.scenario === key));
    });

    traceContainer.innerHTML = data.rows
      .map(
        (row) => `
      <div class="trace-row" data-tone="${row.tone}">
        <span class="trace-icon" aria-hidden="true"><i class="ph ${row.icon}"></i></span>
        <div>
          <span class="trace-label">${row.label}</span>
          <span class="trace-detail">${row.detail}</span>
        </div>
        <span class="trace-badge">${row.badge}</span>
      </div>`
      )
      .join("");

    if (verdictAction) verdictAction.textContent = data.action;
    if (verdictTitle) verdictTitle.textContent = data.title;
    if (verdictText) verdictText.textContent = data.text;
    if (kvConn) kvConn.textContent = data.connectivity;
    if (kvPortal) kvPortal.textContent = data.portal;
    if (kvBudget) kvBudget.textContent = data.budget;
    if (kvWindow) kvWindow.textContent = data.window;
  }

  scenarioBtns.forEach((btn) => {
    btn.addEventListener("click", () => {
      if (btn.dataset.scenario) renderScenario(btn.dataset.scenario);
    });
  });

  renderScenario("expired");

  /* Quick Start command switcher */
  const commands = {
    install: {
      label: "PowerShell (管理员终端)",
      text: `& ".\\veyrix.exe" setup
& ".\\veyrix.exe" install
& "C:\\Program Files\\Veyrix\\veyrix.exe" config set --allow-active-disconnect true
& "C:\\Program Files\\Veyrix\\veyrix.exe" status`,
    },
    diagnose: {
      label: "PowerShell (普通终端只读诊断)",
      text: `& "C:\\Program Files\\Veyrix\\veyrix.exe" diagnose
& "C:\\Program Files\\Veyrix\\veyrix.exe" logs -n 50`,
    },
    verify: {
      label: "PowerShell (核验下载哈希)",
      text: `Get-Content SHA256SUMS.txt
Get-FileHash -Algorithm SHA256 ".\\Veyrix_0.4.0-rc.1_x64-setup.exe" | Format-List`,
    },
  };

  let activeCmd = "install";
  const cmdTabs = document.querySelectorAll(".cmd-tab");
  const cmdLabel = document.getElementById("cmd-label");
  const cmdCode = document.getElementById("cmd-code");
  const copyBtn = document.getElementById("copy-btn");
  const copyMsg = document.getElementById("copy-msg");

  function renderCmd(key) {
    const item = commands[key];
    if (!item || !cmdLabel || !cmdCode) return;
    activeCmd = key;
    cmdLabel.textContent = item.label;
    cmdCode.textContent = item.text;
    if (copyMsg) copyMsg.textContent = "";
    cmdTabs.forEach((tab) => {
      tab.setAttribute("aria-selected", String(tab.dataset.cmd === key));
    });
  }

  cmdTabs.forEach((tab) => {
    tab.addEventListener("click", () => {
      if (tab.dataset.cmd) renderCmd(tab.dataset.cmd);
    });
  });

  if (copyBtn) {
    copyBtn.addEventListener("click", async () => {
      const text = commands[activeCmd]?.text ?? "";
      if (!text) return;
      try {
        await navigator.clipboard.writeText(text);
        if (copyMsg) copyMsg.textContent = "命令已复制到剪贴板。";
      } catch {
        if (copyMsg) copyMsg.textContent = "无法自动写入剪贴板，请手动选中上方命令复制。";
      }
    });
  }

  renderCmd("install");
})();
