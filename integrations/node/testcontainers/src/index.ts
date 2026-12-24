import { createServer, type AddressInfo } from 'node:net'
import { connect, type Client } from 'mcle-testing'
import { GenericContainer, Wait, type StartedTestContainer } from 'testcontainers'

export interface McleContainer {
  /** A client of the whole container. */
  client: Client
  container: StartedTestContainer
  stop: () => Promise<void>
}

function freePort (): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer()
    server.on('error', reject)
    server.listen(0, () => {
      const { port } = server.address() as AddressInfo
      server.close(() => resolve(port))
    })
  })
}

/**
 * Runs `image`, which must be built from this repository, with its HTTP port on the same number
 * inside and outside so that URLs MCLE generates work from the host. `args` are added to
 * `mcle start`. Wire protocol ports are not published.
 */
export async function startContainer (image: string, args: string[] = []): Promise<McleContainer> {
  const port = await freePort()
  const container = await new GenericContainer(image)
    .withCommand(['start', '--port', String(port), ...args])
    .withEnvironment({ MCLE_ENDPOINT: `http://localhost:${port}` })
    .withExposedPorts({ container: port, host: port })
    .withWaitStrategy(Wait.forHttp('/_mcle/ready', port))
    .withStartupTimeout(60_000)
    .start()
  const stop = async (): Promise<void> => { await container.stop() }
  try {
    const client = await connect(`http://${container.getHost()}:${port}`, { owned: true })
    return { client, container, stop }
  } catch (e) {
    await stop()
    throw e
  }
}
