// Starts an instance, prints its URL, then waits to be killed, or (with an argument) ends
// without stopping it.
import { start } from 'mcle-testing'
import { owned } from './helpers.mjs'

const instance = await start(owned())
console.log(`url=${instance.url}`)
if (process.argv.length === 2) setTimeout(() => {}, 60_000)
