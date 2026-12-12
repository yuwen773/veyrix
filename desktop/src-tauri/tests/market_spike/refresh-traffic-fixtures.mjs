import { createHash } from 'node:crypto'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { createFixtureSigner } from './fixture-signing.mjs'

const root = new URL('../../src/market_lab/traffic/fixtures/', import.meta.url)
mkdirSync(root, { recursive: true })
const writeSigned = createFixtureSigner(root, 'traffic-lab')

const id = 'traffic-monitor'
const version = '0.1.0'
const entrypoint = 'traffic-monitor.exe'
const permissions = ['background_service', 'system_traffic']
const compatibility = {
  min_host: '0.4.0-rc.2', max_host_exclusive: '0.5.0',
  min_protocol: 1, max_protocol: 1, architecture: 'x86_64',
}
const body = JSON.stringify({ format: 1 })
const hash = createHash('sha256').update(body).digest('hex')
writeFileSync(new URL('package.txt', root), body)
writeSigned('manifest.json', 'manifest', {
  schema: 1, id, version, compatibility, permissions, entrypoint,
  files: [{ name: entrypoint, bytes: body.length, sha256: hash }],
})

const workerCatalog = JSON.parse(readFileSync(new URL('../../fixtures/catalog-update.json', root), 'utf8'))
writeSigned('catalog.json', 'catalog', {
  schema: 1, sequence: 7, issued_at: 1800000000, expires_at: 1800003600,
  plugins: [{
    id, name: '流量监控', description: '查看应用和网卡的小时流量，并设置连续 60 分钟用量提醒。',
    minimum_version: version, blocked_versions: [],
    releases: [{
      version, availability: 'available', compatibility, permissions,
      package_url: `https://github.com/yuwen773/veyrix/releases/download/${id}-v${version}/${id}-${version}.vpx`,
      package_bytes: body.length, package_sha256: hash,
    }],
  }, ...JSON.parse(workerCatalog.payload).plugins],
})
