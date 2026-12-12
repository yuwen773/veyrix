import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, rmdirSync, unlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createFixtureSigner } from './fixture-signing.mjs'

const root = new URL('./fixtures/', import.meta.url)
const fixtures = fileURLToPath(root)
mkdirSync(fixtures, { recursive: true })
const temp = mkdtempSync(join(tmpdir(), 'veyrix-market-fixture-'))
const id = 'fixture-worker'
const filename = `${id}.exe`
const target = join(fixtures, `${id}.vpx`)
const file = Buffer.from('Veyrix market fixture. This is not an executable.\n')
try {
  writeFileSync(join(temp, filename), file, { flag: 'wx' })
  execFileSync('tar.exe', ['--format', 'zip', '-cf', target, '-C', temp, filename])
} finally {
  unlinkSync(join(temp, filename))
  rmdirSync(temp)
}

const packageBytes = readFileSync(target)
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex')
const writeSigned = createFixtureSigner(root, 'local-fixture')

const compatibility = {
  min_host: '0.4.0-rc.2', max_host_exclusive: '0.5.0',
  min_protocol: 1, max_protocol: 1, architecture: 'x86_64',
}
const permissions = ['background_service']
const version = '0.2.0'
const release = (version, availability) => ({
  version, availability, compatibility, permissions,
  package_url: `https://github.com/yuwen773/veyrix/releases/download/${id}-v${version}/${id}-${version}.vpx`,
  package_bytes: packageBytes.length,
  package_sha256: sha256(packageBytes),
})

writeSigned('catalog.signed.json', 'catalog', {
  schema: 1, sequence: 7, issued_at: 1800000000, expires_at: 1800003600,
  plugins: [{
    id, name: '内部测试插件', description: '用于协议测试的固定数据。',
    minimum_version: '0.1.0', blocked_versions: ['0.1.5', '0.3.0'],
    releases: [release('0.1.0', 'delisted'), release('0.1.5', 'available'), release(version, 'available')],
  }],
})
writeSigned('manifest.signed.json', 'manifest', {
  schema: 1, id, version, compatibility, permissions, entrypoint: filename,
  files: [{ name: filename, bytes: file.length, sha256: sha256(file) }],
})
