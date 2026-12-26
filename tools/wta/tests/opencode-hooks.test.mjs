import assert from "node:assert/strict"
import { randomUUID } from "node:crypto"
import { readFile } from "node:fs/promises"
import { test } from "node:test"
import vm from "node:vm"
import { fileURLToPath } from "node:url"
import { createContext, createRpcLink, deferred, loadPlugin } from "../../../test/e2e/fixtures/OpenCodeHookContext.mjs"

const bundle = new URL("../wt-agent-hooks/opencode/", import.meta.url)
const paneA = "11111111-1111-1111-1111-111111111111"
const paneB = "22222222-2222-2222-2222-222222222222"
const clsid = "33333333-3333-3333-3333-333333333333"
const location = { directory: "C:\\same-project" }
const tick = () => new Promise((resolve) => setImmediate(resolve))

async function load(entry, env = {}) {
  const calls = []
  const bridgeResults = []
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
        const call = { topic: options.cmd.at(-1), payload: JSON.parse(new TextDecoder().decode(options.stdin)), options }
        calls.push(call)
        const next = bridgeResults[0]
        const result = (typeof next === "function" ? next(call) : bridgeResults.shift()) ?? 0
        if (result instanceof Error) throw result
        return { exited: Promise.resolve(result) }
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
  return { plugin: module.namespace, calls, bridgeResults, failures, timers, effects }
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

test("V2 heartbeat recovers real-style server-only replacement without reconnect or stale running hints", async () => {
  const server = await loadPlugin(fileURLToPath(new URL("v2/wt-agent-hooks.js", bundle)))
  const info = { id: "root", title: "Root", location, time: { created: 1, busy: 2 } }
  const sdk = createContext({
    ...location, version: "2.5.1", getSession: () => info,
    getPermissions: () => [], getForms: () => [],
  })
  let stopServer = await server.setup(sdk.context)
  const client = await load("v2/tui.js", { WT_SESSION: paneA, WT_COM_CLSID: clsid })
  const stopTui = client.plugin.default.setup({
    location: sdk.location, client: sdk.client,
    ui: { router: { current: () => ({ type: "session", sessionID: "root" }) } },
    data: { session: { get: () => info, status: () => "running" }, on: () => () => {} },
  })
  try {
    await tick()
    await stopTui.flush()
    assert.deepEqual(client.failures, [])
    assert.equal(client.calls.at(-1).payload.running, true)
    await stopServer()
    info.time.idle = 3
    info.outcome = "succeeded"
    stopServer = await server.setup(sdk.context)
    for (const refresh of client.timers.values()) refresh()
    await stopTui.flush()
    assert.equal(client.calls.at(-1).topic, "agent.stop")
    info.time.busy = 4
    await sdk.event("session.status", { sessionID: "root", status: { type: "busy" } })
    await tick()
    await stopTui.flush()
    assert.equal(client.calls.at(-1).topic, "agent.prompt.submit")
    assert.deepEqual(client.failures, [])
  } finally {
    await stopTui()
    await stopServer()
  }
})

async function recoveryFixture(options = {}) {
  const server = await loadPlugin(fileURLToPath(new URL("v2/wt-agent-hooks.js", bundle)))
  const info = {
    id: "root", title: "Root", location, time: { created: 1, busy: 2 },
    ...options.info,
  }
  const sessions = options.sessions ?? { root: info }
  const input = { permissions: [], forms: [], ...options.input }
  const locations = options.locations ?? [location]
  const link = createRpcLink(options.defaultLocation ?? locations[0])
  const sdks = locations.map((ref) => createContext({
    ...ref, version: "2.5.1", rpc: link,
    getSession: (id) => {
      if (!sessions[id]) throw { _tag: "Session.NotFoundError", sessionID: id }
      return sessions[id]
    },
    getPermissions: () => input.permissions,
    getForms: () => input.forms,
    ...options.sdk,
  }))
  const sdk = sdks[0]
  options.configure?.(sdk.context)
  const servers = await Promise.all(sdks.map((sdk) => server.setup(sdk.context)))
  const clients = []
  async function open(wrap = (rpc) => rpc, sessionID = "root") {
    const client = await load("v2/tui.js", { WT_SESSION: clients.length ? paneB : paneA, WT_COM_CLSID: clsid })
    let route = { type: "session", sessionID }
    let fixedLocation = Object.hasOwn(options, "tuiLocation")
    let currentLocation = options.tuiLocation
    const cachedSessions = new Map()
    const handlers = new Map()
    const stop = client.plugin.default.setup({
      get location() {
        return fixedLocation ? currentLocation : sessions[route.sessionID]?.location ?? sdk.location
      },
      client: { ...sdk.client, rpc: (definition) => wrap(sdk.client.rpc(definition)) },
      ui: { router: { current: () => route } },
      data: {
        session: { get: (id) => cachedSessions.has(id) ? cachedSessions.get(id) : sessions[id], status: () => "running" },
        on: (name, handler) => { handlers.set(name, handler); return () => handlers.delete(name) },
      },
    })
    const result = {
      ...client, stop,
      setLocation(ref, notify = true) {
        fixedLocation = true
        currentLocation = ref
        if (notify) for (const effect of client.effects) effect()
      },
      setCachedSession(id, info, notify = true) {
        cachedSessions.set(id, info)
        if (notify) for (const effect of client.effects) effect()
      },
      go(id) {
        route = id ? { type: "session", sessionID: id } : { type: "home" }
        handlers.get("session.viewed")({ data: { sessionID: id } })
      },
      home() { this.go() },
      viewed() { handlers.get("session.viewed")({ data: { sessionID: "root" } }) },
      view() {
        this.home()
        route = { type: "session", sessionID: "root" }
        this.viewed()
      },
      async refresh() {
        for (const refresh of client.timers.values()) refresh()
        await stop.flush()
        await tick()
        await stop.flush()
      },
    }
    clients.push(result)
    await tick()
    await stop.flush()
    return result
  }
  return {
    sdk, sdks, info, sessions, input, open,
    async replace(index = 0) { await servers[index](); servers[index] = await server.setup(sdks[index].context) },
    async close() { for (const client of clients) await client.stop(); for (const stop of servers) await stop() },
    rpc: (ref = locations[0]) => Object.fromEntries(Object.entries(sdk.client.rpc(sdk.rpc.definition))
      .map(([name, call]) => [name, (input) => call(input, { location: { directory: ref.directory } })])),
  }
}

for (const initial of [undefined, { directory: "C:\\home" }]) {
  test(`V2 location readiness binds the project after setup in ${initial ? "home" : "undefined"}`, async () => {
    const fixture = await recoveryFixture({ tuiLocation: initial, defaultLocation: { directory: "C:\\home" } })
    const client = await fixture.open()
    try {
      assert.equal(fixture.sdk.rpc.calls.length, 0)
      assert.equal(client.calls.length, 0)
      client.setLocation(location)
      await tick()
      await client.stop.flush()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
      assert.ok(fixture.sdk.rpc.calls.every((call) => call.directory === location.directory))
      assert.deepEqual(client.failures, [])
    } finally { await fixture.close() }
  })
}

for (const order of ["location first", "session first"]) {
  test(`V2 location readiness waits for both inputs with ${order}`, async () => {
    const sessions = {}
    const fixture = await recoveryFixture({ tuiLocation: undefined, sessions })
    const client = await fixture.open()
    const sessionReady = () => {
      sessions.root = fixture.info
      for (const effect of client.effects) effect()
    }
    try {
      if (order === "location first") client.setLocation(location)
      else sessionReady()
      await tick()
      await client.stop.flush()
      assert.equal(fixture.sdk.rpc.calls.length, 0)
      if (order === "location first") sessionReady()
      else client.setLocation(location)
      await tick()
      await client.stop.flush()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
      assert.ok(fixture.sdk.rpc.calls.every((call) => call.directory === location.directory))
    } finally { await fixture.close() }
  })
}

for (const phase of ["hello", "bind", "bind error", "bind reply lost"]) {
  test(`V2 location unready during ${phase} preserves the original claim identity`, async () => {
    const fixture = await recoveryFixture({ tuiLocation: undefined })
    const entered = deferred()
    const gate = deferred()
    let blocked = true
    const method = phase === "hello" ? "hello" : "bind"
    const client = await fixture.open((rpc) => ({
      ...rpc,
      async [method](...args) {
        const result = await rpc[method](...args)
        if (blocked) {
          blocked = false
          entered.resolve()
          await gate.promise
          if (phase === "bind error") throw { type: "wt.binding_not_current" }
          if (phase === "bind reply lost") throw new Error("Reply lost")
        }
        return result
      },
    }))
    try {
      client.setLocation(location)
      await entered.promise
      client.setLocation(undefined)
      gate.resolve()
      await client.stop.flush()
      assert.equal(client.calls.length, 0)
      client.setLocation(location)
      await tick()
      await client.stop.flush()
      const binds = fixture.sdk.rpc.calls.filter((call) => call.method === "bind")
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
      assert.ok(binds.every((call) => call.input.generation === binds[0].input.generation))
      assert.deepEqual(binds.map((call) => call.input.mode), phase === "hello" ? ["claim"] : ["claim", "retry"])
    } finally { gate.resolve(); await fixture.close() }
  })
}

test("V2 disposing before location readiness cannot start a late binding", async () => {
  const fixture = await recoveryFixture({ tuiLocation: undefined })
  const client = await fixture.open()
  try {
    await client.stop()
    client.setLocation(location)
    await client.refresh()
    assert.equal(fixture.sdk.rpc.calls.length, 0)
    assert.equal(client.calls.length, 0)
    assert.equal(client.effects.size, 0)
    assert.equal(client.timers.size, 0)
    assert.equal(fixture.sdk.rpc.listeners, 0)
  } finally { await fixture.close() }
})

test("V2 pane signals require the owner's exact optional workspace", async () => {
  const scoped = { ...location, workspaceID: "workspace-a" }
  const fixture = await recoveryFixture({ locations: [scoped], info: { location: scoped } })
  const client = await fixture.open()
  try {
    const input = fixture.sdk.rpc.calls.find((call) => call.method === "bind").input
    const data = {
      ...input, serverEpoch: input.expectedEpoch,
      topic: "agent.stop", revision: 99, payload: {},
    }
    for (const ref of [location, { ...location, workspaceID: "workspace-b" }]) {
      fixture.sdk.rpc.publish({ type: "rpc.wt-agent-hooks.signal", location: ref, data })
    }
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) => call.topic === "agent.stop").length, 0)
    fixture.sdk.rpc.publish({ type: "rpc.wt-agent-hooks.signal", location: scoped, data })
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) => call.topic === "agent.stop").length, 1)
  } finally { await fixture.close() }
})

test("V2 a location change before the reactive effect runs fences a delayed hello", async () => {
  const fixture = await recoveryFixture({ tuiLocation: undefined })
  const entered = deferred()
  const gate = deferred()
  let blocked = true
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async hello(...args) {
      const result = await rpc.hello(...args)
      if (blocked) { blocked = false; entered.resolve(); await gate.promise }
      return result
    },
  }))
  try {
    client.setLocation(location)
    await entered.promise
    client.setLocation({ directory: "C:\\other" }, false)
    gate.resolve()
    await client.stop.flush()
    assert.equal(fixture.sdk.rpc.calls.filter((call) => call.method === "bind").length, 0)
    client.setLocation(location)
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
  } finally { gate.resolve(); await fixture.close() }
})

test("V2 temporary unreadiness while reporting a snapshot retains the owner", async () => {
  const fixture = await recoveryFixture()
  let changed = true
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async snapshot(...args) {
      const snapshot = await rpc.snapshot(...args)
      if (!changed) return snapshot
      changed = false
      return { ...snapshot, revision: snapshot.revision + 1, status: "idle" }
    },
  }))
  try {
    client.bridgeResults.push(() => { client.setLocation(undefined); return 0 })
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, 0)
    assert.equal(fixture.sdk.rpc.calls.filter((call) => call.method === "unbind").length, 0)
    client.bridgeResults.length = 0
    client.setLocation(location)
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
  } finally { client.bridgeResults.length = 0; await fixture.close() }
})

for (const reply of ["success", "typed error", "transport loss"]) {
  test(`V2 location unready during a snapshot ${reply} retains the original owner`, async () => {
    const fixture = await recoveryFixture()
    const entered = deferred()
    const gate = deferred()
    let blocked = true
    const client = await fixture.open((rpc) => ({
      ...rpc,
      async snapshot(...args) {
        const snapshot = await rpc.snapshot(...args)
        if (blocked) {
          blocked = false
          entered.resolve()
          await gate.promise
          if (reply === "typed error") throw { type: "wt.binding_not_current" }
          if (reply === "transport loss") throw new Error("Reply lost")
        }
        return snapshot
      },
    }))
    try {
      const refreshing = client.refresh()
      await entered.promise
      client.setLocation(undefined)
      gate.resolve()
      await refreshing
      await client.stop.flush()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, 0)
      client.setLocation(location)
      await client.refresh()
      assert.equal(fixture.sdk.rpc.calls.filter((call) => call.method === "bind").length, 1)
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
      assert.deepEqual(client.failures, [])
    } finally { gate.resolve(); await fixture.close() }
  })
}

test("V2 a successful new native start supersedes old cleanup even if location becomes unready", async () => {
  const other = { directory: "C:\\other-project" }
  const fixture = await recoveryFixture({ locations: [location, other] })
  const client = await fixture.open()
  let failCleanup = true
  let pauseStart = true
  client.bridgeResults.push((call) => {
    if (call.topic === "agent.session.unbind" && failCleanup) return 9
    if (call.topic === "agent.session.start" && pauseStart) {
      pauseStart = false
      client.setLocation(undefined)
    }
    return 0
  })
  try {
    client.home()
    await client.refresh()
    fixture.info.location = other
    client.go("root")
    await client.refresh()
    const released = client.calls.filter((call) => call.topic === "agent.session.unbind").length
    failCleanup = false
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, released)
    client.setLocation(other)
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, released)
  } finally { client.bridgeResults.length = 0; await fixture.close() }
})

test("V2 location readiness cannot reclaim a binding after another TUI evicts it", async () => {
  const fixture = await recoveryFixture()
  const first = await fixture.open()
  try {
    await fixture.open()
    await tick()
    await first.stop.flush()
    first.setLocation(undefined)
    await first.stop.flush()
    first.setLocation(location)
    await first.refresh()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    first.home()
    await first.refresh()
    first.go("root")
    await first.refresh()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 2)
  } finally { await fixture.close() }
})

test("V2 independent locations route old release, detached recovery and forget to their owners", async () => {
  const other = { directory: "C:\\other-project" }
  const fixture = await recoveryFixture({
    locations: [location, other],
    sessions: {
      a: { id: "a", location, time: { busy: 2 } },
      b: { id: "b", location: other, time: { busy: 2 } },
    },
  })
  const client = await fixture.open(undefined, "a")
  try {
    client.go("b")
    await client.refresh()
    assert.deepEqual(client.calls.filter((call) => call.topic === "agent.session.start")
      .map((call) => call.payload.session_id), ["a", "b"])
    await fixture.replace()
    await client.refresh()
    await fixture.sdks[0].event("session.deleted", { sessionID: "a" })
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.end" &&
      call.payload.session_id === "a").length, 1)
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.end" &&
      call.payload.session_id === "b").length, 0)
    const calls = fixture.sdk.rpc.calls
    assert.ok(calls.filter((call) => call.input.sessionID === "a")
      .every((call) => call.directory === location.directory))
    assert.ok(calls.filter((call) => call.input.sessionID === "b")
      .every((call) => call.directory === other.directory))
    await client.stop()
    assert.deepEqual(new Set(calls.filter((call) => call.method === "forget")
      .map((call) => call.directory)), new Set([location.directory, other.directory]))
    assert.equal(fixture.sdk.rpc.listeners, 0)
  } finally { await fixture.close() }
})

test("V2 native release success cannot discard failed RPC cleanup in its old location", async () => {
  const other = { directory: "C:\\other-project" }
  const fixture = await recoveryFixture({
    locations: [location, other],
    sessions: {
      a: { id: "a", location, time: { busy: 2 } },
      b: { id: "b", location: other, time: { busy: 2 } },
    },
  })
  let unavailable = true
  const releases = []
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async unbind(input, options) {
      releases.push({ input, options })
      if (input.sessionID === "a" && unavailable) throw { type: "rpc.unavailable" }
      return rpc.unbind(input, options)
    },
  }), "a")
  try {
    client.go("b")
    await client.refresh()
    client.go("a")
    await client.refresh()
    const count = client.calls.filter((call) => call.topic === "agent.session.unbind" &&
      call.payload.session_id === "a").length
    unavailable = false
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind" &&
      call.payload.session_id === "a").length, count)
    assert.ok(releases.filter((call) => call.input.sessionID === "a").length >= 2)
    assert.ok(releases.filter((call) => call.input.sessionID === "a")
      .every((call) => call.options.location.directory === location.directory))
  } finally { unavailable = false; await fixture.close() }
})

test("V2 dispose drains scoped recovery and failed old releases without a late native start", async () => {
  const other = { directory: "C:\\other-project" }
  const fixture = await recoveryFixture({
    locations: [location, other],
    sessions: {
      a: { id: "a", location, time: { busy: 2 } },
      b: { id: "b", location: other, time: { busy: 2 } },
    },
  })
  const entered = deferred()
  const gate = deferred()
  let blocked = true
  let unavailable = true
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async unbind(input, options) {
      if (input.sessionID === "a" && unavailable) throw { type: "rpc.unavailable" }
      return rpc.unbind(input, options)
    },
    async bind(input, options) {
      const snapshot = await rpc.bind(input, options)
      if (input.mode === "recover" && blocked) {
        blocked = false
        entered.resolve()
        await gate.promise
      }
      return snapshot
    },
  }), "a")
  try {
    client.go("b")
    await client.refresh()
    await fixture.replace(1)
    const refreshing = client.refresh()
    await entered.promise
    const starts = client.calls.filter((call) => call.topic === "agent.session.start").length
    const stopped = client.stop()
    gate.resolve()
    await Promise.all([refreshing, stopped])
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, starts)
    const forgotten = fixture.sdk.rpc.calls.filter((call) => call.method === "forget")
    assert.equal(forgotten.filter((call) => call.directory === location.directory).length, 1)
    const otherEpochs = forgotten.filter((call) => call.directory === other.directory)
    assert.equal(new Set(otherEpochs.map((call) => call.input.serverEpoch)).size, 2)
    assert.ok(fixture.sdk.rpc.calls.filter((call) => call.input.sessionID === "a")
      .every((call) => call.directory === location.directory))
    assert.ok(fixture.sdk.rpc.calls.filter((call) => call.input.sessionID === "b")
      .every((call) => call.directory === other.directory))
    assert.equal(fixture.sdk.rpc.listeners, 0)
    assert.equal(client.effects.size, 0)
    assert.equal(client.timers.size, 0)
  } finally { unavailable = false; gate.resolve(); await fixture.close() }
})

test("V2 metadata-only location changes require navigation and old deletion cannot end the new owner", async () => {
  const other = { directory: "C:\\other-project" }
  const fixture = await recoveryFixture({ locations: [location, other] })
  let firstOwner
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(input, ...rest) {
      const result = await rpc.bind(input, ...rest)
      firstOwner ??= { ...input, serverEpoch: result.serverEpoch }
      return result
    },
  }))
  try {
    fixture.info.location = other
    for (const effect of client.effects) effect()
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    client.home()
    await client.refresh()
    client.go("root")
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 2)
    fixture.sdk.rpc.publish({
      type: "rpc.wt-agent-hooks.signal", location,
      data: { ...firstOwner, topic: "agent.session.end", revision: 99, payload: { reason: "deleted" } },
    })
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.end").length, 0)
  } finally { await fixture.close() }
})

for (const failure of [1, new Error("bridge spawn failed")]) {
  test(`V2 returning home retries a bridge unbind after ${failure instanceof Error ? "spawn failure" : "nonzero exit"}`, async () => {
    const fixture = await recoveryFixture()
    let owner
    const client = await fixture.open((rpc) => ({
      ...rpc,
      async bind(input, ...rest) {
        const snapshot = await rpc.bind(input, ...rest)
        owner = {
          clientID: input.clientID, terminalID: clsid, paneID: paneA,
          sessionID: "root", generation: input.generation, serverEpoch: snapshot.serverEpoch,
        }
        return snapshot
      },
    }))
    try {
      client.bridgeResults.push(failure)
      client.home()
      await tick()
      await client.stop.flush()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, 1)
      await assert.rejects(fixture.rpc().snapshot(owner), (error) => error.type === "wt.binding_not_current")
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, 2)
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, 2)
      assert.equal(client.calls.some((call) => call.topic === "agent.session.end"), false)
      assert.equal(client.failures.length, 1)
    } finally { await fixture.close() }
  })
}

test("V2 persistent bridge release failure does not skip retired cleanup or client disposal", async () => {
  const fixture = await recoveryFixture({
    sessions: Object.fromEntries(["a", "b"].map((id) => [
      id, { id, title: id, location, time: { busy: 2 } },
    ])),
  })
  let lost = false
  let canceled = 0
  let forgotten = 0
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(...args) {
      const snapshot = await rpc.bind(...args)
      if (lost) { lost = false; throw { type: "rpc.unavailable", message: "lost reply" } }
      return snapshot
    },
    cancel(...args) { ++canceled; return rpc.cancel(...args) },
    forget(...args) { ++forgotten; return rpc.forget(...args) },
  }), "a")
  try {
    client.bridgeResults.push((call) => call.topic === "agent.session.unbind" ? 1 : 0)
    client.home()
    await client.refresh()
    lost = true
    client.go("b")
    await tick()
    await client.stop.flush()
    client.home()
    await client.refresh()
    await assert.doesNotReject(client.stop())
    assert.equal(canceled, 1)
    assert.equal(forgotten, 1)
    assert.equal(client.timers.size, 0)
    assert.equal(fixture.sdk.rpc.listeners, 0)
    const count = fixture.sdk.rpc.emitted.length
    await fixture.sdk.event("session.deleted", { sessionID: "a" })
    await tick()
    assert.equal(fixture.sdk.rpc.emitted.length, count)
    assert.ok(client.failures.some((failure) => String(failure).includes("release failed")))
  } finally { client.bridgeResults.length = 0; await fixture.close() }
})

for (const nextRoot of ["a", "b"]) {
  test(`V2 a failed release allows binding ${nextRoot} without later detaching its new owner`, async () => {
    const fixture = await recoveryFixture({
      sessions: Object.fromEntries(["a", "b"].map((id) => [
        id, { id, title: id, location, time: { busy: 2 } },
      ])),
    })
    let owner
    const client = await fixture.open((rpc) => ({
      ...rpc,
      async bind(input, ...rest) {
        const snapshot = await rpc.bind(input, ...rest)
        owner = {
          clientID: input.clientID, terminalID: clsid, paneID: paneA,
          sessionID: input.sessionID, generation: input.generation, serverEpoch: snapshot.serverEpoch,
        }
        return snapshot
      },
    }), "a")
    try {
      client.bridgeResults.push((call) => call.topic === "agent.session.unbind" ? 1 : 0)
      client.home()
      await client.refresh()
      client.go(nextRoot)
      await client.refresh()
      assert.deepEqual(client.calls.filter((call) => call.topic === "agent.session.start")
        .map((call) => call.payload.session_id), ["a", nextRoot])
      const count = client.calls.filter((call) => call.topic === "agent.session.unbind").length
      client.bridgeResults.length = 0
      await client.refresh()
      assert.equal((await fixture.rpc().snapshot(owner)).status, "working")
      const releases = client.calls.filter((call) => call.topic === "agent.session.unbind")
      assert.equal(releases.length, count + (nextRoot === "a" ? 0 : 1))
      assert.equal(releases.at(-1).payload.session_id, "a")
    } finally { client.bridgeResults.length = 0; await fixture.close() }
  })
}

test("V2 eviction retries a failed bridge release while the evicted route stays selected", async () => {
  const fixture = await recoveryFixture()
  const first = await fixture.open()
  try {
    fixture.sdk.rpc.setSignalDelivery(false)
    const second = await fixture.open()
    first.bridgeResults.push(1)
    await first.refresh()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.unbind").length, 1)
    await first.refresh()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.unbind").length, 2)
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    assert.equal(second.calls.filter((call) => call.topic === "agent.session.start").length, 1)
  } finally { await fixture.close() }
})

for (const failure of [1, new Error("bridge spawn failed")]) {
  for (const unready of [false, true]) {
    test(`V2 signaled eviction survives server replacement after ${failure instanceof Error ? "spawn failure" : "nonzero exit"}${unready ? " while unready" : ""}`, async () => {
      const fixture = await recoveryFixture()
      const first = await fixture.open()
      try {
        if (unready) first.setCachedSession("root", undefined)
        first.bridgeResults.push(failure)
        const second = await fixture.open()
        await first.stop.flush()
        assert.equal(first.calls.filter((call) => call.topic === "agent.session.unbind").length, 1)
        await fixture.replace()
        if (unready) first.setCachedSession("root", fixture.info)
        await first.refresh()
        await second.refresh()
        assert.equal(first.calls.filter((call) => call.topic === "agent.session.unbind").length, 2)
        assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 1)
        assert.equal(second.calls.filter((call) => call.topic === "agent.session.start").length, 2)
        first.view()
        await first.refresh()
        assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 2)
      } finally { await fixture.close() }
    })
  }
}

for (const notify of [false, true]) {
  test(`V2 matched deletion survives cache removal ${notify ? "after" : "before"} its readiness effect`, async () => {
    const fixture = await recoveryFixture()
    const client = await fixture.open()
    try {
      client.setCachedSession("root", undefined, notify)
      await fixture.sdk.event("session.deleted", { sessionID: "root" })
      await tick()
      await client.stop.flush()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.end").length, 1)
      assert.equal(client.calls.at(-1).topic, "agent.session.unbind")
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.end").length, 1)
    } finally { await fixture.close() }
  })
}

test("V2 cache-independent deletion rejects stale identities and retries native cleanup", async () => {
  const fixture = await recoveryFixture()
  let owner
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(input, ...rest) {
      const snapshot = await rpc.bind(input, ...rest)
      owner = { ...input, serverEpoch: snapshot.serverEpoch }
      return snapshot
    },
  }))
  try {
    client.setCachedSession("root", undefined)
    for (const stale of [{ serverEpoch: "old-epoch" }, { generation: owner.generation + 1 }]) {
      fixture.sdk.rpc.publish({
        type: "rpc.wt-agent-hooks.signal", location,
        data: { ...owner, ...stale, revision: 999, topic: "agent.session.end", payload: { reason: "deleted" } },
      })
    }
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.some((call) => call.topic === "agent.session.end"), false)
    let failed = false
    client.bridgeResults.push((call) => {
      if (call.topic === "agent.session.unbind" && !failed) { failed = true; return 1 }
      return 0
    })
    await fixture.sdk.event("session.deleted", { sessionID: "root" })
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.end").length, 1)
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, 2)
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.end").length, 1)
  } finally { await fixture.close() }
})

test("V2 an eviction signal cannot consume navigation to a different root", async () => {
  const fixture = await recoveryFixture({
    sessions: Object.fromEntries(["a", "b"].map((id) => [
      id, { id, title: id, location, time: { busy: 2 } },
    ])),
  })
  const ready = deferred()
  const gate = deferred()
  let blocked = true
  let owner
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(input, ...rest) {
      const snapshot = await rpc.bind(input, ...rest)
      owner = { ...input, serverEpoch: snapshot.serverEpoch }
      return snapshot
    },
    async snapshot(...args) {
      if (blocked) { blocked = false; ready.resolve(); await gate.promise }
      return rpc.snapshot(...args)
    },
  }), "a")
  try {
    const pending = client.refresh()
    await ready.promise
    client.go("b")
    fixture.sdk.rpc.publish({
      type: "rpc.wt-agent-hooks.signal", location,
      data: { ...owner, topic: "agent.session.unbind", revision: 0, payload: {} },
    })
    await tick()
    gate.resolve()
    await pending
    await client.refresh()
    assert.deepEqual(client.calls.filter((call) => call.topic === "agent.session.start")
      .map((call) => call.payload.session_id), ["a", "b"])
  } finally { gate.resolve(); await fixture.close() }
})

test("V2 a deleted snapshot arriving after cache removal still ends the bound owner", async () => {
  const fixture = await recoveryFixture()
  const ready = deferred()
  const gate = deferred()
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async snapshot(...args) {
      ready.resolve()
      await gate.promise
      return rpc.snapshot(...args)
    },
  }))
  try {
    fixture.sdk.rpc.setSignalDelivery(false)
    const pending = client.refresh()
    await ready.promise
    client.setCachedSession("root", undefined, false)
    await fixture.sdk.event("session.deleted", { sessionID: "root" })
    gate.resolve()
    await pending
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.end").length, 1)
    assert.equal(client.calls.at(-1).topic, "agent.session.unbind")
  } finally { gate.resolve(); await fixture.close() }
})

test("V2 cache loss after a successful recovery start keeps deletion fenced to the new native owner", async () => {
  const fixture = await recoveryFixture()
  let firstOwner
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(input, ...rest) {
      const snapshot = await rpc.bind(input, ...rest)
      firstOwner ??= { ...input, serverEpoch: snapshot.serverEpoch }
      return snapshot
    },
  }))
  try {
    for (let i = 0; i < 5; ++i) {
      await fixture.sdk.event("session.renamed", { sessionID: "root", title: `Root ${i}` })
    }
    await tick()
    await client.stop.flush()
    await fixture.replace()
    client.bridgeResults.push((call) => {
      if (call.topic === "agent.session.start") client.setCachedSession("root", undefined)
      return 0
    })
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 2)
    for (const topic of ["agent.session.end", "agent.session.unbind"]) {
      fixture.sdk.rpc.publish({
        type: "rpc.wt-agent-hooks.signal", location,
        data: { ...firstOwner, topic, revision: 999, payload: { reason: "deleted" } },
      })
    }
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.some((call) => call.topic === "agent.session.end"), false)
    assert.equal(client.calls.some((call) => call.topic === "agent.session.unbind"), false)
    await fixture.sdk.event("session.deleted", { sessionID: "root" })
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.end").length, 1)
    assert.equal(client.calls.at(-1).topic, "agent.session.unbind")
  } finally { client.bridgeResults.length = 0; await fixture.close() }
})

test("V2 a stale provisional bind retains a failed bridge release until it is acknowledged", async () => {
  const fixture = await recoveryFixture()
  const ready = deferred()
  const gate = deferred()
  let blocked = false
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(...args) {
      const snapshot = await rpc.bind(...args)
      if (blocked) { blocked = false; ready.resolve(); await gate.promise }
      return snapshot
    },
  }))
  try {
    client.home()
    await client.refresh()
    blocked = true
    client.go("root")
    await ready.promise
    client.home()
    client.bridgeResults.push(1)
    gate.resolve()
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, 3)
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.unbind").length, 3)
  } finally { gate.resolve(); await fixture.close() }
})

test("V2 a rejected lost rebind retires its observer without reclaiming another TUI's owner", async () => {
  const fixture = await recoveryFixture()
  let lost = false
  let currentOwner
  const first = await fixture.open((rpc) => ({
    ...rpc,
    async bind(...args) {
      const snapshot = await rpc.bind(...args)
      if (lost) { lost = false; throw { type: "rpc.unavailable", message: "lost rebind reply" } }
      return snapshot
    },
  }))
  try {
    first.home()
    await first.refresh()
    lost = true
    first.go("root")
    await tick()
    await first.stop.flush()
    const second = await fixture.open((rpc) => ({
      ...rpc,
      async bind(input, ...rest) {
        const snapshot = await rpc.bind(input, ...rest)
        currentOwner = {
          clientID: input.clientID, terminalID: clsid, paneID: paneB,
          sessionID: "root", generation: input.generation, serverEpoch: snapshot.serverEpoch,
        }
        return snapshot
      },
    }))
    await first.refresh()
    await first.refresh()
    assert.equal((await fixture.rpc().snapshot(currentOwner)).status, "working")
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    assert.equal(second.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    await fixture.sdk.event("session.deleted", { sessionID: "root" })
    await tick()
    await first.stop.flush()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.end").length, 1)
    assert.equal(first.failures.filter((failure) =>
      String(failure[0]).includes("detached session lookup failed")).length, 0)
  } finally { await fixture.close() }
})

test("V2 delayed retired cleanup renews history after a newer same-client binding", async () => {
  const fixture = await recoveryFixture({
    sessions: Object.fromEntries(["a", "b"].map((id) => [
      id, { id, title: id, location, time: { busy: 2 } },
    ])),
  })
  let lost = false
  let unavailable = true
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(...args) {
      const snapshot = await rpc.bind(...args)
      if (lost) { lost = false; throw { type: "rpc.unavailable", message: "lost rebind reply" } }
      return snapshot
    },
    cancel(...args) {
      if (unavailable) {
        unavailable = false
        throw { type: "rpc.unavailable", message: "cleanup did not reach handler" }
      }
      return rpc.cancel(...args)
    },
  }), "a")
  try {
    client.home()
    await client.refresh()
    lost = true
    client.go("a")
    await tick()
    await client.stop.flush()
    client.go("b")
    await client.refresh()
    await client.refresh()
    await fixture.sdk.event("session.deleted", { sessionID: "a" })
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) =>
      call.topic === "agent.session.end" && call.payload.session_id === "a").length, 1)
    assert.equal(client.calls.findLast((call) => call.topic === "agent.session.start").payload.session_id, "b")
    assert.equal(client.failures.filter((failure) =>
      String(failure[0]).includes("detached session lookup failed")).length, 0)
  } finally { await fixture.close() }
})

for (const hook of ["prompt", "tool"]) {
  test(`V2 recovery rebuilds pending input after a ${hook} hook populated a Working snapshot`, async () => {
    const fixture = await recoveryFixture()
    const client = await fixture.open()
    try {
      await fixture.replace()
      if (hook === "prompt") {
        fixture.input.permissions.push({ id: "permission", sessionID: "root" })
        await fixture.sdk.prompt("root")
      } else {
        fixture.input.forms.push({ id: "form", sessionID: "root" })
        await fixture.sdk.tool("root", "read", { filePath: "file.txt" })
      }
      const list = fixture.sdk.context.permission.list
      fixture.sdk.context.permission.list = () => { throw new Error("temporarily unavailable") }
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
      fixture.sdk.context.permission.list = list
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 2)
      assert.equal(client.calls.at(-1).topic, "agent.notification")
      await client.refresh()
      assert.equal(client.calls.at(-1).topic, "agent.notification")
    } finally { await fixture.close() }
  })
}

test("V2 recovery does not reuse an earlier observer's authoritative Working snapshot", async () => {
  const fixture = await recoveryFixture()
  const client = await fixture.open()
  try {
    await fixture.replace()
    const rpc = fixture.rpc()
    const { serverEpoch } = await rpc.hello({})
    await rpc.observe({
      clientID: "detached", terminalID: clsid, paneID: paneB,
      sessionID: "root", generation: 1, serverEpoch,
    })
    fixture.input.forms.push({ id: "form", sessionID: "root" })
    await client.refresh()
    assert.equal(client.calls.at(-1).topic, "agent.notification")
  } finally { await fixture.close() }
})

test("V2 a transient pending-input read promptly retries Attention without a heartbeat", async (t) => {
  const fixture = await recoveryFixture()
  const client = await fixture.open()
  let reads = 0
  t.mock.timers.enable({ apis: ["setTimeout"] })
  try {
    fixture.input.permissions.push({ id: "waiting", sessionID: "root" })
    fixture.sdk.context.permission.list = () => {
      if (++reads === 1) throw new Error("one transient read failure")
      return fixture.input.permissions
    }
    await fixture.sdk.event("permission.asked", { sessionID: "root", requestID: "waiting" })
    await tick()
    await client.stop.flush()
    assert.equal(reads, 1)
    assert.equal(client.calls.some((call) => call.topic === "agent.notification"), false)
    t.mock.timers.tick(100)
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.at(-1).topic, "agent.notification")
    assert.equal(reads, 2)
  } finally { await fixture.close() }
})

test("V2 pending-input retries are coalesced, bounded, and canceled on disposal", async (t) => {
  const fixture = await recoveryFixture()
  await fixture.open()
  let reads = 0
  const ready = deferred()
  const gate = deferred()
  t.mock.timers.enable({ apis: ["setTimeout"] })
  try {
    fixture.sdk.context.permission.list = async () => {
      if (++reads === 1) { ready.resolve(); await gate.promise }
      throw new Error("storage offline")
    }
    await fixture.sdk.event("permission.asked", { sessionID: "root" })
    await ready.promise
    for (let i = 0; i < 10; ++i) await fixture.sdk.event("form.opened", { sessionID: "root" })
    assert.equal(reads, 1)
    gate.resolve()
    await tick()
    for (const delay of [100, 500, 1000]) {
      t.mock.timers.tick(delay)
      await tick()
    }
    assert.equal(reads, 4)
    t.mock.timers.tick(10000)
    await tick()
    assert.equal(reads, 4)
    await fixture.sdk.event("permission.asked", { sessionID: "root" })
    await tick()
    assert.equal(reads, 5)
    await fixture.close()
    t.mock.timers.tick(10000)
    await tick()
    assert.equal(reads, 5)
  } finally { gate.resolve(); await fixture.close() }
})

test("V2 canceled ambiguous cleanup cannot poison the replacement epoch for its actual owner", async () => {
  const fixture = await recoveryFixture()
  let lost = true
  let secondOwner
  const first = await fixture.open((rpc) => ({
    ...rpc,
    async bind(input, ...rest) {
      const snapshot = await rpc.bind(input, ...rest)
      if (lost) { lost = false; throw { type: "rpc.unavailable", message: "lost initial reply" } }
      return snapshot
    },
  }))
  const second = await fixture.open((rpc) => ({
    ...rpc,
    async bind(input, ...rest) {
      const snapshot = await rpc.bind(input, ...rest)
      secondOwner = {
        clientID: input.clientID, terminalID: input.terminalID, paneID: input.paneID,
        sessionID: input.sessionID, generation: input.generation, serverEpoch: snapshot.serverEpoch,
      }
      return snapshot
    },
  }))
  try {
    await fixture.replace()
    first.home()
    await first.refresh()
    let ownerFailure
    try { await fixture.rpc().snapshot(secondOwner) }
    catch (error) { ownerFailure = error.type }
    await second.refresh()
    assert.equal(ownerFailure, "wt.binding_lost")
    assert.equal(second.calls.filter((call) => call.topic === "agent.session.start").length, 2)
  } finally { await fixture.close() }
})

test("V2 canceling a lost rebind preserves an older detached deletion observer", async () => {
  const fixture = await recoveryFixture()
  let lost = false
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(...args) {
      const snapshot = await rpc.bind(...args)
      if (lost) { lost = false; throw { type: "rpc.unavailable", message: "lost rebind reply" } }
      return snapshot
    },
  }))
  try {
    client.home()
    await client.refresh()
    lost = true
    client.go("root")
    await tick()
    await client.stop.flush()
    client.home()
    await client.refresh()
    await fixture.sdk.event("session.deleted", { sessionID: "root" })
    await tick()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.end").length, 1)
    assert.equal(client.failures.filter((failure) =>
      String(failure[0]).includes("detached session lookup failed")).length, 0)
  } finally { await fixture.close() }
})

test("V2 route A to B to C during release preserves the latest route's claim permit", async () => {
  const fixture = await recoveryFixture({
    sessions: Object.fromEntries(["a", "b", "c"].map((id) => [
      id, { id, title: id, location, time: { busy: 2 } },
    ])),
  })
  const ready = deferred()
  const gate = deferred()
  let blocked = true
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async unbind(...args) {
      if (blocked) { blocked = false; ready.resolve(); await gate.promise }
      return rpc.unbind(...args)
    },
  }), "a")
  try {
    client.go("b")
    await ready.promise
    client.go("c")
    gate.resolve()
    await client.refresh()
    assert.deepEqual(client.calls.filter((call) => call.topic === "agent.session.start")
      .map((call) => call.payload.session_id), ["a", "c"])
    assert.deepEqual(client.failures, [])
  } finally { gate.resolve(); await fixture.close() }
})

test("V2 missing recovery APIs still allow an initial request lost before reaching the handler to retry", async () => {
  const fixture = await recoveryFixture({
    sdk: { version: "2.4.0" },
    configure: (ctx) => { delete ctx.session.form },
  })
  let unavailable = true
  const requests = []
  const client = await fixture.open((rpc) => ({
    ...rpc,
    bind(input, ...rest) {
      requests.push(input)
      if (unavailable) {
        unavailable = false
        throw { type: "rpc.unavailable", message: "request did not reach handler" }
      }
      return rpc.bind(input, ...rest)
    },
  }))
  try {
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    assert.deepEqual(requests.map((request) => request.mode), ["claim", "retry"])
    assert.equal(requests[1].generation, requests[0].generation)
    assert.ok(requests[0].expectedEpoch)
    assert.equal(requests[1].expectedEpoch, requests[0].expectedEpoch)
    assert.equal(client.failures.length, 1)
    await fixture.replace()
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    assert.match(String(client.failures.at(-1)), /requires .*session\/input APIs/)
  } finally { await fixture.close() }
})

for (const replacement of [false, true]) {
  test(`V2 an epoch-fenced initial retry cannot take over after ${replacement ? "replacement" : "a same-epoch ABA"}`, async () => {
    const fixture = await recoveryFixture({ configure: (ctx) => { delete ctx.session.form } })
    let original
    let unavailable = true
    const client = await fixture.open((rpc) => ({
      ...rpc,
      bind(input, ...rest) {
        original = input
        if (unavailable) {
          unavailable = false
          throw { type: "rpc.unavailable", message: "request did not reach handler" }
        }
        return rpc.bind(input, ...rest)
      },
    }))
    try {
      if (replacement) await fixture.replace()
      else {
        const rpc = fixture.rpc()
        const input = { ...original, clientID: "competitor", paneID: paneB }
        const snapshot = await rpc.bind(input)
        await rpc.unbind({
          clientID: input.clientID, terminalID: clsid, paneID: paneB,
          sessionID: "root", generation: input.generation, serverEpoch: snapshot.serverEpoch,
        })
      }
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 0)
      client.view()
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    } finally { await fixture.close() }
  })
}

test("V2 cancellation fences pending binds and observers without mutating a vacant slot", async () => {
  const fixture = await recoveryFixture()
  const rpc = fixture.rpc()
  const { serverEpoch } = await rpc.hello({})
  const ready = deferred()
  const gate = deferred()
  const get = fixture.sdk.context.session.get
  let blocked = true
  fixture.sdk.context.session.get = async (input) => {
    if (blocked) { blocked = false; ready.resolve(); await gate.promise }
    return get(input)
  }
  const identity = {
    clientID: "canceled", terminalID: clsid, paneID: paneA, sessionID: "root", generation: 1,
  }
  const input = {
    ...identity, expectedEpoch: serverEpoch, mode: "claim",
    cwd: location.directory, title: "", running: true,
  }
  const pending = assert.rejects(rpc.bind(input), (error) => error.type === "wt.binding_not_current")
  try {
    await ready.promise
    assert.equal((await rpc.cancel(identity)).canceled, true)
    gate.resolve()
    await pending
    await assert.rejects(rpc.observe({ ...identity, serverEpoch }),
      (error) => error.type === "wt.binding_not_current")
    const next = { ...input, clientID: "current", mode: "retry" }
    const snapshot = await rpc.bind(next)
    assert.equal(snapshot.status, "working")
    const newer = { ...input, generation: 2 }
    await rpc.bind(newer)
    assert.equal((await rpc.cancel({ ...identity, serverEpoch })).canceled, false)
    assert.equal((await rpc.snapshot({ ...identity, generation: 2, serverEpoch })).status, "working")
  } finally { gate.resolve(); await pending; await fixture.close() }
})

for (const timing of ["during replacement", "after reattachment with missed signals"]) {
  test(`V2 recovering the current root renews a detached observer for deletion ${timing}`, async () => {
    const fixture = await recoveryFixture({
      sessions: Object.fromEntries(["a", "b"].map((id) => [
        id, { id, title: id, location, time: { busy: 2 } },
      ])),
    })
    const client = await fixture.open(undefined, "a")
    try {
      client.go("b")
      await client.refresh()
      await fixture.replace()
      if (timing !== "during replacement") await client.refresh()
      fixture.sdk.rpc.setSignalDelivery(false)
      delete fixture.sessions.a
      await fixture.sdk.event("session.deleted", { sessionID: "a" })
      await tick()
      await client.stop.flush()
      await client.refresh()
      assert.equal(client.calls.filter((call) =>
        call.topic === "agent.session.end" && call.payload.session_id === "a").length, 1)
      assert.deepEqual(client.calls.filter((call) => call.topic === "agent.session.start")
        .map((call) => call.payload.session_id), ["a", "b", "b"])
      assert.deepEqual(client.failures, [])
    } finally { await fixture.close() }
  })
}

for (const [name, info, input, expected] of [
  ["running", { time: { busy: 4, idle: 3 }, outcome: "failed" }, {}, "working"],
  ["succeeded", { time: { busy: 2, idle: 3 }, outcome: "succeeded" }, {}, "idle"],
  ["interrupted", { time: { busy: 2, idle: 3 }, outcome: "interrupted" }, {}, "idle"],
  ["failed", { time: { busy: 2, idle: 3 }, outcome: "failed" }, {}, "error"],
  ["permission", {}, { permissions: [{ id: "permission" }] }, "attention"],
  ["native form", {}, { forms: [{ id: "form" }] }, "attention"],
]) {
  test(`V2 reconstructs authoritative ${name} state after replacement`, async () => {
    const fixture = await recoveryFixture()
    const client = await fixture.open()
    try {
      await fixture.replace()
      Object.assign(fixture.info, info)
      Object.assign(fixture.input, input)
      await client.refresh()
      const start = client.calls.findLast((call) => call.topic === "agent.session.start")
      assert.equal(start.payload.running, ["working", "attention"].includes(expected))
      assert.equal(client.calls.at(-1).topic, {
        working: "agent.session.start", idle: "agent.stop", error: "agent.error", attention: "agent.notification",
      }[expected])
      assert.deepEqual(client.failures, [])
    } finally { await fixture.close() }
  })
}

test("V2 repeated replacement and a lost committed reply resume the same candidate before old-bound probing", async () => {
  const fixture = await recoveryFixture()
  let drop = false
  const generations = []
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(input, ...rest) {
      generations.push(input.generation)
      const result = await rpc.bind(input, ...rest)
      if (drop) { drop = false; throw { type: "rpc.unavailable", message: "lost reply" } }
      return result
    },
  }))
  try {
    await fixture.replace()
    fixture.info.time.idle = 3
    fixture.info.outcome = "succeeded"
    drop = true
    await client.refresh()
    await client.refresh()
    assert.equal(generations.at(-1), generations.at(-2))
    assert.equal(client.calls.at(-1).topic, "agent.stop")
    await fixture.replace()
    await client.refresh()
    assert.equal(client.calls.at(-1).topic, "agent.stop")
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 3)
  } finally { await fixture.close() }
})

test("V2 a missed eviction cannot turn reconnect or heartbeat into a takeover", async () => {
  const fixture = await recoveryFixture()
  const first = await fixture.open()
  fixture.sdk.rpc.setSignalDelivery(false)
  const second = await fixture.open()
  try {
    fixture.sdk.rpc.publish({ type: "server.connected", data: {} })
    await tick()
    await first.refresh()
    await second.refresh()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    assert.equal(second.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    first.view()
    await tick()
    await first.stop.flush()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 2)
    await second.refresh()
    assert.equal(second.calls.filter((call) => call.topic === "agent.session.start").length, 1)
  } finally { await fixture.close() }
})

test("V2 broadcast session.viewed is not a local handoff permit, including after server replacement", async () => {
  const fixture = await recoveryFixture()
  const first = await fixture.open()
  const second = await fixture.open()
  try {
    await first.stop.flush()
    for (const client of [first, second]) client.viewed()
    await first.refresh()
    await second.refresh()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    assert.equal(second.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    await fixture.replace()
    fixture.info.time.idle = 3
    fixture.info.outcome = "succeeded"
    for (const client of [first, second]) client.viewed()
    await first.refresh()
    await second.refresh()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    assert.equal(second.calls.filter((call) => call.topic === "agent.session.start").length, 2)
    assert.equal(second.calls.at(-1).topic, "agent.stop")
  } finally { await fixture.close() }
})

test("V2 recovery cannot claim an ABA slot after another owner binds and releases during bootstrap", async () => {
  const fixture = await recoveryFixture()
  let original
  await fixture.open((rpc) => ({
    ...rpc, bind(input, ...rest) { original = input; return rpc.bind(input, ...rest) },
  }))
  const ready = deferred()
  const gate = deferred()
  try {
    await fixture.replace()
    const rpc = fixture.rpc()
    const identity = {
      clientID: original.clientID, terminalID: clsid, paneID: paneA,
      sessionID: "root", generation: original.generation, serverEpoch: "old-epoch",
    }
    let epoch
    await assert.rejects(rpc.snapshot(identity), (error) => {
      epoch = error.data.serverEpoch
      return error.type === "wt.binding_lost"
    })
    let first = true
    fixture.sdk.context.permission.list = async () => {
      if (first) { first = false; ready.resolve(); await gate.promise }
      return []
    }
    const input = {
      ...original, generation: original.generation + 1,
      mode: "recover", serverEpoch: "old-epoch", expectedEpoch: epoch,
    }
    const pending = rpc.bind(input)
    const failed = assert.rejects(pending, (error) =>
      ["wt.hook_unavailable", "wt.binding_not_current"].includes(error.type))
    await ready.promise
    const competitor = { ...original, clientID: "competitor", paneID: paneB, expectedEpoch: epoch }
    const snapshot = await rpc.bind(competitor)
    const owner = {
      clientID: competitor.clientID, terminalID: clsid, paneID: paneB,
      sessionID: "root", generation: competitor.generation, serverEpoch: snapshot.serverEpoch,
    }
    assert.equal((await rpc.unbind(owner)).detached, true)
    await rpc.forget({ clientID: owner.clientID, serverEpoch: epoch, generation: owner.generation })
    gate.resolve()
    await failed
    await assert.rejects(rpc.bind({ ...input, mode: "retry" }), (error) => error.type === "wt.binding_not_current")
  } finally { gate.resolve(); await fixture.close() }
})

for (const cancel of ["home", "dispose"]) {
  test(`V2 ${cancel} cleans an initial committed bind whose reply was lost`, async () => {
    const fixture = await recoveryFixture()
    let lost = true
    let owner
    const client = await fixture.open((rpc) => ({
      ...rpc,
      async bind(input, ...rest) {
        const snapshot = await rpc.bind(input, ...rest)
        owner = {
          clientID: input.clientID, terminalID: input.terminalID, paneID: input.paneID,
          sessionID: input.sessionID, generation: input.generation, serverEpoch: snapshot.serverEpoch,
        }
        if (lost) { lost = false; throw { type: "rpc.unavailable", message: "lost initial reply" } }
        return snapshot
      },
    }))
    try {
      if (cancel === "home") {
        client.home()
        await client.refresh()
      } else await client.stop()
      await assert.rejects(fixture.rpc().snapshot(owner), (error) => error.type === "wt.binding_not_current")
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 0)
      if (cancel === "home") {
        client.view()
        await client.stop.flush()
        assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
      }
    } finally { await fixture.close() }
  })
}

test("V2 an ambiguous recovery can learn another replacement without a retry loop or stale revision", async () => {
  const fixture = await recoveryFixture()
  let drop = false
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(...args) {
      const snapshot = await rpc.bind(...args)
      if (drop) { drop = false; throw { type: "rpc.unavailable", message: "lost recovery reply" } }
      return snapshot
    },
  }))
  try {
    await fixture.replace()
    drop = true
    await client.refresh()
    await fixture.replace()
    fixture.info.time.idle = 3
    fixture.info.outcome = "succeeded"
    await client.refresh()
    await client.refresh()
    assert.equal(client.calls.at(-1).topic, "agent.stop")
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 2)
  } finally { await fixture.close() }
})

test("V2 a lost initial reply cannot reuse explicit transfer permission after takeover and release", async () => {
  const fixture = await recoveryFixture()
  let original
  let drop = true
  const client = await fixture.open((rpc) => ({
    ...rpc,
    async bind(input, ...rest) {
      original = input
      const snapshot = await rpc.bind(input, ...rest)
      if (drop) { drop = false; throw { type: "rpc.unavailable", message: "lost initial reply" } }
      return snapshot
    },
  }))
  try {
    const rpc = fixture.rpc()
    const competitor = { ...original, clientID: "competitor", paneID: paneB }
    const snapshot = await rpc.bind(competitor)
    await rpc.unbind({
      clientID: competitor.clientID, terminalID: clsid, paneID: paneB, sessionID: "root",
      generation: competitor.generation, serverEpoch: snapshot.serverEpoch,
    })
    await client.refresh()
    await client.refresh()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 0)
    client.view()
    await client.stop.flush()
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
  } finally { await fixture.close() }
})

test("V2 a newer explicit view survives rejection cleanup awaiting an older release", async () => {
  const fixture = await recoveryFixture()
  const ready = deferred()
  const gate = deferred()
  let blocked = true
  const first = await fixture.open((rpc) => ({
    ...rpc,
    async unbind(...args) {
      if (blocked) { blocked = false; ready.resolve(); await gate.promise }
      return rpc.unbind(...args)
    },
  }))
  try {
    fixture.sdk.rpc.setSignalDelivery(false)
    await fixture.open()
    const pending = first.refresh()
    await ready.promise
    first.view()
    gate.resolve()
    await pending
    await first.stop.flush()
    assert.equal(first.calls.filter((call) => call.topic === "agent.session.start").length, 2)
  } finally { gate.resolve(); await fixture.close() }
})

test("V2 a stale missing-state reply cannot delete a recreated root lifecycle", async () => {
  const fixture = await recoveryFixture()
  const client = await fixture.open()
  const ready = deferred()
  const gate = deferred()
  try {
    await fixture.replace()
    let reads = 0
    fixture.sdk.context.session.get = async () => {
      if (++reads === 2) {
        ready.resolve()
        await gate.promise
        throw { _tag: "Session.NotFoundError", sessionID: "root" }
      }
      return structuredClone(fixture.info)
    }
    const pending = client.refresh()
    await ready.promise
    await fixture.sdk.event("session.deleted", { sessionID: "root" })
    await fixture.sdk.event("session.created", { info: { ...fixture.info, directory: location.directory } })
    gate.resolve()
    await pending
    await client.refresh()
    assert.equal(client.calls.some((call) => call.topic === "agent.session.end"), false)
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 2)
  } finally { gate.resolve(); await fixture.close() }
})

for (const type of ["rpc.internal", "rpc.unavailable"]) {
  test(`V2 ${type} does not authorize recovery or release a healthy binding`, async () => {
    const fixture = await recoveryFixture()
    let binds = 0
    const client = await fixture.open((rpc) => ({
      ...rpc,
      bind(...args) { ++binds; return rpc.bind(...args) },
      snapshot() { throw { type, message: "not evidence of replacement" } },
    }))
    try {
      await client.refresh()
      await client.refresh()
      assert.equal(binds, 1)
      assert.equal(client.calls.some((call) => call.topic === "agent.session.unbind"), false)
      assert.equal(client.failures.length, 2)
    } finally { await fixture.close() }
  })
}

test("V2 completion during bootstrap rejects stale state and coalesces overlapping heartbeat work", async () => {
  const fixture = await recoveryFixture()
  const client = await fixture.open()
  const ready = deferred()
  const gate = deferred()
  try {
    await fixture.replace()
    let reads = 0
    fixture.sdk.context.permission.list = async () => {
      if (++reads === 1) { ready.resolve(); await gate.promise }
      return []
    }
    const pending = client.refresh()
    await ready.promise
    for (let i = 0; i < 50; ++i) for (const refresh of client.timers.values()) refresh()
    fixture.info.time.idle = 3
    fixture.info.outcome = "succeeded"
    await fixture.sdk.event("session.execution.succeeded", { sessionID: "root" })
    gate.resolve()
    await pending
    assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
    await client.refresh()
    assert.equal(client.calls.at(-1).topic, "agent.stop")
    assert.ok(reads <= 3, `expected coalesced reads, saw ${reads}`)
  } finally { gate.resolve(); await fixture.close() }
})

test("V2 pending native inputs survive replies and transient state reads until a clean heartbeat", async () => {
  const fixture = await recoveryFixture({ input: { forms: [{ id: "one" }, { id: "two" }] } })
  const client = await fixture.open()
  try {
    assert.equal(client.calls.at(-1).topic, "agent.notification")
    fixture.input.forms.pop()
    await fixture.sdk.event("form.replied", { sessionID: "root" })
    await client.refresh()
    assert.equal(client.calls.at(-1).topic, "agent.notification")
    fixture.input.forms.length = 0
    fixture.info.time.idle = 3
    fixture.info.outcome = "succeeded"
    const original = fixture.sdk.context.permission.list
    fixture.sdk.context.permission.list = () => { throw new Error("storage offline") }
    await fixture.sdk.event("form.cancelled", { sessionID: "root" })
    await client.refresh()
    assert.equal(client.calls.at(-1).topic, "agent.notification")
    fixture.sdk.context.permission.list = original
    await client.refresh()
    assert.equal(client.calls.at(-1).topic, "agent.stop")
  } finally { await fixture.close() }
})

for (const type of ["session.status", "session.idle", "session.execution.succeeded",
  "session.execution.interrupted", "session.execution.failed", "session.error"]) {
  test(`V2 authoritative ${type} preserves pending Attention when input lookup fails`, async () => {
    const fixture = await recoveryFixture({ input: { forms: [{ id: "pending" }] } })
    const client = await fixture.open()
    const api = type.startsWith("session.execution.") ? fixture.sdk.context.session.form : fixture.sdk.context.permission
    const list = api.list
    try {
      assert.equal(client.calls.at(-1).topic, "agent.notification")
      const signals = fixture.sdk.rpc.emitted.length
      fixture.info.time.idle = 3
      fixture.info.outcome = ["session.execution.failed", "session.error"].includes(type) ? "failed" : "succeeded"
      api.list = () => { throw new Error("pending input storage unavailable") }
      await fixture.sdk.event(type, { sessionID: "root", status: { type: "idle" }, error: "execution failed" })
      await tick()
      await client.stop.flush()
      assert.equal(client.calls.at(-1).topic, "agent.notification")
      assert.equal(fixture.sdk.rpc.emitted.length, signals)
      api.list = list
      await client.refresh()
      assert.equal(client.calls.at(-1).topic, "agent.notification")
      fixture.input.forms.length = 0
      await fixture.sdk.event("form.cancelled", { sessionID: "root" })
      await client.refresh()
      assert.equal(client.calls.at(-1).topic, fixture.info.outcome === "failed" ? "agent.error" : "agent.stop")
    } finally { api.list = list; await fixture.close() }
  })
}

for (const version of ["2.5.0", "2.4.0-backport", "2.5.1-beta.1", "3.0.0", "unknown", null]) {
  test(`V2 capable runtime ${version ?? "without app metadata"} recovers regardless of its version`, async () => {
    const fixture = await recoveryFixture({
      sdk: { version },
      configure: (ctx) => { if (version === null) delete ctx.app },
    })
    const client = await fixture.open()
    try {
      assert.equal(client.calls.at(-1).payload.running, true)
      await fixture.replace()
      fixture.info.time.idle = 3
      fixture.info.outcome = "succeeded"
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 2)
      assert.equal(client.calls.at(-1).topic, "agent.stop")
      assert.deepEqual(client.failures, [])
    } finally { await fixture.close() }
  })
}

for (const [name, info, input] of [
  ["primitive timestamps", { time: "unknown" }, {}],
  ["array timestamps", { time: [] }, {}],
  ["unknown outcome", { outcome: "unknown" }, {}],
  ["invalid pending inputs", {}, { forms: {} }],
]) {
  test(`V2 available APIs with ${name} cannot commit recovered Idle state`, async () => {
    const fixture = await recoveryFixture({ sdk: { version: "unknown" } })
    const client = await fixture.open()
    try {
      await fixture.replace()
      Object.assign(fixture.info, info)
      Object.assign(fixture.input, input)
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
      assert.equal(client.calls.some((call) => call.topic === "agent.stop"), false)
      assert.ok(client.failures.some((failure) => String(failure).includes("pane sync failed")))
      Object.assign(fixture.info, { time: { busy: 2, idle: 3 }, outcome: "succeeded" })
      fixture.input.forms = []
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 2)
      assert.equal(client.calls.at(-1).topic, "agent.stop")
    } finally { await fixture.close() }
  })
}

for (const scenario of ["missing permissions", "missing forms", "missing permission namespace", "missing form namespace"]) {
  test(`V2 ${scenario} preserves ordinary binding without stale-hint replacement recovery`, async () => {
    const fixture = await recoveryFixture({
      configure: (ctx) => {
        if (scenario === "missing permissions") delete ctx.permission.list
        if (scenario === "missing forms") delete ctx.session.form.list
        if (scenario === "missing permission namespace") delete ctx.permission
        if (scenario === "missing form namespace") delete ctx.session.form
      },
    })
    const client = await fixture.open()
    try {
      assert.equal(client.calls.at(-1).topic, "agent.session.start")
      await fixture.replace()
      fixture.info.time.idle = 3
      await client.refresh()
      await client.refresh()
      assert.equal(client.calls.filter((call) => call.topic === "agent.session.start").length, 1)
      assert.equal(client.failures.length, 1)
      assert.match(String(client.failures[0]), /requires .*session\/input APIs/)
    } finally { await fixture.close() }
  })
}

test("V2 RPC fixture serializes declared errors and masks undeclared exceptions and invalid error data", async () => {
  const sdk = createContext()
  const definition = {
    id: "errors",
    methods: {
      call: {
        input: { type: "object" }, output: { type: "object" },
        errors: { "test.failure": { type: "object", properties: {}, additionalProperties: false } },
      },
    },
  }
  for (const [handler, type] of [
    [(_, ctx) => ctx.error("test.failure", "expected", {}), "test.failure"],
    [() => { throw new Error("secret defect detail") }, "rpc.internal"],
    [(_, ctx) => ctx.error("undeclared", "hidden", {}), "rpc.internal"],
    [(_, ctx) => ctx.error("test.failure", "hidden", { extra: 1 }), "rpc.internal"],
  ]) {
    const registration = await sdk.rpc.server.register(definition, { call: handler })
    try {
      await assert.rejects(sdk.client.rpc(definition).call({}), (error) =>
        !(error instanceof Error) && error.type === type &&
        (type !== "rpc.internal" || error.message === "RPC call failed"))
    } finally { await registration.dispose() }
  }
})
