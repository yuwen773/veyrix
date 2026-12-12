import { createHash } from 'node:crypto'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { createFixtureSigner } from './fixture-signing.mjs'

const root = new URL('../../src/market_lab/traffic/update-fixtures/', import.meta.url)
mkdirSync(root, { recursive: true })
const writeSigned = createFixtureSigner(root, 'traffic-update-lab')

const catalog = JSON.parse(JSON.parse(readFileSync(new URL('../fixtures/catalog.json', root), 'utf8')).payload)
const plugin = catalog.plugins.find(entry => entry.id === 'traffic-monitor')
const initial = plugin.releases[0]
const version = '0.2.0'
const entrypoint = 'traffic-monitor.exe'
const body = JSON.stringify({ format: 2 })
const hash = createHash('sha256').update(body).digest('hex')

writeFileSync(new URL('package.txt', root), body)
writeSigned('manifest.json', 'manifest', {
  schema: 1, id: plugin.id, version, compatibility: initial.compatibility,
  permissions: initial.permissions, entrypoint,
  files: [{ name: entrypoint, bytes: body.length, sha256: hash }],
})
plugin.releases.push({
  ...initial, version,
  package_url: `https://github.com/yuwen773/veyrix/releases/download/${plugin.id}-v${version}/${plugin.id}-${version}.vpx`,
  package_bytes: body.length, package_sha256: hash,
})
writeSigned('catalog.json', 'catalog', { ...catalog, sequence: 8 })
