const port = process.argv[2] ?? '9223'
const targetKind = process.argv[3] ?? 'plugin'
const action = process.argv[4] ?? 'inspect'
const detail = process.argv[5] ?? ''
const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json()
const target = targets.find(value => {
  if (targetKind === 'main') return value.url?.includes('tauri.localhost')
  if (targetKind === 'plugin') {
    return value.url?.includes('/plugin/official.traffic-monitor/')
  }
  return value.id === targetKind
})
if (!target) {
  throw new Error(
    `No ${targetKind} WebView2 target is available: ${targets.map(value => value.url).join(', ')}`,
  )
}

const websocket = new WebSocket(target.webSocketDebuggerUrl)
await new Promise((resolve, reject) => {
  websocket.onopen = resolve
  websocket.onerror = reject
})

let nextId = 0
const pending = new Map()
const events = []
websocket.onmessage = event => {
  const message = JSON.parse(event.data)
  const resolve = pending.get(message.id)
  if (resolve) {
    pending.delete(message.id)
    resolve(message)
  } else if (
    message.method === 'Runtime.consoleAPICalled' ||
    message.method === 'Runtime.exceptionThrown' ||
    message.method === 'Log.entryAdded'
  ) {
    events.push(message)
  }
}

function send(method, params = {}) {
  return new Promise(resolve => {
    const id = ++nextId
    pending.set(id, resolve)
    websocket.send(JSON.stringify({ id, method, params }))
  })
}

function invokeExpression(command, args = {}) {
  return `Promise.race([
    window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(args)})
      .then(value => ({ ok: true, value }), error => ({ ok: false, error: String(error) })),
    new Promise(resolve => setTimeout(() => resolve({ ok: false, error: 'probe timeout' }), 3000)),
  ])`
}

function bridgeExpression(command, payload = {}) {
  return `Promise.race([
    (() => {
      const identity = window.__VEYRIX_PLUGIN_IDENTITY__
      if (!identity) return Promise.reject(new Error('missing plugin identity'))
      return window.__TAURI_INTERNALS__.invoke('plugin_bridge_invoke', {
        request: {
          leaseToken: identity.leaseToken,
          claimedPluginId: identity.pluginId,
          command: ${JSON.stringify(command)},
          payload: ${JSON.stringify(payload)},
        },
      })
    })().then(value => ({ ok: true, value }), error => ({ ok: false, error: String(error) })),
    new Promise(resolve => setTimeout(() => resolve({ ok: false, error: 'probe timeout' }), 3000)),
  ])`
}

function clickButtonExpression(label) {
  return `(() => {
    const label = ${JSON.stringify(label)}
    const button = [...document.querySelectorAll('button')].find(
      value => value.textContent?.trim() === label,
    )
    if (!button) {
      return {
        clicked: false,
        error: 'button not found',
        buttons: [...document.querySelectorAll('button')].map(value =>
          value.textContent?.trim(),
        ),
      }
    }
    button.click()
    return { clicked: true, label, disabled: button.disabled }
  })()`
}

const expressions = {
  identity: `window.__VEYRIX_PLUGIN_IDENTITY__ ?? null`,
  uiState: `({
    text: document.body?.innerText,
    buttons: [...document.querySelectorAll('button')].map(value => ({
      text: value.textContent?.trim(),
      disabled: value.disabled,
    })),
    pluginTargetsPresent: document.body?.innerText?.includes('official.traffic-monitor') ?? false,
  })`,
  clickButton: clickButtonExpression(detail),
  toggleConfirmData: `(() => {
    const checkbox = document.querySelector('.plugin-confirm input[type="checkbox"]')
    if (!checkbox) return { toggled: false, error: 'uninstall data checkbox not found' }
    checkbox.click()
    return { toggled: true, checked: checkbox.checked }
  })()`,
  internals: `({
    keys: Object.keys(window.__TAURI_INTERNALS__ ?? {}),
    label: window.__TAURI_INTERNALS__?.metadata?.currentWebview?.label,
    windowLabel: window.__TAURI_INTERNALS__?.metadata?.currentWindow?.label,
    invokeType: typeof window.__TAURI_INTERNALS__?.invoke,
    ipcType: typeof window.__TAURI_INTERNALS__?.ipc,
    ipcPresent: 'ipc' in (window.__TAURI_INTERNALS__ ?? {}),
    transformType: typeof window.__TAURI_INTERNALS__?.transformCallback,
    convertType: typeof window.__TAURI_INTERNALS__?.convertFileSrc,
    invokeSource: String(window.__TAURI_INTERNALS__?.invoke).slice(0, 1200),
    ipcSource: String(window.__TAURI_INTERNALS__?.ipc).slice(0, 1600),
    postMessageSource: String(window.__TAURI_INTERNALS__?.postMessage).slice(0, 1600),
  })`,
  ping: invokeExpression('ping'),
  status: invokeExpression('status'),
  plugins: invokeExpression('plugin_manager_list'),
  install: invokeExpression('plugin_manager_install_local', {
    packagePath: detail,
    enable: true,
  }),
  installDisabled: invokeExpression('plugin_manager_install_local', {
    packagePath: detail,
    enable: false,
  }),
  disable: invokeExpression('plugin_manager_set_enabled', {
    pluginId: 'official.traffic-monitor',
    enabled: false,
  }),
  enable: invokeExpression('plugin_manager_set_enabled', {
    pluginId: 'official.traffic-monitor',
    enabled: true,
  }),
  rollback: invokeExpression('plugin_manager_rollback', {
    pluginId: 'official.traffic-monitor',
  }),
  uninstallKeepData: invokeExpression('plugin_manager_uninstall', {
    pluginId: 'official.traffic-monitor',
    deleteData: false,
  }),
  uninstallDeleteData: invokeExpression('plugin_manager_uninstall', {
    pluginId: 'official.traffic-monitor',
    deleteData: true,
  }),
  openView: invokeExpression('plugin_view_open', {
    pluginId: 'official.traffic-monitor',
    bounds: { x: 240, y: 36, width: 700, height: 620 },
  }),
  closeView: invokeExpression('plugin_view_close', {
    pluginId: 'official.traffic-monitor',
  }),
  configureThreshold: bridgeExpression('traffic.configure', {
    threshold: Number(detail),
    clear: false,
  }),
  bridgePing: bridgeExpression('bridge.ping'),
  health: bridgeExpression('worker.health'),
  snapshot: bridgeExpression('traffic.snapshot'),
}
if (action === 'reload') {
  await send('Runtime.enable')
  await send('Log.enable')
  await send('Page.enable')
  await send('Page.reload', { ignoreCache: true })
  await new Promise(resolve => setTimeout(resolve, 10000))
  console.log(JSON.stringify(events, null, 2))
  websocket.close()
  process.exit(0)
}

const expression = expressions[action] ?? `({
  readyState: document.readyState,
  title: document.title,
  url: location.href,
  text: document.body?.innerText,
  scripts: [...document.scripts].map(script => script.src),
  resources: performance.getEntriesByType('resource').map(entry => ({
    name: entry.name,
    duration: entry.duration,
    transferSize: entry.transferSize,
  })),
  tauri: typeof window.__TAURI_INTERNALS__,
  waiting: Boolean(document.querySelector('.waiting-shell')),
  appFrame: Boolean(document.querySelector('.app-frame')),
  bodyClasses: document.body?.className,
})`
const result = await send('Runtime.evaluate', {
  expression,
  returnByValue: true,
  awaitPromise: true,
})
if (result.result.exceptionDetails) {
  throw new Error(result.result.exceptionDetails.text)
}
console.log(JSON.stringify(result.result.result.value, null, 2))
websocket.close()
