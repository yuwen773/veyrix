import type { PluginIssue } from './api'

const pluginIssueMessages: Record<string, string> = {
  plugin_trust_key_missing: '当前构建未配置官方插件信任公钥，无法检查或安装市场插件。',
  plugin_catalog_cache_empty: '尚未缓存官方插件目录。',
  plugin_market_refresh_busy: '插件市场正在刷新，请稍后重试。',
  plugin_market_operation_busy: '插件市场正在处理其他操作，请稍后重试。',
  plugin_catalog_changed_during_download: '官方插件目录在下载期间已更新，请重试。',
  plugin_package_cache_invalid: '插件包缓存无效，请重试。',
  plugin_catalog_security_floor_corrupt: '插件目录安全基线损坏，已阻止自动修复。',
  plugin_catalog_download_failed: '官方插件目录下载失败，请检查网络后重试。',
  plugin_catalog_verification_failed: '官方插件目录校验失败。',
  plugin_catalog_cache_verification_failed: '本机插件目录缓存校验失败，已保留上次有效目录。',
  plugin_catalog_cache_unavailable: '本机插件目录缓存不可用。',
  plugin_catalog_repair_failed: '插件目录缓存修复失败。',
  plugin_catalog_commit_failed: '插件目录缓存提交失败。',
  plugin_catalog_policy_publish_failed: '插件目录策略保存失败。',
  plugin_market_cache_failed: '插件市场缓存失败。',
  plugin_package_download_failed: '插件包下载失败，请检查网络后重试。',
  plugin_download_dir_unavailable: '插件下载目录不可用。',
  plugin_download_file_unavailable: '插件下载文件不可用。',
  plugin_catalog_recovery_baseline_required: '本机插件目录缺少可信恢复基线，请重新检查更新。',
  plugin_catalog_missing_legacy_floor: '旧版插件目录安全基线缺失。',
  plugin_catalog_weaker_legacy_policy: '插件目录策略弱于历史安全基线。',
  plugin_catalog_replay: '插件目录序号回退，已拒绝。',
  plugin_catalog_sequence_conflict: '插件目录序号冲突，已拒绝。',
  plugin_catalog_wrong_schema: '插件目录协议版本不匹配。',
  plugin_catalog_v2_refresh_required: '需要刷新插件目录到 V2 通道。',
  plugin_catalog_marker_corrupt: '插件目录初始化标记损坏。',
  plugin_catalog_marker_unavailable: '插件目录初始化标记不可用。',
  plugin_catalog_security_floor_unavailable: '插件目录安全基线不可用。',
  plugin_catalog_security_floor_write_failed: '插件目录安全基线保存失败。',
  plugin_catalog_marker_write_failed: '插件目录初始化标记保存失败。',
  plugin_catalog_policy_plugin_missing: '插件目录策略缺少必要条目。',
  plugin_catalog_policy_snapshot_mismatch: '插件目录策略与签名内容不一致。',
  catalog_policy_unavailable: '插件目录策略不可用，已按失败关闭处理。',
  plugin_version_blocked: '此版本已被紧急停用。',
  plugin_version_below_minimum: '低于允许的最低版本。',
  plugin_installed_version_invalid: '已安装插件的版本无效。',
  plugin_lifecycle_projection_failed: '插件生命周期状态投影失败。',
  plugin_ui_activation_failed: '插件页面资源发布失败。',
  plugin_worker_start_failed: '插件 Worker 启动失败。',
  plugin_list_unavailable: '无法读取本机插件状态。',
  plugin_catalog_recovery_checkpoint_quarantine_failed: '插件目录恢复检查点隔离失败。',
  plugin_market_version_invalid: '插件版本号无效。',
  plugin_error: '插件操作失败，请重试。',
  // 文件选择对话框的已知中文错误（后端原文即用户文案，安全直出）。
  无法打开文件选择对话框: '无法打开文件选择对话框',
  无法初始化系统文件选择对话框: '无法初始化系统文件选择对话框',
  无法配置系统文件选择对话框: '无法配置系统文件选择对话框',
  无法读取所选插件包: '无法读取所选插件包',
  无法读取所选文件路径: '无法读取所选文件路径',
  所选文件路径包含无效字符: '所选文件路径包含无效字符',
  打开文件选择器失败: '打开文件选择器失败',
}

const genericPluginError = '插件操作失败，请重试。'

/** 后端英文错误前缀（与 Rust `plugin_issue::from_message` 的 MESSAGE_CODES 对齐）。 */
const englishPrefixMessages: [string, string][] = [
  ['plugin catalog download failed', 'plugin_catalog_download_failed'],
  ['plugin catalog verification failed', 'plugin_catalog_verification_failed'],
  ['plugin catalog cache failed verification', 'plugin_catalog_cache_verification_failed'],
  ['plugin catalog cache is unavailable', 'plugin_catalog_cache_unavailable'],
  ['plugin catalog could not be repaired', 'plugin_catalog_repair_failed'],
  ['plugin catalog could not be committed', 'plugin_catalog_commit_failed'],
  ['plugin catalog policy could not be published', 'plugin_catalog_policy_publish_failed'],
  ['plugin market cache failed', 'plugin_market_cache_failed'],
  ['plugin package download failed', 'plugin_package_download_failed'],
  ['plugin download directory is unavailable', 'plugin_download_dir_unavailable'],
  ['plugin download file is unavailable', 'plugin_download_file_unavailable'],
  ['no trusted plugin catalog signing key is configured', 'plugin_trust_key_missing'],
  ['no trusted official plugin signing key is configured', 'plugin_trust_key_missing'],
  ['no trusted plugin catalog signing key', 'plugin_trust_key_missing'],
  ['no trusted official plugin signing key', 'plugin_trust_key_missing'],
]

export function pluginIssueMessage(issue: PluginIssue): string {
  const text = pluginIssueMessages[issue.code] ?? genericPluginError
  return issue.pluginId ? `${issue.pluginId}：${text}` : text
}

export function pluginCommandMessage(value: string): string {
  const trimmed = value.trim()
  const exact = pluginIssueMessages[trimmed]
  if (exact) return exact
  // `"code: detail"` 形式：只认冒号前的完整 code，不做子串匹配。
  const colon = trimmed.indexOf(':')
  if (colon > 0) {
    const mapped = pluginIssueMessages[trimmed.slice(0, colon).trim()]
    if (mapped) return mapped
  }
  for (const [prefix, code] of englishPrefixMessages) {
    if (trimmed.startsWith(prefix)) return pluginIssueMessages[code] ?? genericPluginError
  }
  return genericPluginError
}
