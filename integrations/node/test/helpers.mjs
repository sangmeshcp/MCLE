import assert from 'node:assert/strict'
import { request } from 'node:http'
import { SQSClient } from '@aws-sdk/client-sqs'
import { Storage } from '@google-cloud/storage'

/** An instance of this run, whatever the surrounding MCLE_ENDPOINT says. */
export function owned (args = []) {
  const env = { ...process.env }
  delete env.MCLE_ENDPOINT
  return { env, args }
}

export function aws (Client, mcle) {
  return new Client({
    endpoint: mcle.url,
    region: mcle.region,
    credentials: { accessKeyId: mcle.accessKey, secretAccessKey: mcle.secretAccessKey }
  })
}

export const sqs = (mcle) => aws(SQSClient, mcle)

/** The Google Cloud Storage SDK, which routes to a sandbox by header. */
export function storage (mcle) {
  const client = new Storage({ apiEndpoint: mcle.url, projectId: 'mcle-project' })
  client.interceptors.push({
    request: (options) => ({ ...options, headers: { ...options.headers, ...mcle.headers } })
  })
  return client
}

export async function buckets (mcle) {
  const [list] = await storage(mcle).getBuckets()
  return list.map((bucket) => bucket.name)
}

function send (url, { method = 'GET', headers = {}, body } = {}) {
  return new Promise((resolve, reject) => {
    const req = request(url, { method, headers }, (res) => {
      res.resume()
      res.on('end', () => resolve(res.statusCode))
    })
    req.on('error', reject)
    req.end(body)
  })
}

/** A call to a service MCLE does not implement. */
export async function unemulated (mcle) {
  const status = await send(`${mcle.url}/`, {
    method: 'POST',
    headers: {
      authorization: `AWS4-HMAC-SHA256 Credential=${mcle.accessKey}/20300101/us-east-1/translate/aws4_request, SignedHeaders=host, Signature=0`,
      'content-type': 'application/x-amz-json-1.1',
      'x-amz-target': 'AWSShineFrontendService_20170701.ListTerminologies'
    },
    body: '{}'
  })
  assert.equal(status, 501)
}

/** A Google Cloud call to an unknown path, with no sandbox header. */
export async function unemulatedGcp (mcle) {
  await send(`${mcle.url}/v1/nothing`, { headers: { 'x-mcle-cloud': 'gcp' } })
}
