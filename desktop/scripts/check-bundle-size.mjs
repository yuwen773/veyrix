import { readdirSync, statSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const dist = resolve(dirname(fileURLToPath(import.meta.url)), '../dist')
const chunks = readdirSync(dist, { recursive: true, withFileTypes: true })
  .filter(entry => entry.isFile() && entry.name.endsWith('.js'))
if (!chunks.length) throw new Error('No JavaScript chunks were generated')
for (const chunk of chunks) {
  const size = statSync(resolve(chunk.parentPath, chunk.name)).size
  if (size > 500_000) throw new Error(`${chunk.name} is ${size} bytes (limit 500,000)`)
}
for (const installer of process.argv.slice(2)) {
  const size = statSync(installer).size
  if (size >= 10_000_000) throw new Error(`${installer} is ${size} bytes (must be below 10,000,000)`)
}
