import { readdirSync, readFileSync } from 'node:fs'
import { dirname, relative, resolve, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const directory = resolve(dirname(fileURLToPath(import.meta.url)), '../src')
const primitives = `ui${sep}primitives${sep}`
let failures = 0
for (const entry of readdirSync(directory, { recursive: true, withFileTypes: true })) {
  if (!entry.isFile() || !/\.(?:[cm]?tsx?|[cm]?jsx?|css)$/.test(entry.name)) continue
  const path = resolve(entry.parentPath, entry.name)
  if (relative(directory, path).startsWith(primitives)) continue
  if (/(?:from|import|require|@import)\s*\(?\s*['"]glisse(?:\/[^'"]*)?['"]/.test(readFileSync(path, 'utf8'))) {
    process.stderr.write(`Import glisse through src/ui/primitives: ${relative(directory, path)}\n`)
    failures++
  }
}
if (failures) process.exitCode = 1
