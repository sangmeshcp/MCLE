#!/usr/bin/env node
'use strict'

const { spawn } = require('node:child_process')

const platforms = {
  'linux-x64': 'mcle-linux-x64',
  'linux-arm64': 'mcle-linux-arm64',
  'darwin-x64': 'mcle-darwin',
  'darwin-arm64': 'mcle-darwin'
}

function fail (message) {
  console.error(`mcle: ${message}`)
  process.exit(1)
}

const host = `${process.platform}-${process.arch}`
const pkg = platforms[host]
if (!pkg) fail(`no prebuilt binary for ${host} (Linux and macOS only)`)

let binary
try {
  binary = require.resolve(`${pkg}/bin/mcle`)
} catch {
  fail(`package ${pkg} is missing; reinstall without --omit=optional`)
}

const child = spawn(binary, process.argv.slice(2), { stdio: 'inherit' })
const signals = ['SIGINT', 'SIGTERM', 'SIGHUP']
for (const signal of signals) process.on(signal, () => child.kill(signal))
child.on('error', (e) => fail(e.message))
child.on('exit', (code, signal) => {
  if (!signal) process.exit(code)
  for (const s of signals) process.removeAllListeners(s)
  process.kill(process.pid, signal)
})
