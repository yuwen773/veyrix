import { invoke } from '@tauri-apps/api/core'

if (import.meta.env.MODE === 'csp-spike') {
  let ipcBlocked = false
  document.addEventListener('securitypolicyviolation', event => {
    if (event.effectiveDirective === 'connect-src') ipcBlocked = true
  })
  const pong = await invoke('ping')
  await new Promise(resolve => setTimeout(resolve, 150))
  if (pong === 'pong') document.title = ipcBlocked ? 'veyrix:ipc-fallback' : 'veyrix:ipc-allowed'
} else {
  await import('./app')
}
