// The server must not outlive the test run, however the run ends.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { chmodSync, mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { connect } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { once } from 'node:events'
import { test } from 'node:test'
import { findBinary, start } from 'mcle-testing'
import { owned } from './helpers.mjs'

const listening = (url) => new Promise((resolve) => {
  const socket = connect(Number(new URL(url).port), '127.0.0.1')
  socket.on('connect', () => { socket.destroy(); resolve(true) })
  socket.on('error', () => resolve(false))
})

test('stop() stops the server', async () => {
  const instance = await start(owned())
  assert.ok(await listening(instance.url))
  await instance.stop()
  assert.equal(await listening(instance.url), false)
  await instance.stop()
})

for (const end of ['exit', 'SIGTERM', 'SIGINT', 'SIGKILL']) {
  test(`the server stops when the test process ends by ${end}`, { timeout: 60_000 }, async () => {
    const script = new URL('child.mjs', import.meta.url).pathname
    const child = spawn(process.execPath, end === 'exit' ? [script, 'return'] : [script],
      { stdio: ['ignore', 'pipe', 'inherit'] })
    const exited = once(child, 'exit')
    const [line] = await once(createInterface({ input: child.stdout }), 'line')
    assert.match(line, /^url=/)
    if (end !== 'exit') child.kill(end)
    await exited
    const url = line.slice(4)
    for (let i = 0; i < 200 && await listening(url); i++) await new Promise((r) => setTimeout(r, 50))
    assert.equal(await listening(url), false)
  })
}

test('finds the binary of an installed mcle package', (t) => {
  const project = realpathSync(mkdtempSync(join(tmpdir(), 'mcle-npm-test-')))
  const before = process.cwd()
  t.after(() => {
    process.chdir(before)
    rmSync(project, { recursive: true, force: true })
  })
  const platform = process.platform === 'darwin' ? 'mcle-darwin' : `mcle-linux-${process.arch}`
  for (const name of ['mcle', platform]) {
    mkdirSync(join(project, 'node_modules', name, 'bin'), { recursive: true })
    writeFileSync(join(project, 'node_modules', name, 'package.json'), `{ "name": "${name}" }`)
  }
  const binary = join(project, 'node_modules', platform, 'bin/mcle')
  writeFileSync(binary, '#!/bin/sh\n')
  chmodSync(binary, 0o755)
  process.chdir(project)
  assert.equal(findBinary({ env: { PATH: '' } }), binary)
  // An explicit MCLE_BIN wins.
  symlinkSync(binary, join(project, 'mine'))
  assert.equal(findBinary({ env: { MCLE_BIN: join(project, 'mine') } }), join(project, 'mine'))
})
