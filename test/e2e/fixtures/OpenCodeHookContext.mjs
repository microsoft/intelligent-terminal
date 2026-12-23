// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { readFile } from "node:fs/promises"
import { spawn } from "node:child_process"
import { dirname, resolve } from "node:path"
import { existsSync } from "node:fs"

export async function loadPlugin(path) {
  const modules = new Map()
  async function load(file) {
    if (modules.has(file)) return modules.get(file)
    let source = await readFile(file, "utf8")
    for (const match of [...source.matchAll(/\bfrom "(\.[^"]+)"/g)]) {
      let target = resolve(dirname(file), match[1])
      if (!existsSync(target) && match[1].endsWith("bridge.js")) {
        target = resolve(dirname(file), "..", "shared", "bridge.js")
      }
      source = source.replaceAll(`from "${match[1]}"`, `from "${await load(target)}"`)
    }
    if (source.includes('from "solid-js"')) {
      const shim = [
        "let root;",
        "export function createRoot(callback) { const effects = new Set(); root = effects;",
        "  try { return callback(() => { for (const effect of effects) globalThis.__openCodeHookEffects.delete(effect); }); }",
        "  finally { root = undefined; } }",
        "export function createEffect(effect) { root.add(effect);",
        "  globalThis.__openCodeHookEffects ??= new Set(); globalThis.__openCodeHookEffects.add(effect);",
        "  queueMicrotask(effect); }",
      ].join("\n")
      const shimURL = `data:text/javascript;base64,${Buffer.from(shim).toString("base64")}`
      source = source.replace('from "solid-js"', `from "${shimURL}"`)
    }
    const url = `data:text/javascript;base64,${Buffer.from(source).toString("base64")}`
    modules.set(file, url)
    return url
  }
  const module = await import(await load(resolve(path)))
  return module.default ?? module.WtAgentHooks
}

export function deferred() {
  let resolve
  let reject
  const promise = new Promise((onResolve, onReject) => {
    resolve = onResolve
    reject = onReject
  })
  return { promise, resolve, reject }
}

export function createRpcLink(location = { directory: "C:\\ite2e\\opencode", workspaceID: "fixture-workspace" }) {
  let definition
  const registrations = new Map()
  const calls = []
  const listeners = new Set()
  const emitted = []
  let signalDelivery = true
  const returnedError = Symbol("returned RPC error")
  const clone = (value) => value === undefined ? undefined : JSON.parse(JSON.stringify(value))
  function validate(schema, value) {
    if (!schema) return true
    if (schema.enum && !schema.enum.includes(value)) return false
    if (schema.type === "object") {
      return value !== null && typeof value === "object" && !Array.isArray(value) &&
        (schema.required ?? []).every((key) => key in value) &&
        Object.entries(value).every(([key, item]) =>
          key in (schema.properties ?? {})
            ? validate(schema.properties[key], item)
            : schema.additionalProperties !== false)
    }
    if (schema.type === "integer") return Number.isInteger(value) && value >= (schema.minimum ?? -Infinity)
    if (schema.type === "string") return typeof value === "string" && value.length >= (schema.minLength ?? 0)
    if (schema.type === "boolean") return typeof value === "boolean"
    return true
  }
  const publish = (event) => {
    for (const listener of listeners) listener(event)
  }
  const serverFor = (source) => ({
    async register(rpc, methods) {
      definition = rpc
      const registration = { definition: rpc, handlers: methods }
      registrations.set(source.directory, registration)
      return {
        events: {
          async emit(name, data) {
            const event = clone({ type: `rpc.${rpc.id}.${name}`, data, location: source })
            emitted.push(event)
            if (signalDelivery) publish(event)
          },
        },
        async dispose() {
          if (registrations.get(source.directory) === registration) registrations.delete(source.directory)
        },
      }
    },
  })
  const client = {
    rpc(rpc) {
      return Object.fromEntries(Object.keys(rpc.methods).map((name) => [
        name,
        async (input, options) => {
          const directory = options?.location?.directory ?? location.directory
          calls.push(clone({ method: name, input, options, directory }))
          const { handlers, definition } = registrations.get(directory) ?? {}
          if (!handlers) throw { type: "rpc.unavailable", message: `RPC ${name} is not registered` }
          const method = definition.methods[name]
          if (!validate(method.input, input)) {
            throw { type: "rpc.invalid_input", message: `Invalid RPC ${name} input` }
          }
          let result
          try {
            result = await handlers[name](clone(input), {
              error: (type, message, data) => ({ [returnedError]: true, type, message, data }),
            })
          } catch (error) {
            if (error?.[returnedError]) result = error
            else throw { type: "rpc.internal", message: "RPC call failed" }
          }
          if (result?.[returnedError]) {
            if (!method.errors?.[result.type] || !validate(method.errors[result.type], result.data)) {
              throw { type: "rpc.internal", message: "RPC call failed" }
            }
            throw clone({ type: result.type, message: result.message, data: result.data })
          }
          if (!validate(method.output, result)) throw { type: "rpc.invalid_output", message: "Invalid RPC output" }
          return clone(result)
        },
      ]))
    },
    event: {
      subscribe({ signal } = {}) {
        return {
          async *[Symbol.asyncIterator]() {
            const queue = [{ type: "server.connected", data: {} }]
            let wake
            const listen = (event) => { queue.push(event); wake?.() }
            const abort = () => wake?.()
            listeners.add(listen)
            signal?.addEventListener("abort", abort)
            try {
              while (!signal?.aborted) {
                if (!queue.length) await new Promise((resolve) => { wake = resolve })
                if (signal?.aborted) return
                const event = queue.shift()
                if (event) yield event
              }
            } finally {
              listeners.delete(listen)
              signal?.removeEventListener("abort", abort)
            }
          },
        }
      },
    },
  }
  return {
    server: serverFor(location), serverFor, client, emitted, publish, calls,
    setSignalDelivery(enabled) { signalDelivery = enabled },
    get definition() { return definition },
    get listeners() { return listeners.size },
  }
}

export function createContext({
  directory = "C:\\ite2e\\opencode",
  workspaceID,
  getSession,
  version = "2.5.0",
  getPermissions,
  getForms,
  rpc = createRpcLink({ directory, workspaceID }),
} = {}) {
  const promptHooks = new Map()
  const toolHooks = new Map()
  const queue = []
  let wake
  let signal
  let lookupCount = 0
  const location = { directory, workspaceID }

  const context = {
    app: { version },
    location,
    rpc: rpc.serverFor(location),
    session: {
      async get({ sessionID }) {
        lookupCount++
        return JSON.parse(JSON.stringify(getSession ? await getSession(sessionID) : { id: sessionID, location }))
      },
      async hook(name, callback) { promptHooks.set(name, callback) },
      form: getForms ? { list: ({ sessionID }) => getForms(sessionID) } : undefined,
    },
    permission: getPermissions ? { list: ({ sessionID }) => getPermissions(sessionID) } : undefined,
    tool: {
      async hook(name, callback) { toolHooks.set(name, callback) },
    },
    event: {
      async *subscribe(options) {
        signal = options.signal
        const abort = () => wake?.()
        signal.addEventListener("abort", abort)
        try {
          while (!signal.aborted) {
            if (!queue.length) await new Promise((resolve) => { wake = resolve })
            if (signal.aborted) return
            const item = queue.shift()
            if (!item) continue
            yield item.event
            item.handled.resolve()
          }
        } finally {
          signal.removeEventListener("abort", abort)
        }
      },
    },
  }

  return {
    context,
    location,
    prompt: (sessionID) => promptHooks.get("prompt")({ sessionID }),
    tool: (sessionID, tool, input) => toolHooks.get("execute.before")({ sessionID, tool, input }),
    async event(type, data, eventLocation = location) {
      const handled = deferred()
      queue.push({ event: { type, data, location: eventLocation }, handled })
      wake?.()
      await handled.promise
    },
    get lookupCount() { return lookupCount },
    get aborted() { return signal?.aborted },
    get registered() { return promptHooks.size + toolHooks.size },
    client: rpc.client,
    rpc,
  }
}

export function installNativeBridge() {
  const pending = []
  globalThis.Bun = {
    spawn(options) {
      const child = spawn(options.cmd[0], options.cmd.slice(1), {
        stdio: ["pipe", "ignore", "ignore"],
        windowsHide: options.windowsHide,
        env: options.env,
      })
      const exited = new Promise((resolve, reject) => {
        child.once("error", reject)
        child.stdin.once("error", reject)
        child.once("exit", (code, signal) => {
          if (code === 0) resolve(code)
          else reject(new Error(`hook bridge exited with code=${code}, signal=${signal}`))
        })
      })
      child.stdin.end(options.stdin)
      pending.push(exited)
      return { exited }
    },
  }
  return async () => {
    const results = await Promise.allSettled(pending)
    const failures = results.filter((result) => result.status === "rejected")
    if (failures.length) throw new AggregateError(failures.map((result) => result.reason), "Native hook delivery failed")
  }
}
