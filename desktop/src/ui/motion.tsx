import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { AlertCircle, CheckCircle2, Info, X } from 'lucide-react'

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

export type NoticeTone = 'good' | 'warning' | 'info'

export function inferNoticeTone(message: string): NoticeTone {
  if (!message) return 'info'
  if (/(已完成|已导出|已请求|已保存|已复制|已解除|已恢复)/.test(message)) return 'good'
  if (/(失败|取消|冲突|待确认|超时|拒绝|不可用|未通过|未能|无效|无法|异常|暂停)/.test(message)) return 'warning'
  return 'info'
}

export function StatusBanner({ message, onDismiss, action }: {
  message: string
  onDismiss?: () => void
  action?: ReactNode
}) {
  const [rendered, setRendered] = useState(message)
  useEffect(() => {
    if (message) setRendered(message)
  }, [message])

  const open = Boolean(message)
  const tone = inferNoticeTone(rendered)
  const Icon = tone === 'good' ? CheckCircle2 : tone === 'warning' ? AlertCircle : Info

  return (
    <SmoothCollapse open={open} className="notice-collapse">
      <div className={`notice notice-${tone}`} role="status" aria-live="polite">
        <Icon size={15} aria-hidden="true" className="notice-icon" />
        <span className="notice-text">{rendered}</span>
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
      const shouldAnimate = hasPlaced.current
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
