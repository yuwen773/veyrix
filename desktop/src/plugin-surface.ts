import type { PluginViewBounds } from './api'

export type StaticPage = 'overview' | 'diagnose' | 'market' | 'installed' | 'settings'
export type PluginPage = `plugin:${string}`
export type Page = StaticPage | PluginPage

export const STATIC_PAGES: StaticPage[] = ['overview', 'diagnose', 'market', 'installed', 'settings']
export const PAGE_ORDER: Record<StaticPage, number> = { overview: 0, diagnose: 1, market: 2, installed: 3, settings: 4 }

export function pluginPageId(page: Page): string | null {
  return page.startsWith('plugin:') ? page.slice('plugin:'.length) : null
}

export function pageOrder(page: Page): number {
  return page.startsWith('plugin:') ? 4 : PAGE_ORDER[page as StaticPage]
}

/** 与 Rust `PluginId::parse` 同款校验：长度、字符集、命名空间与分段首尾。 */
export function isValidPluginId(value: string): boolean {
  if (value.length === 0 || value.length > 64) return false
  if (!/^[a-z0-9._-]+$/.test(value)) return false
  if (!value.includes('.')) return false
  return value.split('.').every(segment =>
    segment.length > 0 && /^[a-z0-9]/.test(segment) && /[a-z0-9]$/.test(segment))
}

export function parsePageParam(param: string | null): Page {
  if (param?.startsWith('plugin:')) {
    return isValidPluginId(param.slice('plugin:'.length)) ? (param as PluginPage) : 'overview'
  }
  return param === 'diagnose' || param === 'market' || param === 'installed' || param === 'settings'
    ? param
    : 'overview'
}

export function isPluginSurfacePage(page: Page): boolean {
  return page === 'market' || page === 'installed' || Boolean(pluginPageId(page))
}

const MAX_VIEW_POSITION = 32767
const MAX_VIEW_SIZE = 16384

function clampPosition(value: number): number {
  if (!Number.isFinite(value)) return 0
  return Math.min(MAX_VIEW_POSITION, Math.max(0, value))
}

function clampSize(value: number, minimum: number): number {
  if (!Number.isFinite(value)) return minimum
  return Math.min(MAX_VIEW_SIZE, Math.max(minimum, value))
}

export function surfaceBounds(rect: Pick<DOMRectReadOnly, 'left' | 'top' | 'width' | 'height'>): PluginViewBounds {
  return {
    x: clampPosition(rect.left),
    y: clampPosition(rect.top),
    width: clampSize(rect.width, 240),
    height: clampSize(rect.height, 180),
  }
}

export function pluginTheme(theme: string | undefined): string {
  return theme || 'system'
}
