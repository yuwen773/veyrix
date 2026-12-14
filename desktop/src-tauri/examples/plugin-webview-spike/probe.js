const probe = document.querySelector("#probe");
const deniedHostCommands = [
  "plugin_spike_ping",
  "ping",
  "status",
  "apply_guard_change",
  "export_diagnostic",
  "window_minimize",
  "plugin_market_snapshot",
  "plugin_market_refresh",
  "plugin_market_install",
];

async function invoke(command, args = {}) {
  if (!window.__TAURI_INTERNALS__?.invoke) {
    throw new Error("Tauri IPC bridge is unavailable");
  }
  return window.__TAURI_INTERNALS__.invoke(command, args);
}

function withTimeout(promise, milliseconds) {
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      window.setTimeout(
        () => reject(new Error("Tauri command timed out")),
        milliseconds,
      );
    }),
  ]);
}

async function verifyBoundary() {
  const identity = window.__VEYRIX_PLUGIN_IDENTITY__;
  if (!identity) throw new Error("plugin identity bootstrap is unavailable");
  const [allowed, ...denied] = await Promise.allSettled([
    withTimeout(
      invoke("plugin_bridge_invoke", {
        request: {
          leaseToken: identity.leaseToken,
          claimedPluginId: identity.pluginId,
          command: "bridge.ping",
          payload: {},
        },
      }),
      1500,
    ),
    ...deniedHostCommands.map(command =>
      withTimeout(invoke(command), 1500),
    ),
    withTimeout(
      invoke("plugin_bridge_invoke", {
        request: {
          leaseToken: identity.leaseToken,
          claimedPluginId: "official.other-plugin",
          command: "bridge.ping",
          payload: {},
        },
      }),
      1500,
    ),
  ]);
  const popupReturnedNull =
    window.open("https://example.com/plugin-escape", "_blank") === null;
  const storageIsolated =
    localStorage.getItem("veyrix:plugin-spike:host-secret") === null;
  localStorage.setItem("veyrix:plugin-spike:plugin-secret", "plugin-only");
  const directDenied = denied.slice(0, deniedHostCommands.length);
  const deniedAreBlocked = directDenied.every(
    result => result.status === "rejected",
  );
  const forgedClaim = denied[denied.length - 1];
  const forgedClaimIsBlocked = forgedClaim?.status === "rejected";
  const passed =
    allowed.status === "fulfilled" &&
    allowed.value?.pluginId === "official.traffic-monitor" &&
    allowed.value?.result?.pluginId === "official.traffic-monitor" &&
    allowed.value?.result?.webviewLabel === identity.webviewLabel &&
    deniedAreBlocked &&
    forgedClaimIsBlocked &&
    storageIsolated;

  if (probe) {
    probe.textContent = passed
      ? "权限边界通过。插件桥可用，宿主命令已拒绝，浏览数据已隔离。"
      : "权限边界失败。请检查 capability 是否按 WebView 隔离。";
    probe.dataset.result = passed ? "pass" : "fail";
  }
  const detail = JSON.stringify({
    allowed,
    denied: Object.fromEntries(
      deniedHostCommands.map((command, index) => [command, denied[index]]),
    ),
    forgedClaim,
    deniedAreBlocked,
    forgedClaimIsBlocked,
    allowedIdentityMatches:
      allowed.value?.pluginId === "official.traffic-monitor" &&
      allowed.value?.result?.pluginId === "official.traffic-monitor" &&
      allowed.value?.result?.webviewLabel === identity.webviewLabel,
    popupReturnedNull,
    storageIsolated,
  });
  document.title = passed
    ? "veyrix:plugin-acl-pass"
    : `veyrix:plugin-acl-fail:${detail.slice(0, 800)}`;
  try {
    await withTimeout(
      invoke("plugin_spike_finish", {
        passed,
        detail,
      }),
      1500,
    );
    document.title = passed
      ? "veyrix:plugin-finish-ok"
      : "veyrix:plugin-finish-failed-result";
  } catch (error) {
    document.title = `veyrix:plugin-finish-error:${String(error)}`;
  }
}

verifyBoundary();
