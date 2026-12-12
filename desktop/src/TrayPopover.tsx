import { useCallback, useEffect, useRef, useState } from 'react'
import { listen } from '@tauri-apps/api/event'
import { Check, Pause, Play, Power, RefreshCw, Shield } from 'lucide-react'
import { api } from './api'
import { canReconnect, reconnectText, resultText, statusState, type GuardStatus } from './model'
import { Surface } from './ui/primitives'

function applySavedPreferences() {
  const theme = localStorage.getItem('veyrix-theme') ?? 'system'
  document.documentElement.dataset.theme = theme
  const savedReduced = localStorage.getItem('veyrix-reduced')
  const reduced = savedReduced === null
    ? matchMedia('(prefers-reduced-transparency: reduce)').matches
    : savedReduced === 'true'
  if (reduced) document.documentElement.setAttribute('data-glisse-refraction', 'off')
  else document.documentElement.removeAttribute('data-glisse-refraction')
}

export default function TrayPopover() {
  const [status, setStatus] = useState<GuardStatus | null>(null)
  const [coreError, setCoreError] = useState(false)
  const [reconnecting, setReconnecting] = useState(false)
  const [reconnected, setReconnected] = useState(false)
  const [toggling, setToggling] = useState(false)
  const [hint, setHint] = useState('')
  const hintTimer = useRef<number | null>(null)

  const flash = useCallback((text: string) => {
    setHint(text)
    if (hintTimer.current) clearTimeout(hintTimer.current)
    hintTimer.current = window.setTimeout(() => setHint(''), 2200)
  }, [])

  const refresh = useCallback(async () => {
    applySavedPreferences()
    try { setStatus(await api.status()); setCoreError(false) } catch { setStatus(null); setCoreError(true) }
  }, [])

  useEffect(() => {
    document.body.classList.add('tray-mode')
    void refresh()

    let stopRefresh: undefined | (() => void)
    let stopPrefs: undefined | (() => void)
    let cancelled = false

    void listen('tray-refresh', () => {
      setReconnected(false)
      setHint('')
      void refresh()
    }).then(unlisten => {
      if (cancelled) unlisten()
      else stopRefresh = unlisten
    }).catch(() => undefined)

    void listen<{ theme: string; reduced: boolean }>('veyrix-prefs-changed', event => {
      document.documentElement.dataset.theme = event.payload.theme
      if (event.payload.reduced) document.documentElement.setAttribute('data-glisse-refraction', 'off')
      else document.documentElement.removeAttribute('data-glisse-refraction')
    }).then(unlisten => {
      if (cancelled) unlisten()
      else stopPrefs = unlisten
    }).catch(() => undefined)

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        void api.trayHide().catch(() => undefined)
      }
    }
    const onStorage = () => applySavedPreferences()
    window.addEventListener('keydown', onKeyDown)
    window.addEventListener('storage', onStorage)

    return () => {
      cancelled = true
      stopRefresh?.()
      stopPrefs?.()
      window.removeEventListener('keydown', onKeyDown)
      window.removeEventListener('storage', onStorage)
      if (hintTimer.current) clearTimeout(hintTimer.current)
      document.body.classList.remove('tray-mode')
    }
  }, [refresh])

  async function handleReconnect() {
    if (reconnecting || toggling) return
    setReconnecting(true)
    setReconnected(false)
    try {
      const code = await api.reconnect()
      if (code === 'issued') {
        setReconnected(true)
        window.setTimeout(() => setReconnected(false), 1800)
      } else {
        flash(reconnectText(code, status))
      }
    } catch {
      flash('重连接口暂不可用')
    } finally {
      setReconnecting(false)
      void refresh()
    }
  }

  async function handleToggleGuard() {
    if (toggling || reconnecting) return
    setToggling(true)
    try {
      const code = await api.trayToggleGuard()
      if (code !== 'applied') flash(resultText[code] ?? '切换未完成')
    } catch {
      flash('无法切换守护状态')
    } finally {
      setToggling(false)
      void refresh()
    }
  }

  const signal = statusState(status, Date.now(), coreError)
  const snapshot = status?.snapshot ?? null
  const showReconnect = canReconnect(status)
  const isGuardEnabled = snapshot?.enabled ?? true
  const canToggleGuard = status?.service_state === 'Running' && snapshot !== null

  return (
    <div className="tray-stage">
      <div className="tray-backdrop" data-glisse-backdrop aria-hidden="true">
        <div className="tray-light" />
      </div>
      <Surface className="tray-card">
        <div className="tray-status-bar">
          <span className="tray-status-left">
            <i className={`dot ${signal.tone}`} aria-hidden="true" />
            <strong key={signal.name} className="status-swap">{signal.name}</strong>
          </span>
          <span className="tray-wifi-name" title={snapshot?.wifi_profile || undefined}>
            <span key={hint || snapshot?.wifi_profile || '未配置'} className="status-swap">{hint || snapshot?.wifi_profile || '未配置'}</span>
          </span>
        </div>

        <div className="tray-menu-group" role="menu" aria-label="托盘快捷菜单">
          <button type="button" role="menuitem" className="tray-menu-item" onClick={() => { void api.trayOpenPage('overview') }}>
            <Shield size={15} aria-hidden="true" />
            <span>打开 Veyrix</span>
          </button>

          {showReconnect && (
            <button
              type="button"
              role="menuitem"
              className={`tray-menu-item${reconnected ? ' is-done' : ''}`}
              disabled={reconnecting || toggling}
              onClick={() => { void handleReconnect() }}
            >
              {reconnected ? (
                <Check size={15} className="symbol-pop" aria-hidden="true" />
              ) : (
                <RefreshCw size={15} className={reconnecting ? 'spin-icon' : ''} aria-hidden="true" />
              )}
              <span key={reconnected ? 'done' : 'idle'} className="status-swap">{reconnected ? '已请求重连' : '立即重连'}</span>
            </button>
          )}

          {canToggleGuard && (
            <button
              type="button"
              role="menuitem"
              className="tray-menu-item"
              disabled={toggling || reconnecting}
              onClick={() => { void handleToggleGuard() }}
            >
              <span key={isGuardEnabled ? 'on' : 'off'} className="symbol-pop" aria-hidden="true">
                {isGuardEnabled ? <Pause size={15} /> : <Play size={15} />}
              </span>
              <span>{isGuardEnabled ? '暂停自动守护' : '恢复自动守护'}</span>
            </button>
          )}
        </div>

        <div className="tray-menu-footer">
          <button type="button" role="menuitem" className="tray-menu-item is-danger" onClick={() => { void api.trayQuit() }}>
            <Power size={15} aria-hidden="true" />
            <span>退出托盘</span>
            <small>服务继续运行</small>
          </button>
        </div>
      </Surface>
    </div>
  )
}
