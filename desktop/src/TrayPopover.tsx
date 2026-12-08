import { useCallback, useEffect, useRef, useState } from 'react'
import { listen } from '@tauri-apps/api/event'
import { Check, Pause, Play, Power, RefreshCw, Shield } from 'lucide-react'
import { api } from './api'
import { resultText, statusState, type GuardStatus } from './model'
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
    try { setStatus(await api.status()) } catch { setStatus(null) }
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
      } else if (code === 'unavailable' && status?.service_state === 'Running') {
        flash('需升级后台服务至 v0.4')
      } else if (code === 'refused' && status?.snapshot?.direct_online) {
        flash('当前已在线，无需重连')
      } else {
        flash(resultText[code] ?? '重连暂不可用')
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

  const signal = statusState(status)
  const snapshot = status?.snapshot ?? null
  const canReconnect = status?.service_state === 'Running' && !snapshot?.paused_reason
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
            <strong>{signal.name}</strong>
          </span>
          <span className="tray-wifi-name" title={snapshot?.wifi_profile || undefined}>
            {hint || snapshot?.wifi_profile || '未配置'}
          </span>
        </div>

        <div className="tray-menu-group" role="menu" aria-label="托盘快捷菜单">
          <button type="button" role="menuitem" className="tray-menu-item" onClick={() => { void api.trayOpenPage('overview') }}>
            <Shield size={15} aria-hidden="true" />
            <span>打开 Veyrix</span>
          </button>

          <button
            type="button"
            role="menuitem"
            className={`tray-menu-item${reconnected ? ' is-done' : ''}`}
            disabled={!canReconnect || reconnecting || toggling}
            onClick={() => { void handleReconnect() }}
          >
            {reconnected ? (
              <Check size={15} className="symbol-pop" aria-hidden="true" />
            ) : (
              <RefreshCw size={15} className={reconnecting ? 'spin-icon' : ''} aria-hidden="true" />
            )}
            <span>{reconnected ? '已请求重连' : '立即重连'}</span>
          </button>

          <button
            type="button"
            role="menuitem"
            className="tray-menu-item"
            disabled={!canToggleGuard || toggling || reconnecting}
            onClick={() => { void handleToggleGuard() }}
          >
            {isGuardEnabled ? <Pause size={15} aria-hidden="true" /> : <Play size={15} aria-hidden="true" />}
            <span>{isGuardEnabled ? '暂停守护' : '恢复守护'}</span>
          </button>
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
