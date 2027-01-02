"use strict";
// Runs one handler of an APPSYNC_JS module in a fresh `vm` context. This shapes the environment
// the code sees; it is not a security boundary. The process it runs in is the separation.
const vm = require("vm");
const crypto = require("crypto");

// Wall time one handler may take before it is stopped.
const LIMIT_MS = 2000;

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

const REFUSED = new Set(["while", "do", "try", "catch", "throw", "class", "async", "await", "yield"]);

// Refuses what APPSYNC_JS does not have and rewrites `import` and `export` for a script.
function prepare(src) {
  const tokens = tokenize(src);
  const edits = [];
  const exported = [];
  const errors = [];
  const refuse = (t, what) => errors.push({ errorType: "PARSER_ERROR", value: `${what} is not supported (line ${line(src, t.start)})` });
  const value = (n) => (tokens[n] ? tokens[n].value : undefined);
  // `{ a, b as c }` from token n: the pairs and the index after the brace.
  const names = (n) => {
    const pairs = [];
    let i = n + 1;
    while (tokens[i] && tokens[i].value !== "}") {
      const from = tokens[i].value;
      if (value(i + 1) === "as") {
        pairs.push([from, value(i + 2)]);
        i += 3;
      } else {
        pairs.push([from, from]);
        i += 1;
      }
      if (value(i) === ",") i += 1;
    }
    return [pairs, i + 1];
  };
  for (let n = 0; n < tokens.length; n++) {
    const t = tokens[n];
    const prev = tokens[n - 1];
    const next = tokens[n + 1];
    if (t.value === "++" || t.value === "--") refuse(t, `The ${t.value} operator`);
    if (t.type !== "ident") continue;
    const property = (prev && (prev.value === "." || prev.value === "?.")) ||
      (next && next.value === ":" && prev && (prev.value === "{" || prev.value === ","));
    if (property) continue;
    if (REFUSED.has(t.value)) refuse(t, `The "${t.value}" keyword`);
    if (t.value === "for" && next && next.value === "(") {
      // A C-style loop has a semicolon at the parenthesis depth of the `for`.
      let depth = 0;
      for (let i = n + 1; i < tokens.length; i++) {
        const v = tokens[i].value;
        if (v === "(" || v === "[" || v === "{") depth++;
        if (v === ")" || v === "]" || v === "}") depth--;
        if (depth === 0) break;
        if (depth === 1 && v === ";") {
          refuse(t, "A for(;;) loop (use for-of or for-in)");
          break;
        }
      }
    }
    if (t.value === "import") {
      let i = n + 1;
      let binding;
      if (value(i) === "*" && value(i + 1) === "as") {
        binding = value(i + 2);
        i += 3;
      } else if (value(i) === "{") {
        const [pairs, after] = names(i);
        binding = `{${pairs.map(([a, b]) => (a === b ? a : `${a}: ${b}`)).join(", ")}}`;
        i = after;
      }
      const mod = tokens[i + 1];
      if (!binding || value(i) !== "from" || !mod || mod.type !== "string") {
        refuse(t, "This form of import");
        continue;
      }
      const semi = value(i + 2) === ";";
      edits.push([t.start, semi ? tokens[i + 2].end : mod.end, `const ${binding} = require(${mod.value});`]);
      n = i + 1;
    } else if (t.value === "export") {
      if (value(n + 1) === "function" || value(n + 1) === "const" || value(n + 1) === "let") {
        exported.push([value(n + 2), value(n + 2)]);
        edits.push([t.start, t.end, ""]);
      } else if (value(n + 1) === "{") {
        const [pairs, after] = names(n + 1);
        exported.push(...pairs);
        const semi = value(after) === ";";
        edits.push([t.start, tokens[semi ? after : after - 1].end, ""]);
        n = after - 1;
      } else {
        refuse(t, "This form of export");
      }
    }
  }
  let out = src;
  for (const [start, end, text] of edits.reverse()) out = out.slice(0, start) + text + out.slice(end);
  const table = exported.map(([local, name]) => `${JSON.stringify(name)}: ${local}`).join(", ");
  return { code: `${out}\n;__exports = {${table}};`, errors, exported: exported.map((e) => e[1]) };
}

// Code the context runs once to make `util`, `runtime` and the DynamoDB helpers out of its own
// objects, so that what a handler returns are objects of its own realm.
function library(host) {
  class Stop {
    constructor(kind, fields) {
      this.kind = kind;
      Object.assign(this, fields);
    }
  }
  const fail = (message) => {
    throw new Stop("error", { message: String(message), errorType: null, data: null, errorInfo: null });
  };

  const typed = (v) => {
    if (v === null || v === undefined) return { NULL: true };
    if (typeof v === "string") return { S: v };
    if (typeof v === "number") return { N: String(v) };
    if (typeof v === "boolean") return { BOOL: v };
    if (Array.isArray(v)) return { L: v.map(typed) };
    return { M: mapValues(v) };
  };
  const mapValues = (o) => {
    const out = {};
    for (const [k, v] of Object.entries(o || {})) {
      if (v !== undefined && typeof v !== "function") out[k] = typed(v);
    }
    return out;
  };

  const dynamodb = {
    toDynamoDB: typed,
    toMapValues: mapValues,
    toString: (v) => (v === null ? { NULL: true } : { S: String(v) }),
    toStringSet: (v) => ({ SS: v.map(String) }),
    toNumber: (v) => ({ N: String(v) }),
    toNumberSet: (v) => ({ NS: v.map(String) }),
    toBinary: (v) => ({ B: v }),
    toBinarySet: (v) => ({ BS: v }),
    toBoolean: (v) => ({ BOOL: v }),
    toNull: () => ({ NULL: true }),
    toList: (v) => ({ L: v.map(typed) }),
    toMap: (v) => ({ M: mapValues(v) }),
  };

  // ---- expressions ----

  function builder(prefix) {
    const expressionNames = {};
    const expressionValues = {};
    let count = 0;
    const path = (field) =>
      String(field)
        .split(".")
        .map((part) => {
          const m = /^([^[\]]+)((\[\d+\])*)$/.exec(part);
          if (!m) fail(`invalid attribute path "${field}"`);
          const alias = `#${prefix}_${m[1].replace(/[^A-Za-z0-9_]/g, (c) => `x${c.charCodeAt(0)}`)}`;
          expressionNames[alias] = m[1];
          return alias + m[2];
        })
        .join(".");
    const value = (v) => {
      const alias = `:${prefix}_${count++}`;
      expressionValues[alias] = typed(v);
      return alias;
    };
    const done = (expression) => {
      const out = { expression };
      if (Object.keys(expressionNames).length) out.expressionNames = expressionNames;
      if (Object.keys(expressionValues).length) out.expressionValues = expressionValues;
      return out;
    };
    return { path, value, done };
  }

  const COMPARE = { eq: "=", ne: "<>", lt: "<", le: "<=", gt: ">", ge: ">=" };

  function condition(b, filter) {
    const parts = [];
    for (const [field, test] of Object.entries(filter)) {
      if (field === "and" || field === "or") {
        const all = test.map((c) => `(${condition(b, c)})`);
        if (all.length) parts.push(`(${all.join(field === "and" ? " AND " : " OR ")})`);
        continue;
      }
      if (field === "not") {
        const inner = Array.isArray(test) ? test.map((c) => `(${condition(b, c)})`).join(" AND ") : condition(b, test);
        parts.push(`NOT (${inner})`);
        continue;
      }
      const name = b.path(field);
      for (const [op, v] of Object.entries(test)) {
        if (op in COMPARE) parts.push(`${name} ${COMPARE[op]} ${b.value(v)}`);
        else if (op === "between") parts.push(`${name} BETWEEN ${b.value(v[0])} AND ${b.value(v[1])}`);
        else if (op === "contains") parts.push(`contains(${name}, ${b.value(v)})`);
        else if (op === "notContains") parts.push(`NOT contains(${name}, ${b.value(v)})`);
        else if (op === "beginsWith") parts.push(`begins_with(${name}, ${b.value(v)})`);
        else if (op === "attributeExists") parts.push(`${v ? "attribute_exists" : "attribute_not_exists"}(${name})`);
        else if (op === "attributeType") parts.push(`attribute_type(${name}, ${b.value(v)})`);
        else fail(`the condition operator "${op}" is not supported`);
      }
    }
    if (!parts.length) fail("a condition names no test");
    return parts.join(" AND ");
  }

  const expression = (prefix, filter) => {
    const b = builder(prefix);
    return b.done(condition(b, filter));
  };

  class Operation {
    constructor(kind, argument) {
      this.kind = kind;
      this.argument = argument;
    }
  }
  const operations = {
    increment: (by = 1) => new Operation("increment", by),
    decrement: (by = 1) => new Operation("decrement", by),
    append: (list) => new Operation("append", list),
    prepend: (list) => new Operation("prepend", list),
    replace: (v) => new Operation("replace", v),
    remove: () => new Operation("remove"),
    add: (v) => new Operation("add", v),
  };

  function updateExpression(update) {
    const b = builder("update");
    const clauses = { SET: [], REMOVE: [], ADD: [] };
    const walk = (object, prefix) => {
      for (const [field, v] of Object.entries(object)) {
        if (v === undefined) continue;
        const at = prefix ? `${prefix}.${field}` : field;
        if (v instanceof Operation) {
          const name = b.path(at);
          const x = v.argument;
          if (v.kind === "increment") clauses.SET.push(`${name} = if_not_exists(${name}, ${b.value(0)}) + ${b.value(x)}`);
          else if (v.kind === "decrement") clauses.SET.push(`${name} = if_not_exists(${name}, ${b.value(0)}) - ${b.value(x)}`);
          else if (v.kind === "append") clauses.SET.push(`${name} = list_append(${name}, ${b.value(x)})`);
          else if (v.kind === "prepend") clauses.SET.push(`${name} = list_append(${b.value(x)}, ${name})`);
          else if (v.kind === "replace") clauses.SET.push(`${name} = ${b.value(x)}`);
          else if (v.kind === "remove") clauses.REMOVE.push(name);
          else clauses.ADD.push(`${name} ${b.value(x)}`);
        } else if (v !== null && typeof v === "object" && !Array.isArray(v)) {
          walk(v, at);
        } else {
          clauses.SET.push(`${b.path(at)} = ${b.value(v)}`);
        }
      }
    };
    walk(update, "");
    const text = Object.entries(clauses)
      .filter(([, list]) => list.length)
      .map(([verb, list]) => `${verb} ${list.join(", ")}`)
      .join(" ");
    if (!text) fail("the update changes nothing");
    return b.done(text);
  }

  const projection = (fields) => {
    const b = builder("proj");
    const list = fields.map(b.path).join(", ");
    return b.done(list);
  };

  const known = (helper, o, allowed) => {
    for (const k of Object.keys(o)) {
      if (!allowed.includes(k)) fail(`${helper}: the option "${k}" is not supported`);
    }
  };
  const set = (target, fields) => {
    for (const [k, v] of Object.entries(fields)) if (v !== undefined && v !== null) target[k] = v;
    return target;
  };
  const paging = (o) => ({
    index: o.index,
    limit: o.limit,
    nextToken: o.nextToken,
    consistentRead: o.consistentRead,
    select: o.select,
    filter: o.filter && expression("filter", o.filter),
    projection: o.projection && projection(o.projection),
  });
  const READ = ["index", "limit", "nextToken", "consistentRead", "select", "filter", "projection"];

  const helpers = {
    operations,
    get(o) {
      known("ddb.get", o, ["key", "consistentRead", "projection"]);
      return set({ operation: "GetItem", key: mapValues(o.key) }, {
        consistentRead: o.consistentRead,
        projection: o.projection && projection(o.projection),
      });
    },
    put(o) {
      known("ddb.put", o, ["key", "item", "condition"]);
      return set({ operation: "PutItem", key: mapValues(o.key), attributeValues: mapValues(o.item) }, {
        condition: o.condition && expression("cond", o.condition),
      });
    },
    remove(o) {
      known("ddb.remove", o, ["key", "condition"]);
      return set({ operation: "DeleteItem", key: mapValues(o.key) }, {
        condition: o.condition && expression("cond", o.condition),
      });
    },
    update(o) {
      known("ddb.update", o, ["key", "update", "condition"]);
      return set({ operation: "UpdateItem", key: mapValues(o.key), update: updateExpression(o.update) }, {
        condition: o.condition && expression("cond", o.condition),
      });
    },
    query(o) {
      known("ddb.query", o, [...READ, "query", "scanIndexForward"]);
      return set({ operation: "Query", query: expression("key", o.query) }, {
        ...paging(o),
        scanIndexForward: o.scanIndexForward,
      });
    },
    scan(o = {}) {
      known("ddb.scan", o, [...READ, "segment", "totalSegments"]);
      return set({ operation: "Scan" }, { ...paging(o), segment: o.segment, totalSegments: o.totalSegments });
    },
  };

  // ---- util ----

  const appended = [];
  const blank = (s) => s === null || s === undefined || String(s).trim() === "";
  const empty = (s) => s === null || s === undefined || s === "";
  const util = {
    autoId: () => host.uuid(),
    error(message, errorType = null, data = null, errorInfo = null) {
      throw new Stop("error", { message: String(message), errorType, data, errorInfo });
    },
    appendError(message, errorType = null, data = null, errorInfo = null) {
      appended.push({ message: String(message), errorType, data, errorInfo });
    },
    unauthorized() {
      throw new Stop("error", { message: "Unauthorized", errorType: "Unauthorized", data: null, errorInfo: null });
    },
    validate(ok, message, errorType = "CustomTemplateException", data = null) {
      if (!ok) util.error(message, errorType, data);
    },
    isNull: (v) => v === null || v === undefined,
    isNullOrEmpty: empty,
    isNullOrBlank: blank,
    defaultIfNull: (v, d = "") => (v === null || v === undefined ? d : v),
    defaultIfNullOrEmpty: (v, d) => (empty(v) ? d : v),
    defaultIfNullOrBlank: (v, d) => (blank(v) ? d : v),
    isString: (v) => typeof v === "string",
    isNumber: (v) => typeof v === "number",
    isBoolean: (v) => typeof v === "boolean",
    isList: (v) => Array.isArray(v),
    isMap: (v) => v !== null && typeof v === "object" && !Array.isArray(v),
    typeOf(v) {
      if (v === null || v === undefined) return "Null";
      if (Array.isArray(v)) return "List";
      return { string: "String", number: "Number", boolean: "Boolean", object: "Map" }[typeof v] || "Object";
    },
    matches: (pattern, v) => new RegExp(`^(?:${pattern})$`).test(v),
    urlEncode: (v) => host.urlEncode(v),
    urlDecode: (v) => host.urlDecode(v),
    base64Encode: (v) => host.base64Encode(v),
    base64Decode: (v) => host.base64Decode(v),
    time: {
      nowISO8601: () => new Date().toISOString(),
      nowEpochSeconds: () => Math.floor(Date.now() / 1000),
      nowEpochMilliSeconds: () => Date.now(),
      epochMilliSecondsToSeconds: (ms) => Math.floor(ms / 1000),
      epochMilliSecondsToISO8601: (ms) => new Date(ms).toISOString(),
      parseISO8601ToEpochMilliSeconds: (s) => Date.parse(s),
    },
    math: {
      roundNum: Math.round,
      minVal: Math.min,
      maxVal: Math.max,
      randomDouble: () => Math.random(),
      randomWithinRange: (a, b) => a + Math.floor(Math.random() * (b - a)),
    },
    str: {
      toUpper: (s) => s.toUpperCase(),
      toLower: (s) => s.toLowerCase(),
      toReplace: (s, a, b) => s.split(a).join(b),
    },
    dynamodb,
    transform: {
      toDynamoDBFilterExpression: (o) => JSON.stringify(expression("filter", o)),
      toDynamoDBConditionExpression: (o) => JSON.stringify(expression("cond", o)),
    },
  };

  const runtime = {
    earlyReturn(value, options) {
      const skipTo = (options && options.skipTo) || "NEXT";
      if (skipTo !== "NEXT" && skipTo !== "END") fail(`earlyReturn: skipTo "${skipTo}" is not NEXT or END`);
      throw new Stop("early", { value, skipTo });
    },
  };

  const modules = {
    "@aws-appsync/utils": { util, runtime },
    "@aws-appsync/utils/dynamodb": helpers,
  };
  return { Stop, appended, util, runtime, modules };
}

const print = (v) => {
  if (typeof v === "string") return v;
  try {
    return JSON.stringify(v);
  } catch (_) {
    return String(v);
  }
};

const describe = (e) => {
  if (e && e.name && e.message !== undefined) return `${e.name}: ${e.message}`;
  return `Uncaught ${print(e)}`;
};

const HOST = {
  uuid: () => crypto.randomUUID(),
  urlEncode: (v) => (v === null ? null : new URLSearchParams({ v }).toString().slice(2)),
  urlDecode: (v) => (v === null ? null : new URLSearchParams(`v=${v}`).get("v")),
  base64Encode: (v) => (v === null ? null : Buffer.from(v, "utf8").toString("base64")),
  base64Decode: (v) => (v === null ? null : Buffer.from(v, "base64").toString("utf8")),
};

// Runs inside the context, so the handler's objects and the library's are of one realm.
const CALL = `
__out = (function () {
  const phase = __phase;
  try {
    const handler = __exports[phase];
    if (typeof handler !== "function") return { failed: "the code does not export a " + phase + " function" };
    const ctx = JSON.parse(__context);
    ctx.arguments = ctx.args;
    const value = handler(ctx);
    if (value !== null && typeof value === "object" && typeof value.then === "function") {
      return { failed: "a handler cannot return a promise" };
    }
    return { result: value, stash: ctx.stash };
  } catch (e) {
    if (e instanceof __lib.Stop) {
      const ctx = { ...e };
      return e.kind === "early" ? { result: e.value, early: e.skipTo } : { error: ctx };
    }
    return { failed: e && e.name && e.message !== undefined ? e.name + ": " + e.message : "Uncaught " + String(e) };
  }
})();
__out.errors = __lib.appended;
__out = JSON.stringify(__out);
`;

function run(input) {
  const logs = [];
  const answer = (fields) => ({ logs, ...fields });
  let module;
  try {
    module = prepare(input.code);
  } catch (e) {
    return answer({ codeErrors: [{ errorType: "PARSER_ERROR", value: describe(e) }] });
  }
  if (module.errors.length) return answer({ codeErrors: module.errors });
  try {
    const context = vm.createContext({}, { codeGeneration: { strings: false, wasm: false } });
    const log = (...args) => logs.push(args.map(print).join(" "));
    context.console = { log, error: log, warn: log, info: log, debug: log };
    context.__host = HOST;
    const lib = vm.runInContext(`(${library.toString()})(__host)`, context, { timeout: LIMIT_MS });
    context.__lib = lib;
    context.util = lib.util;
    context.runtime = lib.runtime;
    context.require = (name) => {
      if (!Object.prototype.hasOwnProperty.call(lib.modules, name)) {
        throw new Error(`Cannot find module "${name}" in APPSYNC_JS`);
      }
      return lib.modules[name];
    };
    new vm.Script(module.code, { filename: "code.js" }).runInContext(context, { timeout: LIMIT_MS });
    if (input.phase === "check") {
      const missing = ["request", "response"].filter((n) => !module.exported.includes(n));
      return answer(missing.length
        ? { codeErrors: missing.map((n) => ({ errorType: "PARSER_ERROR", value: `the code does not export a ${n} function` })) }
        : {});
    }
    context.__phase = input.phase;
    context.__context = JSON.stringify(input.context);
    new vm.Script(CALL).runInContext(context, { timeout: LIMIT_MS });
    return answer(JSON.parse(context.__out));
  } catch (e) {
    if (e && e.code === "ERR_SCRIPT_EXECUTION_TIMEOUT") return answer({ failed: "the code exceeded its time limit" });
    if (input.phase === "check") return answer({ codeErrors: [{ errorType: "PARSER_ERROR", value: describe(e) }] });
    return answer({ failed: describe(e) });
  }
}

exports.main = (input) => run(input);
