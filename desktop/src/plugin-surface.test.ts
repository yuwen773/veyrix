import { describe, expect, it } from 'vitest'
import { isPluginSurfacePage, isValidPluginId, pageOrder, parsePageParam, pluginPageId, pluginTheme, surfaceBounds } from './plugin-surface'

describe('plugin surface pages', () => {
  it('derives the plugin id only from plugin pages', () => {
    expect(pluginPageId('plugin:official.traffic-monitor')).toBe('official.traffic-monitor')
    expect(pluginPageId('overview')).toBeNull()
    expect(pluginPageId('plugin:')).toBe('')
  })

  it('orders plugin pages after static pages', () => {
    expect(pageOrder('overview')).toBe(0)
    expect(pageOrder('settings')).toBe(4)
    expect(pageOrder('plugin:official.traffic-monitor')).toBe(4)
  })

  it('parses URL page parameters with a safe fallback', () => {
    expect(parsePageParam('plugin:official.traffic-monitor')).toBe('plugin:official.traffic-monitor')
    expect(parsePageParam('market')).toBe('market')
    expect(parsePageParam('plugin:')).toBe('overview')
    expect(parsePageParam(null)).toBe('overview')
    expect(parsePageParam('unknown')).toBe('overview')
  })

  it('rejects plugin ids that Rust PluginId::parse would reject', () => {
    expect(parsePageParam('plugin:NoNamespace')).toBe('overview')
    expect(parsePageParam('plugin:-bad.id')).toBe('overview')
    expect(parsePageParam('plugin:a..b')).toBe('overview')
    expect(parsePageParam(`plugin:${'a'.repeat(65)}.x`)).toBe('overview')
    expect(isValidPluginId('official.traffic-monitor')).toBe(true)
    expect(isValidPluginId('a.b-')).toBe(false)
    expect(pageOrder('plugin:')).toBe(4)
  })

  it('treats the plugin center and plugin pages as the plugin surface', () => {
    expect(isPluginSurfacePage('market')).toBe(true)
    expect(isPluginSurfacePage('installed')).toBe(true)
    expect(isPluginSurfacePage('plugin:official.traffic-monitor')).toBe(true)
    expect(isPluginSurfacePage('overview')).toBe(false)
    expect(isPluginSurfacePage('settings')).toBe(false)
  })
})

describe('plugin surface geometry', () => {
  it('maps the panel rect to Tauri view bounds', () => {
    expect(surfaceBounds({ left: 12, top: 34, width: 560, height: 420 })).toEqual({
      x: 12,
      y: 34,
      width: 560,
      height: 420,
    })
  })

  it('clamps off-screen and degenerate rects into the Rust bounds', () => {
    expect(surfaceBounds({ left: 99999, top: -5, width: 10, height: 999999 })).toEqual({
      x: 32767,
      y: 0,
      width: 240,
      height: 16384,
    })
    expect(surfaceBounds({ left: NaN, top: Infinity, width: NaN, height: 100 })).toEqual({
      x: 0,
      y: 0,
      width: 240,
      height: 180,
    })
  })

  it('defaults an unknown document theme to system', () => {
    expect(pluginTheme(undefined)).toBe('system')
    expect(pluginTheme('dark')).toBe('dark')
  })
})
