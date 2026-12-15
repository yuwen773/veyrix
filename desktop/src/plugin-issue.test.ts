import { describe, expect, it } from 'vitest'
import { pluginCommandMessage, pluginIssueMessage } from './plugin-issue'

describe('plugin issue messages', () => {
  it('maps stable issue codes to user-facing copy', () => {
    expect(pluginIssueMessage({ code: 'plugin_catalog_cache_empty' })).toBe('尚未缓存官方插件目录。')
    expect(pluginIssueMessage({ code: 'plugin_version_blocked' })).toBe('此版本已被紧急停用。')
  })

  it('keeps the plugin id and hides raw detail for unknown codes', () => {
    expect(
      pluginIssueMessage({
        code: 'plugin_worker_start_failed',
        pluginId: 'official.traffic-monitor',
        detail: 'pipe unavailable',
      }),
    ).toBe('official.traffic-monitor：插件 Worker 启动失败。')
    expect(pluginIssueMessage({ code: 'custom_failure', detail: 'worker crashed with C:\\secret\\path' })).toBe(
      '插件操作失败，请重试。',
    )
    expect(pluginIssueMessage({ code: 'plugin_error', detail: 'plugin catalog download failed: timeout' })).toBe(
      '插件操作失败，请重试。',
    )
  })

  it('maps command errors by exact code or code prefix, never by substring', () => {
    expect(pluginCommandMessage('plugin_market_operation_busy')).toBe(
      '插件市场正在处理其他操作，请稍后重试。',
    )
    expect(pluginCommandMessage('plugin_catalog_download_failed: timeout')).toBe(
      '官方插件目录下载失败，请检查网络后重试。',
    )
    expect(pluginCommandMessage('plugin catalog download failed: timeout')).toBe(
      '官方插件目录下载失败，请检查网络后重试。',
    )
    expect(pluginCommandMessage('prefix plugin_market_operation_busy suffix')).toBe('插件操作失败，请重试。')
    expect(pluginCommandMessage('some unexpected english io error at C:\\path')).toBe('插件操作失败，请重试。')
    expect(pluginCommandMessage('无法打开文件选择对话框')).toBe('无法打开文件选择对话框')
  })
})
