import { createHash } from 'node:crypto'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { createFixtureSigner } from './fixture-signing.mjs'

const root = new URL('../../src/market_lab/fixtures/', import.meta.url)
mkdirSync(root, { recursive: true })
const writeSigned = createFixtureSigner(root, 'market-lab')

const id = 'fixture-worker'
const name = '插件生命周期测试'
const description = '用模拟记录验证安装、暂停、更新和卸载。'
const permissions = ['background_service']
const compatibility = {
  min_host: '0.4.0-rc.2', max_host_exclusive: '0.5.0',
  min_protocol: 1, max_protocol: 1, architecture: 'x86_64',
}

function release(version, format) {
  const bytes = JSON.stringify({ format })
  const entrypoint = 'fixture-worker.exe'
  const sha256 = createHash('sha256').update(bytes).digest('hex')
  writeFileSync(new URL(`package-${version}.txt`, root), bytes)
  writeSigned(`manifest-${version}.json`, 'manifest', {
    schema: 1, id, version, compatibility, permissions, entrypoint,
    files: [{ name: entrypoint, bytes: bytes.length, sha256 }],
  })
  return {
    version, availability: 'available', compatibility, permissions,
    package_url: `https://github.com/yuwen773/veyrix/releases/download/${id}-v${version}/${id}-${version}.vpx`,
    package_bytes: bytes.length, package_sha256: sha256,
  }
}

function catalog(filename, sequence, releases, blocked_versions = []) {
  const plugins = releases ? [
    { id, name, description, minimum_version: '0.2.0', blocked_versions, releases },
  ] : []
  writeSigned(`catalog-${filename}.json`, 'catalog', {
    schema: 1, sequence, issued_at: 1800000000, expires_at: 1800003600, plugins,
  })
}

const initial = release('0.2.0', 1)
const update = release('0.3.0', 2)
catalog('empty', 1, null)
catalog('base', 2, [initial])
catalog('update', 3, [initial, update])
const damaged = JSON.parse(readFileSync(new URL('catalog-update.json', root), 'utf8'))
const first = damaged.signature[0] === '0' ? '1' : '0'
damaged.signature = first + damaged.signature.slice(1)
writeFileSync(new URL('catalog-bad-signature.json', root), JSON.stringify(damaged, null, 2) + '\n')
catalog('incompatible', 4, [
  initial, { ...update, compatibility: { ...compatibility, min_protocol: 2, max_protocol: 2 } },
])
catalog('delisted', 5, [
  { ...initial, availability: 'delisted' }, { ...update, availability: 'delisted' },
])
catalog('disabled', 6, [
  { ...initial, availability: 'delisted' }, { ...update, availability: 'delisted' },
], [initial.version, update.version])
