"use strict";
const http = require("http");
const path = require("path");
const fs = require("fs");
const Module = require("module");
const { pathToFileURL } = require("url");

const [HOST, PORT] = process.env.AWS_LAMBDA_RUNTIME_API.split(":");
const FLAVOR = process.env.MCLE_SHIM_FLAVOR || "lambda";
const ROOT = process.env.LAMBDA_TASK_ROOT || process.cwd();
process.chdir(ROOT);
const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });

function call(method, p, body, headers) {
  return new Promise((resolve, reject) => {
    const data = body === undefined ? undefined : Buffer.isBuffer(body) ? body : Buffer.from(JSON.stringify(body));
    const req = http.request(
      { host: HOST, port: PORT, method, path: "/2018-06-01/runtime" + p, agent,
        headers: Object.assign(data ? { "content-length": data.length } : {}, headers || {}) },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => resolve({ headers: res.headers, body: Buffer.concat(chunks) }));
      });
    req.on("error", reject);
    if (data) req.write(data);
    req.end();
  });
}

function errorBody(e) {
  const err = e instanceof Error ? e : new Error(String(e));
  return {
    errorType: err.name || "Error",
    errorMessage: err.message,
    trace: String(err.stack || "").split("\n"),
  };
}

const json = (v) => Buffer.from(v === undefined ? "null" : JSON.stringify(v));

function stub(name, exports) {
  const orig = Module._resolveFilename;
  Module._resolveFilename = function (request, ...rest) {
    if (request === name) return name;
    return orig.call(this, request, ...rest);
  };
  require.cache[name] = { id: name, filename: name, loaded: true, exports };
}

async function load(rel) {
  for (const ext of ["", ".js", ".mjs", ".cjs"]) {
    const file = path.resolve(ROOT, rel + ext);
    if (fs.existsSync(file) && fs.statSync(file).isFile()) {
      const mod = await import(pathToFileURL(file).href);
      return mod;
    }
  }
  const err = new Error(`Cannot find module '${rel}'`);
  err.name = "Runtime.ImportModuleError";
  throw err;
}

function pick(mod, name) {
  if (mod[name] !== undefined) return mod[name];
  if (mod.default && mod.default[name] !== undefined) return mod.default[name];
  return undefined;
}

function lambdaHandler() {
  const handler = process.env._HANDLER;
  const dot = handler.lastIndexOf(".");
  return load(handler.slice(0, dot)).then((mod) => {
    const fn = pick(mod, handler.slice(dot + 1));
    if (typeof fn !== "function") {
      const err = new Error(`${handler} is undefined or not exported`);
      err.name = "Runtime.HandlerNotFound";
      throw err;
    }
    return (body, ctx) =>
      new Promise((resolve, reject) => {
        const event = body.length ? JSON.parse(body) : {};
        const done = (err, v) => (err ? reject(err) : resolve(json(v)));
        ctx.done = done;
        ctx.succeed = (v) => done(null, v);
        ctx.fail = (e) => done(e);
        try {
          const r = fn(event, ctx, done);
          if (r && typeof r.then === "function") r.then((v) => resolve(json(v)), reject);
          else if (fn.length < 3) resolve(json(r));
        } catch (e) {
          reject(e);
        }
      });
  });
}

function httpAnswer(status, headers, body) {
  const b = body === undefined || body === null ? Buffer.alloc(0) : Buffer.isBuffer(body) ? body : Buffer.from(String(body));
  return json({ status, headers, body: b.toString("base64") });
}

function parseBody(req, raw) {
  const ct = String(req.headers["content-type"] || "");
  if (ct.includes("json")) {
    try { return JSON.parse(raw.toString()); } catch (_) { return raw.toString(); }
  }
  if (ct.startsWith("application/x-www-form-urlencoded")) return Object.fromEntries(new URLSearchParams(raw.toString()));
  if (ct.startsWith("text/")) return raw.toString();
  return raw;
}

function expressPair(r) {
  const raw = Buffer.from(r.body || "", "base64");
  const headers = Object.fromEntries(Object.entries(r.headers || {}).map(([k, v]) => [k.toLowerCase(), v]));
  const req = { method: r.method, path: r.path, url: r.url || r.path, originalUrl: r.url || r.path, query: r.query || {},
    headers, rawBody: raw, get: (h) => headers[String(h).toLowerCase()], header: (h) => headers[String(h).toLowerCase()] };
  req.body = parseBody(req, raw);
  let finish;
  const finished = new Promise((resolve) => (finish = resolve));
  const res = { statusCode: 200, _headers: {}, headersSent: false };
  res.status = (c) => { res.statusCode = c; return res; };
  res.set = res.setHeader = res.header = (k, v) => {
    if (typeof k === "object") Object.assign(res._headers, k); else res._headers[k] = String(v);
    return res;
  };
  res.get = res.getHeader = (k) => res._headers[k];
  res.type = (t) => res.set("Content-Type", t.includes("/") ? t : t === "json" ? "application/json" : "text/" + t);
  res.end = (b) => { res.headersSent = true; finish(httpAnswer(res.statusCode, res._headers, b)); return res; };
  res.send = (b) => {
    if (b !== null && typeof b === "object" && !Buffer.isBuffer(b)) return res.json(b);
    if (typeof b === "string" && !res._headers["Content-Type"]) res._headers["Content-Type"] = "text/html; charset=utf-8";
    return res.end(b);
  };
  res.json = (v) => { res._headers["Content-Type"] = res._headers["Content-Type"] || "application/json"; return res.end(JSON.stringify(v)); };
  res.sendStatus = (c) => res.status(c).end(String(c));
  res.write = (b) => { res._chunks = (res._chunks || []).concat([Buffer.from(b)]); return true; };
  const end = res.end;
  res.end = (b) => end(res._chunks ? Buffer.concat(res._chunks.concat(b ? [Buffer.from(b)] : [])) : b);
  return { req, res, finished };
}

async function gcfHandler() {
  const registry = {};
  stub("@google-cloud/functions-framework", {
    http: (name, fn) => (registry[name] = ["http", fn]),
    cloudEvent: (name, fn) => (registry[name] = ["cloudevent", fn]),
  });
  const pkgFile = path.join(ROOT, "package.json");
  const main = fs.existsSync(pkgFile) ? JSON.parse(fs.readFileSync(pkgFile)).main : undefined;
  const mod = await load(process.env.MCLE_SOURCE || (main || "index").replace(/\.(c|m)?js$/, ""));
  const target = process.env.FUNCTION_TARGET;
  const [kind, fn] = registry[target] || [process.env.FUNCTION_SIGNATURE_TYPE || "http", pick(mod, target)];
  if (typeof fn !== "function") throw new Error(`Function '${target}' is not defined in the provided module.`);
  return async (body) => {
    const r = JSON.parse(body);
    if (r.event) {
      if (kind === "cloudevent") await fn(r.event);
      else await fn(r.event.data, r.event);
      return httpAnswer(200, {}, "OK");
    }
    const { req, res, finished } = expressPair(r);
    await fn(req, res);
    return finished;
  };
}

async function azureHandler() {
  const routes = [];
  const register = (name, opts) => {
    const o = typeof opts === "function" ? { handler: opts } : opts;
    routes.push([(o.route || name).replace(/^\/|\/$/g, ""), (o.methods || []).map((m) => m.toUpperCase()), o.handler, "v4"]);
  };
  const app = { http: register, setup: () => {} };
  for (const m of ["get", "post", "put", "patch", "deleteRequest"]) {
    app[m] = (name, opts) => register(name, Object.assign({ methods: [m === "deleteRequest" ? "DELETE" : m.toUpperCase()] }, typeof opts === "function" ? { handler: opts } : opts));
  }
  const noop = () => {};
  for (const m of ["timer", "storageBlob", "storageQueue", "serviceBusQueue", "serviceBusTopic", "eventHub", "eventGrid", "cosmosDB", "generic"]) app[m] = noop;
  stub("@azure/functions", { app, HttpResponse: class { constructor(init) { Object.assign(this, init); } } });

  const pkg = fs.existsSync(path.join(ROOT, "package.json")) ? JSON.parse(fs.readFileSync(path.join(ROOT, "package.json"))) : {};
  if (pkg.main) {
    for (const f of pkg.main.includes("*") ? listGlob(pkg.main) : [pkg.main]) await load(f);
  }
  for (const d of fs.readdirSync(ROOT).sort()) {
    const spec = path.join(ROOT, d, "function.json");
    if (!fs.existsSync(spec)) continue;
    const conf = JSON.parse(fs.readFileSync(spec));
    const trig = (conf.bindings || []).find((b) => b.type === "httpTrigger");
    if (!trig) continue;
    const mod = await load(path.join(d, conf.scriptFile || "index"));
    const fn = conf.entryPoint ? pick(mod, conf.entryPoint) : (typeof mod.default === "function" ? mod.default : mod);
    routes.push([(trig.route || d).replace(/^\/|\/$/g, ""), (trig.methods || []).map((m) => m.toUpperCase()), fn, "v3"]);
  }

  const match = (pattern, p) => {
    const a = pattern.split("/"), b = p.replace(/^\/|\/$/g, "").split("/");
    if (a.length !== b.length) return null;
    const params = {};
    for (let i = 0; i < a.length; i++) {
      if (a[i].startsWith("{") && a[i].endsWith("}")) params[a[i].slice(1, -1).split(":")[0].replace(/\?$/, "")] = b[i];
      else if (a[i].toLowerCase() !== b[i].toLowerCase()) return null;
    }
    return params;
  };

  return async (body) => {
    const r = JSON.parse(body);
    for (const [pattern, methods, fn, model] of routes) {
      const params = match(pattern, r.route);
      if (!params || (methods.length && !methods.includes(r.method))) continue;
      const raw = Buffer.from(r.body || "", "base64");
      const log = Object.assign((...a) => console.log(...a), { info: console.log, warn: console.warn, error: console.error, verbose: console.log });
      if (model === "v4") {
        const headers = new Map(Object.entries(r.headers || {}).map(([k, v]) => [k.toLowerCase(), v]));
        const request = { method: r.method, url: r.url, headers: { get: (k) => headers.get(String(k).toLowerCase()) ?? null },
          query: new URLSearchParams(r.query || {}), params,
          text: async () => raw.toString(), json: async () => JSON.parse(raw.toString()), arrayBuffer: async () => raw };
        const out = (await fn(request, { log: console.log, info: console.log, warn: console.warn, error: console.error, invocationId: r.id })) || {};
        const h = Object.assign({}, out.headers || {});
        let b = out.body;
        if (out.jsonBody !== undefined) { b = JSON.stringify(out.jsonBody); h["Content-Type"] = h["Content-Type"] || "application/json"; }
        return httpAnswer(out.status || 200, h, b);
      }
      const headers = Object.fromEntries(Object.entries(r.headers || {}).map(([k, v]) => [k.toLowerCase(), v]));
      const req = { method: r.method, url: r.url, headers, query: r.query || {}, params, rawBody: raw.toString() };
      req.body = parseBody(req, raw);
      const context = { log, bindings: { req }, res: undefined, invocationId: r.id, bindingData: Object.assign({}, r.query, params) };
      const ret = await new Promise((resolve, reject) => {
        context.done = (err, v) => (err ? reject(err) : resolve(v));
        Promise.resolve(fn(context, req)).then((v) => { if (fn.length < 3) resolve(v); }, reject);
      });
      const res = (ret && typeof ret === "object" && ("body" in ret || "status" in ret) ? ret : context.res) || {};
      const h = Object.assign({}, res.headers || {});
      let b = res.body;
      if (b !== undefined && typeof b === "object" && !Buffer.isBuffer(b)) { b = JSON.stringify(b); h["Content-Type"] = h["Content-Type"] || "application/json"; }
      return httpAnswer(res.status || res.statusCode || 200, h, b);
    }
    return httpAnswer(404, {}, "");
  };
}

function listGlob(pattern) {
  const dir = path.dirname(pattern);
  const re = new RegExp("^" + path.basename(pattern).replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*") + "$");
  return fs.readdirSync(path.join(ROOT, dir)).filter((f) => re.test(f)).map((f) => path.join(dir, f));
}

async function owHandler() {
  const mod = await load(process.env.MCLE_SOURCE || "main");
  const name = process.env._HANDLER || "main";
  const fn = pick(mod, name) || (typeof mod.default === "function" ? mod.default : globalThis[name]);
  if (typeof fn !== "function") throw new Error(`Function '${name}' is not exported.`);
  return async (body) => json(await fn(JSON.parse(body)));
}

async function main() {
  let handler;
  try {
    handler = await { lambda: lambdaHandler, gcf: gcfHandler, azure: azureHandler, ow: owHandler }[FLAVOR]();
  } catch (e) {
    console.error(e && e.stack ? e.stack : String(e));
    const err = errorBody(e);
    await call("POST", "/init/error", err, { "Lambda-Runtime-Function-Error-Type": err.errorType });
    process.exit(1);
  }
  for (;;) {
    const next = await call("GET", "/invocation/next");
    const rid = next.headers["lambda-runtime-aws-request-id"];
    const deadline = Number(next.headers["lambda-runtime-deadline-ms"] || 0);
    const ctx = {
      awsRequestId: rid,
      invokedFunctionArn: next.headers["lambda-runtime-invoked-function-arn"] || "",
      functionName: process.env.AWS_LAMBDA_FUNCTION_NAME || "",
      functionVersion: process.env.AWS_LAMBDA_FUNCTION_VERSION || "$LATEST",
      memoryLimitInMB: process.env.AWS_LAMBDA_FUNCTION_MEMORY_SIZE || "128",
      logGroupName: process.env.AWS_LAMBDA_LOG_GROUP_NAME || "",
      logStreamName: process.env.AWS_LAMBDA_LOG_STREAM_NAME || "",
      callbackWaitsForEmptyEventLoop: true,
      getRemainingTimeInMillis: () => Math.max(0, deadline - Date.now()),
    };
    try {
      const out = await handler(next.body, ctx);
      await call("POST", `/invocation/${rid}/response`, out);
    } catch (e) {
      console.error(e && e.stack ? e.stack : String(e));
      await call("POST", `/invocation/${rid}/error`, errorBody(e), { "Lambda-Runtime-Function-Error-Type": "Unhandled" });
    }
  }
}

process.on("unhandledRejection", (e) => { console.error(e); });
main();
