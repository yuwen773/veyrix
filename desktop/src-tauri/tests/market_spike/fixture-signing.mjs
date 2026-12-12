import { generateKeyPairSync, sign } from 'node:crypto'
import { writeFileSync } from 'node:fs'

export function createFixtureSigner(root, keyId) {
  const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'prime256v1' })
  const { x, y } = publicKey.export({ format: 'jwk' })
  const coordinates = Buffer.concat([Buffer.from(x, 'base64url'), Buffer.from(y, 'base64url')])
  writeFileSync(new URL('public-key.hex', root), coordinates.toString('hex') + '\n')

  return function writeSigned(filename, kind, value) {
    const payload = JSON.stringify(value)
    const message = Buffer.from(`veyrix-market-spike/${kind}/v1\0${keyId}\0${payload}`)
    const signature = sign('sha256', message, { key: privateKey, dsaEncoding: 'ieee-p1363' })
    writeFileSync(new URL(filename, root), JSON.stringify({
      key_id: keyId, payload, signature: signature.toString('hex'),
    }, null, 2) + '\n')
  }
}
