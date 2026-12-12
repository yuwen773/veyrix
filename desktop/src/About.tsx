import { useCallback, useEffect, useRef, useState } from 'react'
import { ExternalLink, RefreshCw } from 'lucide-react'
import mark from '../../assets/brand/png/mark/logo-iris-64.png'
import { api, type DesktopUpdate, type ProjectLink } from './api'
import { Button, Surface } from './ui/primitives'

const CHECK_INTERVAL = 24 * 60 * 60 * 1000
const ATTEMPT_KEY = 'veyrix-update-attempt'
const RESULT_KEY = 'veyrix-update-result'
const DISMISSED_KEY = 'veyrix-update-dismissed'

type CheckResult = { version: string; checkedAt: number; release: DesktopUpdate | null }
type OpenLink = (link: ProjectLink) => void

function savedResult(version: string): CheckResult | null {
  try {
    const result: CheckResult | null = JSON.parse(localStorage.getItem(RESULT_KEY) ?? 'null')
    return result?.version === version && Number.isFinite(result.checkedAt) ? result : null
  } catch { return null }
}

export function useDesktopUpdate() {
  const [version, setVersion] = useState<string | null>(null)
  const [versionFailed, setVersionFailed] = useState(false)
  const [result, setResult] = useState<CheckResult | null>(null)
  const [failed, setFailed] = useState(false)
  const [checking, setChecking] = useState(false)
  const [dismissed, setDismissed] = useState(() => localStorage.getItem(DISMISSED_KEY))
  const pending = useRef(false)

  useEffect(() => {
    void api.desktopVersion().then(current => {
      setResult(savedResult(current))
      setVersion(current)
    }).catch(() => setVersionFailed(true))
  }, [])

  const check = useCallback(async (manual: boolean) => {
    if (!version || pending.current) return
    pending.current = true
    async function runCheck(current: string) {
      const now = Date.now()
      const lastAttempt = Number(localStorage.getItem(ATTEMPT_KEY))
      if (!manual && lastAttempt > 0 && now >= lastAttempt && now - lastAttempt < CHECK_INTERVAL) {
        setResult(savedResult(current))
        return
      }
      localStorage.setItem(ATTEMPT_KEY, String(now))
      setChecking(true)
      setFailed(false)
      const release = await api.checkDesktopUpdate()
      const next = { version: current, checkedAt: Date.now(), release }
      localStorage.setItem(RESULT_KEY, JSON.stringify(next))
      setResult(next)
    }

    try {
      if (navigator.locks) {
        await navigator.locks.request('veyrix-update-check', () => runCheck(version))
      } else {
        await runCheck(version)
      }
    } catch {
      setFailed(true)
    } finally {
      pending.current = false
      setChecking(false)
    }
  }, [version])

  useEffect(() => {
    if (!version) return
    const autoCheck = () => { void check(false) }
    autoCheck()
    window.addEventListener('focus', autoCheck)
    return () => window.removeEventListener('focus', autoCheck)
  }, [version, check])

  const release = result?.release ?? null
  return {
    version, versionFailed, release, checking, failed, checkedAt: result?.checkedAt,
    showNotice: Boolean(release && release.tag !== dismissed),
    checkNow: () => { void check(true) },
    dismiss: () => {
      if (!release) return
      localStorage.setItem(DISMISSED_KEY, release.tag)
      setDismissed(release.tag)
    },
  }
}

const PROJECT_LINKS = [
  ['repository', 'GitHub 仓库'], ['changelog', '更新日志'], ['issues', '问题反馈'],
] as const

export function About({ update, openLink }: { update: ReturnType<typeof useDesktopUpdate>; openLink: OpenLink }) {
  const { version, versionFailed, release, checkedAt, checking, failed, checkNow } = update
  const releaseMessage = release ? `发现${release.prerelease ? '预览版' : '新版本'} ${release.version}` : ''
  const message = checking ? '正在检查更新…'
    : failed ? '暂时无法检查更新，请稍后重试'
      : releaseMessage || (checkedAt ? '当前已是最新版本' : '尚未检查更新')

  return (
    <Surface className="content-card settings-card">
      <h2>关于 Veyrix</h2>
      <div className="setting-row about-row">
        <div className="about-identity">
          <img src={mark} width="36" height="36" alt="" />
          <div><strong>Veyrix</strong><small>{version ? `当前版本 ${version}${version.split('+')[0].includes('-') ? ' · 预览版' : ''}`
            : versionFailed ? '无法读取当前版本' : '正在读取版本…'}</small></div>
        </div>
      </div>
      <div className="setting-row about-row">
        <div role="status">
          <strong key={message} className="status-swap">{message}</strong>
          {checkedAt && <small>上次成功检查 {new Date(checkedAt).toLocaleString('zh-CN')}</small>}
        </div>
        <div className="about-actions">
          <Button size="sm" icon={<RefreshCw size={14} />} loading={checking} disabled={!version || checking} onClick={checkNow}>检查更新</Button>
          {release && <Button size="sm" variant="filled" icon={<ExternalLink size={14} />} onClick={() => openLink({ release: release.tag })}>前往下载</Button>}
        </div>
      </div>
      <div className="setting-row about-actions about-links">
        {PROJECT_LINKS.map(([link, label]) => (
          <Button key={link} size="sm" icon={<ExternalLink size={14} />} onClick={() => openLink(link)}>{label}</Button>
        ))}
      </div>
    </Surface>
  )
}
