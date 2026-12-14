localStorage.setItem("veyrix:plugin-spike:host-secret", "host-only");

void (async () => {
  try {
    await window.__TAURI_INTERNALS__.invoke("plugin_bridge_invoke", {
      request: {
        leaseToken: "00".repeat(32),
        claimedPluginId: "official.traffic-monitor",
        command: "bridge.ping",
        payload: {},
      },
    });
    document.title = "veyrix:host-bridge-exposed";
  } catch (error) {
    document.title = String(error).includes("not allowed")
      ? "veyrix:host-storage-ready"
      : "veyrix:host-bridge-error";
  }
})();
