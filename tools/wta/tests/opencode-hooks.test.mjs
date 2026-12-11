import assert from "node:assert/strict"
import { randomUUID } from "node:crypto"
import { readFile } from "node:fs/promises"
import { test } from "node:test"
import vm from "node:vm"
import { fileURLToPath } from "node:url"
import { createContext, loadPlugin } from "../../../test/e2e/fixtures/OpenCodeHookContext.mjs"

const bundle = new URL("../wt-agent-hooks/opencode/", import.meta.url)
const paneA = "11111111-1111-1111-1111-111111111111"
const paneB = "22222222-2222-2222-2222-222222222222"
const clsid = "33333333-3333-3333-3333-333333333333"
const location = { directory: "C:\\same-project" }
const tick = () => new Promise((resolve) => setImmediate(resolve))
const unavailable = () => ({ type: "rpc.unavailable", message: "RPC is unavailable: wt-agent-hooks" })

async function load(entry, env = {}) {
  const calls = []
  const failures = []
  const effects = new Set()
  const timers = new Map()
  const context = vm.createContext({
    process: { platform: "win32", env },
    crypto: { randomUUID },
    TextEncoder, AbortController, AbortSignal, console: { error: (...args) => failures.push(args) },
    setTimeout, clearTimeout,
    setInterval: (callback) => { const id = {}; timers.set(id, callback); return id },
    clearInterval: (id) => timers.delete(id),
    Bun: {
      spawn: (options) => {
        calls.push({ topic: options.cmd.at(-1), payload: JSON.parse(new TextDecoder().decode(options.stdin)), options })
        return { exited: Promise.resolve(0) }
      },
    },
  })
  const modules = new Map()
  async function moduleFor(name) {
    if (modules.has(name)) return modules.get(name)
    if (["node:fs", "node:crypto", "solid-js"].includes(name)) {
      const exports = name === "node:fs"
        ? { mkdirSync() {}, appendFileSync: (...args) => failures.push(args) }
        : name === "node:crypto" ? { randomUUID }
          : {
            createEffect: (effect) => { effects.add(effect); effect() },
            createRoot: (callback) => callback(() => effects.clear()),
          }
      const module = new vm.SyntheticModule(Object.keys(exports), function () {
        for (const [key, value] of Object.entries(exports)) this.setExport(key, value)
      }, { context, identifier: name })
      modules.set(name, module)
      return module
    }
    const module = new vm.SourceTextModule(await readFile(new URL(name, bundle), "utf8"), { context, identifier: name })
    modules.set(name, module)
    await module.link((specifier, parent) => {
      if (!specifier.startsWith(".")) return moduleFor(specifier)
      if (specifier.endsWith("bridge.js")) return moduleFor("shared/bridge.js")
      return moduleFor(new URL(specifier, new URL(parent.identifier, bundle)).href.slice(bundle.href.length))
    })
    return module
  }
  const module = await moduleFor(entry)
  await module.evaluate()
  return { plugin: module.namespace, calls, failures, timers, effects }
}

test("V2 pane binding definition loads without installing the OpenCode SDK", async () => {
  await assert.doesNotReject(import(new URL("v2/rpc.js", bundle)))
})

test("V1 preserves its named entrypoint, own cwd updates and ACP suppression", async () => {
  const fixture = await load("v1/wt-agent-hooks.js", { WT_SESSION: paneA, WT_COM_CLSID: clsid })
  assert.deepEqual(Object.keys(fixture.plugin), ["WtAgentHooks"])
  const hooks = await fixture.plugin.WtAgentHooks({ directory: location.directory })
  for (const directory of [location.directory, "C:\\moved"]) {
    await hooks.event({ event: { type: "session.updated", properties: { info: { id: "a", directory, title: "A" } } } })
  }
  assert.equal(fixture.calls.at(-1).topic, "agent.cwd.changed")
  assert.equal(fixture.calls.at(-1).payload.cwd, "C:\\moved")
  await hooks.dispose()
  const acp = await load("v1/wt-agent-hooks.js", { WT_SESSION: paneA, WT_COM_CLSID: clsid, OPENCODE_CLIENT: "acp" })
  const suppressed = await acp.plugin.WtAgentHooks({ directory: location.directory })
  await suppressed["chat.message"]({ sessionID: "a" })
  await suppressed.dispose()
  assert.equal(acp.calls.length, 0)
})

test("V2 ACP-started server registers RPC while an ACP TUI never binds", async () => {
  const fixture = await load("v2/wt-agent-hooks.js", { OPENCODE_CLIENT: "acp" })
  const sdk = createContext({ ...location })
  const dispose = await fixture.plugin.default.setup(sdk.context)
  try {
    await sdk.prompt("unbound")
    assert.equal(fixture.calls.length, 0)
    assert.ok(sdk.rpc.definition.methods.bind)
    const client = await load("v2/tui.js", { WT_SESSION: paneA, WT_COM_CLSID: clsid, OPENCODE_CLIENT: "acp" })
    assert.equal(client.plugin.default.setup({}), undefined)
    assert.equal(client.timers.size, 0)
  } finally { await dispose() }
})

test("V2 shared tabs cannot steal two independent pane bindings or status", async () => {
  const server = await loadPlugin(fileURLToPath(new URL("v2/wt-agent-hooks.js", bundle)))
  const sessions = { a: { id: "a", title: "A", location }, b: { id: "b", title: "B", location } }
  const sdk = createContext({ ...location, getSession: async (id) => sessions[id] })
  const disposeServer = await server.setup(sdk.context)
  const clients = []
  try {
    for (const [pane, id] of [[paneA, "a"], [paneB, "b"]]) {
      const client = await load("v2/tui.js", { WT_SESSION: pane, WT_COM_CLSID: clsid, WTCLI_PATH: "C:\\Terminal\\wtcli.exe" })
      const handlers = new Map()
      let route = { type: "session", sessionID: id }
      const dispose = client.plugin.default.setup({
        location: sdk.location,
        client: sdk.client,
        ui: {
          tabs: { enabled: () => true, list: () => [{ sessionID: "a" }, { sessionID: "b" }] },
          router: { current: () => route },
        },
        data: {
          session: { get: (id) => sessions[id], status: () => "idle" },
          on: (name, handler) => { handlers.set(name, handler); return () => handlers.delete(name) },
        },
      })
      clients.push({ client, dispose, home: () => { route = { type: "home" }; handlers.get("session.viewed")({ data: {} }) } })
    }
    await tick()
    for (const { dispose } of clients) await dispose.flush()
    for (const [index, id] of ["a", "b"].entries()) {
      const calls = clients[index].client.calls
      assert.deepEqual(calls.filter((call) => call.topic === "agent.session.start").map((call) => call.payload.session_id), [id])
      assert.ok(calls.every((call) => call.payload.session_id === id))
    }
    await sdk.event("session.status", { sessionID: "a", status: { type: "busy" } })
    await sdk.event("question.asked", { sessionID: "b" })
    await tick()
    for (const { dispose } of clients) await dispose.flush()
    assert.equal(clients[0].client.calls.at(-1).topic, "agent.prompt.submit")
    assert.equal(clients[1].client.calls.at(-1).topic, "agent.notification")
    clients[0].home()
    await clients[0].dispose.flush()
    assert.equal(clients[0].client.calls.at(-1).topic, "agent.session.unbind")
    assert.equal(clients[0].client.calls.some((call) => call.topic === "agent.session.end"), false)
    await sdk.event("session.execution.succeeded", { sessionID: "b" })
    await tick()
    await clients[1].dispose.flush()
    assert.equal(clients[1].client.calls.at(-1).topic, "agent.stop")
    assert.ok(clients.every(({ client }) => client.failures.length === 0))
  } finally {
    for (const { dispose } of clients) await dispose()
    await disposeServer()
  }
})

async function loadUnavailableRpcClient(sdk, overrides) {
  const tui = await load("v2/tui.js", { WT_SESSION: paneA, WT_COM_CLSID: clsid })
  const calls = { bind: 0, unbind: 0, forget: 0 }
  const client = {
    ...sdk.client,
    rpc: (definition) => {
      const rpc = sdk.client.rpc(definition)
      const implementations = {
        bind: async (...args) => {
          if (calls.bind === 0) {
            calls.bind += 1
            throw unavailable()
          }
          calls.bind += 1
          return rpc.bind(...args)
        },
        unbind: async (...args) => {
          calls.unbind += 1
          return rpc.unbind(...args)
        },
        forget: async (...args) => {
          calls.forget += 1
          return rpc.forget(...args)
        },
      }
      for (const [name, fn] of Object.entries(overrides)) {
        implementations[name] = async (...args) => {
          calls[name] += 1
          return fn(...args)
        }
      }
      return Object.fromEntries(Object.entries(implementations).map(([name, fn]) => [name, fn]))
    },
  }
  return { tui, calls, client }
}

test("V2 TUI retries a transiently unavailable bind", async () => {
  const server = await loadPlugin(fileURLToPath(new URL("v2/wt-agent-hooks.js", bundle)))
  const sessions = { a: { id: "a", title: "A", location } }
  const sdk = createContext({ ...location, getSession: async (id) => sessions[id] })
  const disposeServer = await server.setup(sdk.context)
  const { tui, calls, client } = await loadUnavailableRpcClient(sdk, {})
  const dispose = tui.plugin.default.setup({
    location: sdk.location,
    client,
    ui: { router: { current: () => ({ type: "session", sessionID: "a" }) } },
    data: {
      session: { get: (id) => sessions[id], status: () => "idle" },
      on: () => () => {},
    },
  })
  try {
    await tick()
    await dispose.flush()
    assert.equal(calls.bind, 2)
    assert.ok(tui.calls.some((call) => call.topic === "agent.session.start"))
    assert.equal(tui.failures.length, 0)
  } finally {
    await dispose()
    await disposeServer()
  }
})

test("V2 TUI tolerates an unavailable forget during dispose", async () => {
  const server = await loadPlugin(fileURLToPath(new URL("v2/wt-agent-hooks.js", bundle)))
  const sessions = { a: { id: "a", title: "A", location } }
  const sdk = createContext({ ...location, getSession: async (id) => sessions[id] })
  const disposeServer = await server.setup(sdk.context)
  const { tui, calls, client } = await loadUnavailableRpcClient(sdk, {
    forget: async () => { throw unavailable() },
  })
  const dispose = tui.plugin.default.setup({
    location: sdk.location,
    client,
    ui: { router: { current: () => ({ type: "session", sessionID: "a" }) } },
    data: {
      session: { get: (id) => sessions[id], status: () => "idle" },
      on: () => () => {},
    },
  })
  try {
    await tick()
    await dispose.flush()
    assert.ok(tui.calls.some((call) => call.topic === "agent.session.start"))
    await dispose()
    assert.equal(calls.forget, 1)
  } finally {
    await disposeServer()
  }
})

test("V2 TUI does not retry or mask non-unavailable RPC failures", async () => {
  const server = await loadPlugin(fileURLToPath(new URL("v2/wt-agent-hooks.js", bundle)))
  const sessions = { a: { id: "a", title: "A", location } }
  const sdk = createContext({ ...location, getSession: async (id) => sessions[id] })
  const disposeServer = await server.setup(sdk.context)
  const { tui, calls, client } = await loadUnavailableRpcClient(sdk, {
    bind: async () => { throw new Error("bind exploded") },
    forget: async () => { throw new Error("forget exploded") },
  })
  const dispose = tui.plugin.default.setup({
    location: sdk.location,
    client,
    ui: { router: { current: () => ({ type: "session", sessionID: "a" }) } },
    data: {
      session: { get: (id) => sessions[id], status: () => "idle" },
      on: () => () => {},
    },
  })
  try {
    await tick()
    await dispose.flush()
    assert.equal(calls.bind, 1)
    assert.equal(calls.forget, 0)
    assert.ok(tui.failures.some((args) => String(args[0]).includes("pane sync failed")))
    await assert.rejects(dispose(), /forget exploded/)
    assert.equal(calls.forget, 1)
  } finally {
    await disposeServer()
  }
})

test("V2 TUI cleans up a stale in-flight bind after the view switches", async () => {
  const server = await loadPlugin(fileURLToPath(new URL("v2/wt-agent-hooks.js", bundle)))
  const sessions = { a: { id: "a", title: "A", location }, b: { id: "b", title: "B", location } }
  const sdk = createContext({ ...location, getSession: async (id) => sessions[id] })
  const disposeServer = await server.setup(sdk.context)
  const tui = await load("v2/tui.js", { WT_SESSION: paneA, WT_COM_CLSID: clsid })
  const bindInputs = []
  const unbindInputs = []
  const handlers = new Map()
  let route = { type: "session", sessionID: "a" }
  let switched = false
  const client = {
    ...sdk.client,
    rpc: (definition) => {
      const rpc = sdk.client.rpc(definition)
      return {
        ...rpc,
        bind: async (input) => {
          bindInputs.push(input)
          if (!switched) {
            switched = true
            // The user switches to session B while the bind of A is already
            // in flight, so the RPC succeeds with a stale intent and the
            // client must clean up the A binding before binding B.
            route = { type: "session", sessionID: "b" }
            handlers.get("session.viewed")({ data: { sessionID: "b" } })
          }
          return rpc.bind(input)
        },
        unbind: async (input) => {
          unbindInputs.push(input)
          return rpc.unbind(input)
        },
      }
    },
  }
  const dispose = tui.plugin.default.setup({
    location: sdk.location,
    client,
    ui: { router: { current: () => route } },
    data: {
      session: { get: (id) => sessions[id], status: () => "idle" },
      on: (name, handler) => { handlers.set(name, handler); return () => handlers.delete(name) },
    },
  })
  try {
    await tick()
    await dispose.flush()
    assert.deepEqual(bindInputs.map((input) => input.sessionID), ["a", "b"])
    assert.deepEqual(unbindInputs.map((input) => input.sessionID), ["a"])
    assert.deepEqual(
      tui.calls.filter((call) => call.topic === "agent.session.start").map((call) => call.payload.session_id),
      ["b"],
    )
    assert.ok(tui.calls.every((call) => call.payload.session_id === "b" ||
      call.topic === "agent.session.unbind"))
    assert.equal(tui.failures.length, 0)
  } finally {
    await dispose()
    await disposeServer()
  }
})

test("V2 TUI skips stale bind retries so a competing pane keeps the session", async () => {
  const server = await loadPlugin(fileURLToPath(new URL("v2/wt-agent-hooks.js", bundle)))
  const sessions = { a: { id: "a", title: "A", location }, b: { id: "b", title: "B", location } }
  const sdk = createContext({ ...location, getSession: async (id) => sessions[id] })
  const disposeServer = await server.setup(sdk.context)
  const tui = await load("v2/tui.js", { WT_SESSION: paneA, WT_COM_CLSID: clsid })
  const rival = await load("v2/tui.js", { WT_SESSION: paneB, WT_COM_CLSID: clsid })
  const bindInputs = []
  const unbindInputs = []
  const handlers = new Map()
  const route = { type: "session", sessionID: "a" }
  let startedRival = false
  let disposeRival
  const client = {
    ...sdk.client,
    rpc: (definition) => {
      const rpc = sdk.client.rpc(definition)
      return {
        ...rpc,
        bind: async (input) => {
          bindInputs.push(input)
          if (!startedRival) {
            startedRival = true
            // The user switches to session B while the first bind of A is
            // failing, and another pane takes over session A during the
            // backoff, so the stale retry of A must never be issued: it
            // would evict the rival pane and leave session A unowned.
            route.sessionID = "b"
            handlers.get("session.viewed")({ data: { sessionID: "b" } })
            disposeRival = rival.plugin.default.setup({
              location: sdk.location,
              client: sdk.client,
              ui: { router: { current: () => ({ type: "session", sessionID: "a" }) } },
              data: {
                session: { get: (id) => sessions[id], status: () => "idle" },
                on: () => () => {},
              },
            })
            await tick()
            await disposeRival.flush()
            throw unavailable()
          }
          return rpc.bind(input)
        },
        unbind: async (input) => {
          unbindInputs.push(input)
          return rpc.unbind(input)
        },
      }
    },
  }
  const dispose = tui.plugin.default.setup({
    location: sdk.location,
    client,
    ui: { router: { current: () => route } },
    data: {
      session: { get: (id) => sessions[id], status: () => "idle" },
      on: (name, handler) => { handlers.set(name, handler); return () => handlers.delete(name) },
    },
  })
  try {
    await tick()
    await dispose.flush()
    await tick()
    await disposeRival.flush()
    assert.deepEqual(bindInputs.map((input) => input.sessionID), ["a", "b"])
    assert.deepEqual(unbindInputs, [])
    assert.deepEqual(
      tui.calls.filter((call) => call.topic === "agent.session.start").map((call) => call.payload.session_id),
      ["b"],
    )
    assert.ok(tui.calls.every((call) => call.payload.session_id === "b"))
    assert.deepEqual(
      rival.calls.filter((call) => call.topic === "agent.session.start").map((call) => call.payload.session_id),
      ["a"],
    )
    assert.ok(rival.calls.every((call) => call.payload.session_id === "a" &&
      call.topic !== "agent.session.unbind" && call.topic !== "agent.session.end"))
    assert.equal(tui.failures.length, 0)
    assert.equal(rival.failures.length, 0)
  } finally {
    await dispose()
    await disposeRival?.()
    await disposeServer()
  }
})
