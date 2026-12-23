// Stages the npm packages for one release: the `mcle` launcher plus one package per platform
// holding the binary. `npm pack` each directory under --out.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { chmodSync, cpSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { parseArgs } from 'node:util'

const PLATFORMS = [
  { name: 'mcle-linux-x64', target: 'x86_64-unknown-linux-musl', os: ['linux'], cpu: ['x64'] },
  { name: 'mcle-linux-arm64', target: 'aarch64-unknown-linux-musl', os: ['linux'], cpu: ['arm64'] },
  { name: 'mcle-darwin', target: 'universal-apple-darwin', os: ['darwin'], cpu: ['x64', 'arm64'] }
]

const here = dirname(fileURLToPath(import.meta.url))
const license = join(here, '../../LICENSE')
const { values } = parseArgs({ options: { tag: { type: 'string' }, dist: { type: 'string' }, out: { type: 'string' } } })

function fail (message) {
  console.error(`build.mjs: ${message}`)
  process.exit(1)
}

if (!values.tag || !values.dist || !values.out) fail('usage: build.mjs --tag vX.Y.Z --dist DIR --out DIR')
const match = /^v((\d+\.\d+\.\d+)(?:-rc\.\d+)?)$/.exec(values.tag)
if (!match) fail(`bad tag '${values.tag}'`)
const [, version, base] = match
const dist = resolve(values.dist)
const out = resolve(values.out)

const sums = new Map(readFileSync(join(dist, 'SHA256SUMS'), 'utf8').split('\n')
  .filter(Boolean).map((line) => line.split(/\s+/).reverse()))

const main = JSON.parse(readFileSync(join(here, 'mcle/package.json'), 'utf8'))
main.version = version
main.optionalDependencies = Object.fromEntries(PLATFORMS.map((p) => [p.name, version]))

for (const p of PLATFORMS) {
  const root = `mcle-${base}-${p.target}`
  const archive = join(dist, `${root}.tar.gz`)
  if (!sums.has(`${root}.tar.gz`)) fail(`SHA256SUMS has no entry for ${root}.tar.gz`)
  if (createHash('sha256').update(readFileSync(archive)).digest('hex') !== sums.get(`${root}.tar.gz`)) {
    fail(`checksum mismatch for ${root}.tar.gz`)
  }
  const tmp = mkdtempSync(join(tmpdir(), 'mcle-npm-'))
  execFileSync('tar', ['-xzf', archive, '-C', tmp, `${root}/mcle`])
  const dir = join(out, p.name)
  mkdirSync(join(dir, 'bin'), { recursive: true })
  copyFileSync(join(tmp, root, 'mcle'), join(dir, 'bin/mcle'))
  chmodSync(join(dir, 'bin/mcle'), 0o755)
  rmSync(tmp, { recursive: true })
  copyFileSync(license, join(dir, 'LICENSE'))
  writeFileSync(join(dir, 'README.md'), `# ${p.name}\n\nThe [MCLE](${main.homepage}) binary for ${p.target}. Install ` +
    '[`mcle`](https://www.npmjs.com/package/mcle), which picks the package for your platform.\n')
  writeFileSync(join(dir, 'package.json'), JSON.stringify({
    name: p.name,
    version,
    description: `mcle binary for ${p.target}`,
    homepage: main.homepage,
    repository: main.repository,
    license: main.license,
    os: p.os,
    cpu: p.cpu,
    files: ['bin']
  }, null, 2) + '\n')
}

cpSync(join(here, 'mcle'), join(out, 'mcle'), { recursive: true })
chmodSync(join(out, 'mcle/bin/mcle.js'), 0o755)
copyFileSync(license, join(out, 'mcle/LICENSE'))
writeFileSync(join(out, 'mcle/package.json'), JSON.stringify(main, null, 2) + '\n')
console.log(`npm packages staged in ${out}`)
