"use strict";
// Runs one CloudFront Function in a fresh `vm` context. This shapes the environment the code
// sees; it is not a security boundary. The process it runs in is the separation.
const vm = require("vm");
const crypto = require("crypto");
const querystring = require("querystring");

// Wall time a function may take before it is stopped.
const LIMIT_MS = 1000;

const PUNCT = [
  ">>>=", "===", "!==", ">>>", "<<=", ">>=", "**=", "&&=", "||=", "??=", "...", "=>", "==", "!=",
  "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
  "<<", ">>", "**",
];
const BEFORE_REGEX = new Set([
  "return", "typeof", "instanceof", "in", "of", "new", "delete", "void", "throw", "case", "do",
  "else", "yield", "await",
]);

// Enough of a tokenizer to tell code from strings, comments, templates and regular expressions.
function tokenize(src) {
  const out = [];
  const braces = [];
  let i = 0;
  let last = null;
  const push = (type, start) => {
    const t = { type, value: src.slice(start, i), start, end: i };
    out.push(t);
    if (type !== "comment") last = t;
  };
  const templateBody = (start) => {
    while (i < src.length) {
      if (src[i] === "\\") i += 2;
      else if (src[i] === "`") {
        i++;
        break;
      } else if (src[i] === "$" && src[i + 1] === "{") {
        i += 2;
        braces.push("template");
        break;
      } else i++;
    }
    push("string", start);
  };
  while (i < src.length) {
    const c = src[i];
    const start = i;
    if (/\s/.test(c)) {
      i++;
    } else if (c === "/" && src[i + 1] === "/") {
      while (i < src.length && src[i] !== "\n") i++;
      push("comment", start);
    } else if (c === "/" && src[i + 1] === "*") {
      const end = src.indexOf("*/", i + 2);
      i = end < 0 ? src.length : end + 2;
      push("comment", start);
    } else if (c === '"' || c === "'") {
      i++;
      while (i < src.length && src[i] !== c && src[i] !== "\n") i += src[i] === "\\" ? 2 : 1;
      i++;
      push("string", start);
    } else if (c === "`") {
      i++;
      templateBody(start);
    } else if (/[A-Za-z_$\u0080-\uffff]/.test(c)) {
      while (i < src.length && /[A-Za-z0-9_$\u0080-\uffff]/.test(src[i])) i++;
      push("ident", start);
    } else if (/[0-9]/.test(c) || (c === "." && /[0-9]/.test(src[i + 1] || ""))) {
      while (i < src.length && /[0-9A-Za-z_.]/.test(src[i])) i++;
      push("number", start);
    } else if (c === "/" && regexAllowed(last)) {
      i++;
      let inClass = false;
      while (i < src.length && src[i] !== "\n") {
        if (src[i] === "\\") i++;
        else if (src[i] === "[") inClass = true;
        else if (src[i] === "]") inClass = false;
        else if (src[i] === "/" && !inClass) break;
        i++;
      }
      i++;
      while (i < src.length && /[a-z]/.test(src[i])) i++;
      push("regex", start);
    } else if (c === "}" && braces[braces.length - 1] === "template") {
      braces.pop();
      i++;
      templateBody(start);
    } else {
      const p = PUNCT.find((x) => src.startsWith(x, i));
      i += p ? p.length : 1;
      if (c === "{") braces.push("brace");
      if (c === "}") braces.pop();
      push("punct", start);
    }
  }
  return out.filter((t) => t.type !== "comment");
}

function regexAllowed(last) {
  if (!last) return true;
  if (last.type === "ident") return BEFORE_REGEX.has(last.value);
  if (last.type !== "punct") return false;
  return ![")", "]", "}", "++", "--"].includes(last.value);
}

const line = (src, at) => src.slice(0, at).split("\n").length;

// Refuses the syntax a runtime does not have and turns `import x from 'm'` into a `require`.
function prepare(src, runtime) {
  const tokens = tokenize(src);
  const edits = [];
  const refuse = (t, what) => {
    const e = new SyntaxError(`${what} is not supported in ${runtime} (line ${line(src, t.start)})`);
    throw e;
  };
  for (let n = 0; n < tokens.length; n++) {
    const t = tokens[n];
    if (t.type !== "ident") continue;
    const prev = tokens[n - 1];
    const next = tokens[n + 1];
    const property = (prev && (prev.value === "." || prev.value === "?.")) ||
      (next && next.value === ":" && prev && (prev.value === "{" || prev.value === ","));
    if (property) continue;
    if (t.value === "export") refuse(t, "The export statement");
    if (runtime === "cloudfront-js-1.0") {
      const named = next && (next.type === "ident" || next.value === "[" || next.value === "{");
      if (t.value === "const") refuse(t, 'The "const" statement');
      if (t.value === "let" && named) refuse(t, 'The "let" statement');
      if (t.value === "import") refuse(t, 'The "import" statement');
      if (t.value === "async" && next && (next.type === "ident" || next.value === "(")) refuse(t, "An async function");
      if (t.value === "await" && next && next.type !== "punct") refuse(t, 'The "await" operator');
    } else if (t.value === "import") {
      const [name, from, mod] = [tokens[n + 1], tokens[n + 2], tokens[n + 3]];
      if (!name || name.type !== "ident" || !from || from.value !== "from" || !mod || mod.type !== "string") {
        refuse(t, "An import other than `import name from 'module'`");
      }
      const semi = tokens[n + 4] && tokens[n + 4].value === ";";
      const end = semi ? tokens[n + 4].end : mod.end;
      edits.push([t.start, end, `const ${name.value} = require(${mod.value});`]);
      n += 3;
    }
  }
  let out = src;
  for (const [start, end, text] of edits.reverse()) out = out.slice(0, start) + text + out.slice(end);
  return out;
}

const ALGORITHMS = ["md5", "sha1", "sha256"];

function hashing(create) {
  return (algorithm, key) => {
    if (!ALGORITHMS.includes(algorithm)) throw new Error(`Unsupported algorithm "${algorithm}"`);
    const h = create(algorithm, key);
    const wrapper = {
      update(data) {
        h.update(data);
        return wrapper;
      },
      digest(encoding) {
        return h.digest(encoding);
      },
    };
    return wrapper;
  };
}

const cryptoModule = () => ({
  createHash: hashing((a) => crypto.createHash(a)),
  createHmac: hashing((a, k) => crypto.createHmac(a, k)),
});

const querystringModule = () => ({
  parse: querystring.parse,
  decode: querystring.parse,
  stringify: querystring.stringify,
  encode: querystring.stringify,
  escape: querystring.escape,
  unescape: querystring.unescape,
});

// ---- origin modification helpers ----

const fail = (helper, why) => {
  throw new TypeError(`${helper}: ${why}`);
};
const isObject = (v) => v !== null && typeof v === "object" && !Array.isArray(v);
const text = (helper, name, v) => {
  if (typeof v !== "string" || v === "") fail(helper, `${name} must be a non-empty string`);
};
const within = (helper, name, v, min, max) => {
  if (!Number.isInteger(v) || v < min || v > max) fail(helper, `${name} must be an integer from ${min} to ${max}`);
};
const oneOf = (helper, name, v, allowed) => {
  if (!allowed.includes(v)) fail(helper, `${name} must be one of ${allowed.join(", ")}`);
};
const keys = (helper, name, v, allowed) => {
  if (!isObject(v)) fail(helper, `${name} must be an object`);
  for (const k of Object.keys(v)) {
    if (!allowed.includes(k)) fail(helper, `unknown property "${k}" in ${name}`);
  }
};

const ORIGIN_KEYS = [
  "domainName", "originPath", "customHeaders", "connectionAttempts", "originShield",
  "originAccessControlConfig", "timeouts", "customOriginConfig", "sni", "hostHeader",
  "allowedCertificateNames",
];

function checkOrigin(helper, name, o) {
  keys(helper, name, o, ORIGIN_KEYS);
  if ("domainName" in o) text(helper, "domainName", o.domainName);
  if ("originPath" in o) {
    const p = o.originPath;
    if (typeof p !== "string" || (p !== "" && (!p.startsWith("/") || p.endsWith("/")))) {
      fail(helper, "originPath must start with / and not end with /");
    }
  }
  if ("customHeaders" in o) {
    if (!isObject(o.customHeaders)) fail(helper, "customHeaders must be an object");
    for (const [k, v] of Object.entries(o.customHeaders)) {
      if (typeof v !== "string") fail(helper, `customHeaders["${k}"] must be a string`);
    }
  }
  if ("connectionAttempts" in o) within(helper, "connectionAttempts", o.connectionAttempts, 1, 3);
  if ("originShield" in o) {
    keys(helper, "originShield", o.originShield, ["enabled", "region"]);
    if (typeof o.originShield.enabled !== "boolean") fail(helper, "originShield.enabled must be a boolean");
    if (o.originShield.enabled) text(helper, "originShield.region", o.originShield.region);
  }
  if ("originAccessControlConfig" in o) {
    const c = o.originAccessControlConfig;
    keys(helper, "originAccessControlConfig", c, ["enabled", "signingBehavior", "signingProtocol", "originType"]);
    if (typeof c.enabled !== "boolean") fail(helper, "originAccessControlConfig.enabled must be a boolean");
    if (c.enabled) {
      oneOf(helper, "signingBehavior", c.signingBehavior, ["always", "never", "no-override"]);
      oneOf(helper, "signingProtocol", c.signingProtocol, ["sigv4"]);
      oneOf(helper, "originType", c.originType, ["s3", "mediapackagev2", "mediastore", "lambda"]);
    }
  }
  if ("timeouts" in o) {
    const t = o.timeouts;
    keys(helper, "timeouts", t, ["readTimeout", "keepAliveTimeout", "connectionTimeout", "responseCompletionTimeout"]);
    if ("readTimeout" in t) within(helper, "readTimeout", t.readTimeout, 1, 120);
    if ("keepAliveTimeout" in t) within(helper, "keepAliveTimeout", t.keepAliveTimeout, 1, 120);
    if ("connectionTimeout" in t) within(helper, "connectionTimeout", t.connectionTimeout, 1, 10);
    if ("responseCompletionTimeout" in t) {
      within(helper, "responseCompletionTimeout", t.responseCompletionTimeout, t.readTimeout || 1, 3600);
    }
  }
  if ("customOriginConfig" in o) {
    const c = o.customOriginConfig;
    keys(helper, "customOriginConfig", c, ["port", "protocol", "sslProtocols", "ipAddressType"]);
    if (!Number.isInteger(c.port) || !(c.port === 80 || c.port === 443 || (c.port >= 1024 && c.port <= 65535))) {
      fail(helper, "port must be 80, 443 or from 1024 to 65535");
    }
    oneOf(helper, "protocol", c.protocol, ["http", "https"]);
    if (!Array.isArray(c.sslProtocols) || c.sslProtocols.length === 0) fail(helper, "sslProtocols must be a non-empty array");
    for (const p of c.sslProtocols) oneOf(helper, "sslProtocols", p, ["SSLv3", "TLSv1", "TLSv1.1", "TLSv1.2"]);
  }
  if ("sni" in o) text(helper, "sni", o.sni);
  if ("hostHeader" in o) text(helper, "hostHeader", o.hostHeader);
}

// `promised` makes a function return a promise of the context, which its job queue settles.
function cloudfrontModule(input, state, promised) {
  const viewerRequest = (helper) => {
    if (input.eventType !== "viewer-request") fail(helper, "is only available in viewer-request functions");
  };
  const originId = (helper, id) => {
    text(helper, "originId", id);
    if (input.origins && !input.origins.includes(id)) fail(helper, `the distribution has no origin "${id}"`);
  };
  const copy = (v) => JSON.parse(JSON.stringify(v));

  const kvs = (id) => {
    const store = input.kvs;
    if (!store) throw new Error("kvs: no key value store is associated with this function");
    if (id !== undefined && id !== store.id) throw new Error(`kvs: the key value store "${id}" is not associated with this function`);
    const key = (k) => {
      if (typeof k !== "string") throw new TypeError("kvs: the key must be a string");
      return Object.prototype.hasOwnProperty.call(store.items, k);
    };
    const methods = {
      get(k, options) {
        const format = (options && options.format) || "string";
        oneOf("kvs.get", "format", format, ["string", "json", "bytes"]);
        if (!key(k)) throw new Error("kvs.get: key not found");
        const v = store.items[k];
        if (format === "json") return JSON.parse(v);
        return format === "bytes" ? Buffer.from(v) : v;
      },
      exists(k) {
        return key(k);
      },
      meta() {
        return {
          creationDateTime: store.created,
          lastUpdatedDateTime: store.updated,
          keyCount: Object.keys(store.items).length,
        };
      },
      count() {
        return Object.keys(store.items).length;
      },
    };
    return Object.fromEntries(Object.entries(methods).map(([name, f]) => [name, promised(f)]));
  };

  return {
    kvs,
    updateRequestOrigin(params) {
      viewerRequest("updateRequestOrigin");
      checkOrigin("updateRequestOrigin", "the argument", params);
      state.origin = { updateRequestOrigin: copy(params) };
    },
    selectRequestOriginById(id, overrides) {
      viewerRequest("selectRequestOriginById");
      originId("selectRequestOriginById", id);
      if (overrides !== undefined) checkOrigin("selectRequestOriginById", "originOverrides", overrides);
      state.origin = { selectRequestOriginById: copy({ originId: id, originOverrides: overrides }) };
    },
    createRequestOriginGroup(params) {
      const h = "createRequestOriginGroup";
      viewerRequest(h);
      keys(h, "the argument", params, ["originIds", "failoverCriteria", "selectionCriteria"]);
      if (!Array.isArray(params.originIds) || params.originIds.length !== 2) fail(h, "originIds must list exactly two origins");
      for (const member of params.originIds) {
        keys(h, "originIds[]", member, ["originId", "originOverrides"]);
        originId(h, member.originId);
        if (member.originOverrides !== undefined) checkOrigin(h, "originOverrides", member.originOverrides);
      }
      if (params.failoverCriteria !== undefined) {
        keys(h, "failoverCriteria", params.failoverCriteria, ["statusCodes"]);
        const codes = params.failoverCriteria.statusCodes;
        if (!Array.isArray(codes) || codes.length === 0) fail(h, "failoverCriteria.statusCodes must be a non-empty array");
        for (const c of codes) oneOf(h, "statusCodes", c, [400, 403, 404, 416, 500, 502, 503, 504]);
      }
      if (params.selectionCriteria !== undefined) oneOf(h, "selectionCriteria", params.selectionCriteria, ["default"]);
      state.origin = { createRequestOriginGroup: copy(params) };
    },
  };
}

// ---- execution ----

const print = (v) => {
  if (typeof v === "string") return v;
  if (v !== null && typeof v === "object") {
    try {
      return JSON.stringify(v);
    } catch (_) {
      return String(v);
    }
  }
  return String(v);
};

const describe = (e) => {
  if (e && e.name && e.message !== undefined) return `${e.name}: ${e.message}`;
  return `Uncaught ${print(e)}`;
};

function environment(input, logs, state) {
  const modern = input.runtime === "cloudfront-js-2.0";
  const context = vm.createContext({}, {
    codeGeneration: { strings: false, wasm: false },
    microtaskMode: "afterEvaluate",
  });
  const modules = { crypto: cryptoModule, querystring: querystringModule };
  if (modern) {
    modules.buffer = () => ({ Buffer });
    const promised = vm.runInContext("(f) => async (...args) => f(...args)", context);
    modules.cloudfront = () => cloudfrontModule(input, state, promised);
    context.Buffer = Buffer;
    context.atob = (s) => Buffer.from(s, "base64").toString("latin1");
    context.btoa = (s) => Buffer.from(s, "latin1").toString("base64");
  }
  context.require = (name) => {
    if (!Object.prototype.hasOwnProperty.call(modules, name)) {
      throw new Error(`Cannot find module "${name}" in ${input.runtime}`);
    }
    return modules[name]();
  };
  context.console = {
    log: (...args) => {
      logs.push(args.map(print).join(" "));
    },
  };
  return context;
}

// Runs inside the context, so that promises settle before the evaluation returns.
const CALL = `
__state = { done: false };
(function () {
  const finish = (value) => { __state = { done: true, value: JSON.stringify(value) }; };
  const failed = (error) => { __state = { done: true, failed: true, error }; };
  try {
    if (typeof handler !== "function") throw new TypeError("handler is not a function");
    const result = handler(JSON.parse(__event));
    if (result !== null && typeof result === "object" && typeof result.then === "function") {
      if (!__async) throw new TypeError("a function in cloudfront-js-1.0 cannot return a promise");
      result.then(finish).catch(failed);
    } else finish(result);
  } catch (e) { failed(e); }
})();
`;

function run(input) {
  const logs = [];
  const state = { origin: null };
  // Only the function's own run is timed, not the making of its environment.
  let started = null;
  const done = (fields) => ({
    micros: started === null ? 0 : Number((process.hrtime.bigint() - started) / 1000n),
    logs,
    origin: state.origin,
    ...fields,
  });
  try {
    const code = prepare(input.code, input.runtime);
    const context = environment(input, logs, state);
    context.__event = JSON.stringify(input.event);
    context.__async = input.runtime === "cloudfront-js-2.0";
    new vm.Script(code, { filename: "function.js" }).runInContext(context, { timeout: LIMIT_MS });
    const call = new vm.Script(CALL);
    started = process.hrtime.bigint();
    call.runInContext(context, { timeout: LIMIT_MS });
    const result = context.__state;
    if (!result.done) return done({ error: "Error: the function returned a promise that never settled" });
    if (result.failed) return done({ error: describe(result.error) });
    return done({ output: result.value === undefined ? null : result.value });
  } catch (e) {
    if (e && e.code === "ERR_SCRIPT_EXECUTION_TIMEOUT") {
      return done({ error: "Error: the function exceeded its compute limit", timedOut: true });
    }
    return done({ error: describe(e) });
  }
}

exports.main = (input) => run(input);
