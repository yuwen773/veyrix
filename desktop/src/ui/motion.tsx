import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { AlertCircle, CheckCircle2, Info, X } from 'lucide-react'
import type { NoticeTone } from '../model'

export function SmoothCollapse({ open, className = '', children }: {
  open: boolean
  className?: string
  children: ReactNode
}) {
  return (
    <div className={`collapse-shell${className ? ` ${className}` : ''}`} data-open={open ? 'true' : 'false'} aria-hidden={!open}>
      <div className="collapse-inner" inert={!open || undefined}>
        {children}
      </div>
    </div>
  )
}

export type { NoticeTone }

export function inferNoticeTone(message: string): NoticeTone {
  if (!message) return 'info'
  if (/(已完成|已导出|已请求|已保存|已复制|已解除|已恢复)/.test(message)) return 'good'
  if (/(失败|取消|冲突|待确认|超时|拒绝|不可用|未通过|未能|无效|无法|异常|暂停)/.test(message)) return 'warning'
  return 'info'
}

export function StatusBanner({ message, tone, onDismiss, action }: {
  message: string
  tone?: NoticeTone
  onDismiss?: () => void
  action?: ReactNode
}) {
  const [rendered, setRendered] = useState(message)
  useEffect(() => {
    if (message) setRendered(message)
  }, [message])

  const open = Boolean(message)
  const resolvedTone = tone ?? inferNoticeTone(rendered)
  const Icon = resolvedTone === 'good' ? CheckCircle2 : resolvedTone === 'warning' ? AlertCircle : Info

  return (
    <SmoothCollapse open={open} className="notice-collapse">
      <div className={`notice notice-${resolvedTone}`} role="status" aria-live="polite">
        <span key={resolvedTone} className="notice-icon-swap" aria-hidden="true">
          <Icon size={15} />
        </span>
        <span key={rendered} className="notice-text status-swap">{rendered}</span>
        {open && action}
        {onDismiss && open && (
          <button type="button" className="notice-close" aria-label="关闭提示" onClick={onDismiss}>
            <X size={13} aria-hidden="true" />
          </button>
        )}
      </div>
    </SmoothCollapse>
  )
}

export function useActivePill(activeKey: string | null) {
  const containerRef = useRef<HTMLDivElement>(null)
  const [pill, setPill] = useState<{ top: number; height: number; visible: boolean; animate: boolean }>({
    top: 0,
    height: 0,
    visible: false,
    animate: false,
  })
  const hasPlaced = useRef(false)
  const lastKey = useRef<string | null>(undefined)

  useLayoutEffect(() => {
    const container = containerRef.current
    if (!container) return

    const measure = () => {
      if (!activeKey) {
        setPill(current => ({ ...current, visible: false, animate: hasPlaced.current }))
        return
      }
      const target = container.querySelector<HTMLElement>(`[data-nav-key="${activeKey}"]`)
      if (!target) {
        setPill(current => ({ ...current, visible: false, animate: hasPlaced.current }))
        return
      }
      const containerRect = container.getBoundingClientRect()
      const targetRect = target.getBoundingClientRect()
      const top = Math.round((targetRect.top - containerRect.top) * 10) / 10
      const height = Math.round(targetRect.height * 10) / 10
      // 只有导航项真的换了才播弹簧；窗口缩放、字体加载引起的位移直接跟手，
      // 不让 pill 在缩放时拖着追、显得迟钝。
      const keyChanged = lastKey.current !== activeKey
      lastKey.current = activeKey
      const shouldAnimate = hasPlaced.current && keyChanged
      hasPlaced.current = true
      setPill({ top, height, visible: true, animate: shouldAnimate })
    }

    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(container)
    return () => observer.disconnect()
  }, [activeKey])

  return { containerRef, pill }
}
