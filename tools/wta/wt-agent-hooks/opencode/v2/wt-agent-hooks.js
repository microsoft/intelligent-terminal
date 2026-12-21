// Managed by Intelligent Terminal: wt-agent-hooks
// OpenCode API variant: v2

import { appendFileSync, mkdirSync } from "node:fs"
import { bindingRpc } from "./rpc.js"

function eventMessage(value) {
  if (typeof value === "string") return value
  if (value && typeof value === "object") {
    if (typeof value.message === "string") return value.message
    if (typeof value.data?.message === "string") return value.data.message
    if (typeof value.name === "string") return value.name
  }
  return ""
}

// Every other CLI reaches the bridge through a shell, so `CreateProcess`
// resolves the `wtcli.exe` on PATH — which is the MSIX app-execution alias, a
// zero-byte reparse point. This plugin spawns an argv array instead, and Bun
// does its own PATH lookup, which rejects the alias outright ("Executable not
// found in $PATH"). Terminal injects the real path for exactly this case;
// falling back to the bare name keeps unpackaged dev builds working, where the
// name resolves to an ordinary file.
function bridgeCommand() {
  const injected = process.env.WTCLI_PATH
  return injected && injected.length > 0 ? injected : "wtcli.exe"
}

// A spawn failure here must never disturb OpenCode, but it must not be
// invisible either: this exact failure shipped once and left no trace anywhere,
// because the handler was empty.
//
// Written straight to a file rather than reported through the bridge, because
// the thing being reported IS the bridge being unreachable — any channel that
// went through wtcli or the protocol server would fail for the same reason.
// Terminal already injects the directory, and the bug report tars that tree
// recursively.
function noteFailure(topic, error, operation = "bridge spawn") {
  try {
    const dir = process.env.WTA_HOOK_LOG_DIR
    if (!dir) return
    // The directory is created by whichever wta or Terminal component logs
    // first, so it usually exists — but "usually" is not good enough here.
    // The states where this note matters most are the degraded ones (wta never
    // started, blocked by policy), which are exactly the states where nothing
    // has created it yet, and `appendFileSync` fails with ENOENT straight into
    // the catch below. Recursive mkdir is idempotent, so pay it every time.
    mkdirSync(dir, { recursive: true })
    const message = error && error.message ? error.message : String(error)
    const line = `${new Date().toISOString()} opencode ${operation} failed topic=${topic} cmd=${bridgeCommand()} err=${message}\n`
    appendFileSync(`${dir}\\hook-trace.log`, line)
  } catch {
    // Diagnostics are best effort; never let them become the failure.
  }
}

function enabled() {
  return (
    process.platform === "win32" &&
    Boolean(process.env.WT_COM_CLSID) &&
    Boolean(process.env.WT_SESSION) &&
    process.env.OPENCODE_CLIENT !== "acp"
  )
}

function confirmedMissingSession(error, sessionID) {
  // The Promise plugin adapter can wrap typed lookup failures in FiberFailure.
  const cause = error?.[Symbol.for("effect/Runtime/FiberFailure/Cause")]
  const failure = cause?._tag === "Fail" ? cause.error ?? cause.failure : error
  return failure?._tag === "Session.NotFoundError" && failure.sessionID === sessionID
}

const WtAgentHooks = async ({ directory, resolveSession, ownsPane = true, deliver, onSession }) => {
  const rootSessions = new Map()
  const childSessions = new Set()
  const sessionStates = new Map()
  let disposed = false
  const active = ownsPane ? enabled() : true
  function emit(topic, sessionID, payload = {}) {
    if (!active || !sessionID) return

    if (deliver) {
      deliver(topic, sessionID, payload)
      return
    }
    try {
      const child = Bun.spawn({
        cmd: [
          bridgeCommand(),
          "agent-hook",
          "--cli-source",
          "opencode",
          "--event",
          topic,
        ],
        stdin: new TextEncoder().encode(
          JSON.stringify({
            session_id: sessionID,
            cwd: rootSessions.get(sessionID)?.cwd || directory,
            ...payload,
            ...(ownsPane ? {} : { pane_owner: false }),
          }),
        ),
        stdout: "ignore",
        stderr: "ignore",
        windowsHide: true,
      })
      void child.exited.catch(() => {})
    } catch (error) {
      // Session tracking must never affect OpenCode's own execution.
      noteFailure(topic, error)
    }
  }

  function rememberSession(info) {
    if (disposed || !info?.id) return false
    sessionState(info.id)
    if (info.parentID) {
      childSessions.add(info.id)
      rootSessions.delete(info.id)
      return false
    }

    childSessions.delete(info.id)
    const previous = rootSessions.get(info.id)
    const session = {
      cwd: info.directory || previous?.cwd || directory,
      title: info.title || previous?.title || "",
    }
    rootSessions.set(info.id, session)
    onSession?.(info.id, session, previous)
    if (ownsPane && previous && session.cwd !== previous.cwd) {
      emit("agent.cwd.changed", info.id, { cwd: session.cwd })
    }
    if (ownsPane && (!previous || (info.title && info.title !== previous.title))) {
      emit("agent.session.start", info.id, {
        cwd: session.cwd,
        title: session.title,
      })
    }
    return true
  }

  function isRootSession(sessionID) {
    return !disposed && rootSessions.has(sessionID) && !childSessions.has(sessionID)
  }

  function sessionState(sessionID) {
    let state = sessionStates.get(sessionID)
    if (!state) {
      state = {}
      sessionStates.set(sessionID, state)
    }
    return state
  }

  function isCurrentSession(sessionID, state) {
    return !disposed && state !== undefined && sessionStates.get(sessionID) === state
  }

  async function ensureSession(sessionID) {
    if (!active || disposed || !sessionID) return
    const state = sessionState(sessionID)
    if (!rootSessions.has(sessionID) && !childSessions.has(sessionID)) {
      // Share one lookup per lifecycle. Deletion removes its token, so a
      // delayed result cannot recreate a deleted or subsequently reused ID.
      state.lookup ??= (async () => {
        try {
          const info = await resolveSession(sessionID)
          if (isCurrentSession(sessionID, state)) {
            rememberSession({ ...info, directory: info.location?.directory })
          }
        } catch (error) {
          if (isCurrentSession(sessionID, state)) {
            state.missing = confirmedMissingSession(error, sessionID)
            if (!state.missing) noteFailure("session.get", error, "session lookup")
          }
        }
      })()
      await state.lookup
      if (!isCurrentSession(sessionID, state)) return
      if (!rootSessions.has(sessionID) && !childSessions.has(sessionID)) {
        sessionStates.delete(sessionID)
        return state
      }
    }
    return state
  }

  return {
    ensureRoot: async (sessionID) => {
      const state = await ensureSession(sessionID)
      return {
        root: isRootSession(sessionID), missing: state?.missing === true,
        child: childSessions.has(sessionID), token: state,
      }
    },
    rootToken: (sessionID) => isRootSession(sessionID) ? sessionStates.get(sessionID) : undefined,
    "chat.message": async (input) => {
      const sessionID = input.sessionID
      if (!sessionID) return
      if (disposed) return

      if (resolveSession && !isCurrentSession(sessionID, await ensureSession(sessionID))) return

      if (!resolveSession && !childSessions.has(sessionID) && !rootSessions.has(sessionID)) {
        rootSessions.set(sessionID, { cwd: directory, title: "" })
      }
      if (isRootSession(sessionID)) {
        // Rebind an existing OpenCode session when the user returns to it.
        if (ownsPane) {
          emit("agent.session.start", sessionID, {
            cwd: rootSessions.get(sessionID).cwd,
          })
        }
        emit("agent.prompt.submit", sessionID)
      }
    },

    "tool.execute.before": async (input, output) => {
      if (resolveSession && !isCurrentSession(input.sessionID, await ensureSession(input.sessionID))) return
      if (!isRootSession(input.sessionID)) return
      emit("agent.tool.starting", input.sessionID, {
        tool_name: input.tool,
        tool_input: output.args,
      })
    },

    event: async ({ event }) => {
      if (disposed) return
      const properties = event.properties || event.data || {}

      switch (event.type) {
        case "session.created":
        case "session.updated":
          rememberSession(properties.info || {
            id: properties.sessionID,
            parentID: properties.parentID,
            directory: properties.location?.directory,
            title: properties.title,
          })
          return
        case "session.renamed":
          if (isRootSession(properties.sessionID)) {
            rememberSession({ id: properties.sessionID, title: properties.title })
          }
          return
        case "session.moved":
          if (isRootSession(properties.sessionID) && properties.location?.directory) {
            rememberSession({ id: properties.sessionID, directory: properties.location.directory })
          }
          return
        case "session.status": {
          if (!isRootSession(properties.sessionID)) return
          if (properties.status?.type === "idle") {
            emit("agent.stop", properties.sessionID)
          } else if (properties.status?.type === "busy" || properties.status?.type === "retry") {
            emit("agent.prompt.submit", properties.sessionID)
          }
          return
        }
        case "session.idle":
        case "session.execution.succeeded":
        case "session.execution.interrupted":
          if (isRootSession(properties.sessionID)) {
            emit("agent.stop", properties.sessionID)
          }
          return
        case "session.error":
        case "session.execution.failed":
          if (properties.sessionID && isRootSession(properties.sessionID)) {
            emit("agent.error", properties.sessionID, {
              error: eventMessage(properties.error) || "OpenCode session error",
            })
          }
          return
        case "session.deleted": {
          const sessionID = properties.info?.id || properties.sessionID
          sessionStates.delete(sessionID)
          if (sessionID && isRootSession(sessionID)) {
            emit("agent.session.end", sessionID, { reason: "deleted" })
          }
          rootSessions.delete(sessionID)
          childSessions.delete(sessionID)
          return
        }
        case "permission.asked":
        case "question.asked":
          if (isRootSession(properties.sessionID)) {
            emit("agent.notification", properties.sessionID, {
              message:
                event.type === "permission.asked"
                  ? `Permission required: ${properties.permission || properties.action || "tool use"}`
                  : "OpenCode is waiting for input",
            })
          }
          return
        case "permission.replied":
        case "question.replied":
          if (isRootSession(properties.sessionID)) {
            emit("agent.prompt.submit", properties.sessionID)
          }
          return
      }
    },

    dispose: async () => {
      if (disposed) return
      disposed = true
      sessionStates.clear()
      if (ownsPane) {
        for (const sessionID of rootSessions.keys()) {
          emit("agent.session.end", sessionID, { reason: "OpenCode exited" })
        }
      }
      rootSessions.clear()
      childSessions.clear()
    },
  }
}

export default {
  id: "wt-agent-hooks",
  async setup(ctx) {
    if (process.platform !== "win32") return

    const directory = ctx.location.directory
    const bindings = new Map()
    const clients = new Map()
    const observed = new Map()
    const snapshots = new Map()
    const serverEpoch = crypto.randomUUID()
    const recoverySupported = typeof ctx.session.get === "function" &&
      typeof ctx.permission?.list === "function" && typeof ctx.session.form?.list === "function"
    const slotChanges = new Map()
    const clientChanges = new Map()
    const attempts = new Map()
    const eventVersions = new Map()
    const dirty = new Set()
    const rebuilds = new Map()
    const retryDelays = [100, 500, 1000]
    let revision = 0
    let delivery = Promise.resolve()
    let disposed = false
    let registration

    class HookFailure extends Error {
      constructor(type, message) { super(message); this.type = type }
    }
    const fail = (type, message) => { throw new HookFailure(type, message) }
    const unavailable = () => fail("wt.hook_unavailable", "OpenCode hook state changed; retry later")
    const notCurrent = () => fail("wt.binding_not_current", "OpenCode pane binding is no longer current")
    const changed = (map, key) => map.set(key, (map.get(key) ?? 0) + 1)
    const snapshotFor = (sessionID) => ({ ...snapshots.get(sessionID), serverEpoch, recoverySupported })
    const sameOwner = (a, b) => Boolean(a && b &&
      ["serverEpoch", "clientID", "terminalID", "paneID", "sessionID", "generation"]
        .every((key) => a[key] === b[key]))
    function method(handler) {
      return async (input, context) => {
        try { return await handler(input) }
        catch (error) {
          if (!(error instanceof HookFailure)) throw error
          return context.error(error.type, error.message, { serverEpoch, recoverySupported })
        }
      }
    }

    function enqueue(topic, sessionID, payload = {}) {
      const previous = snapshots.get(sessionID) ?? {
        revision: 0, status: "unknown", cwd: "", title: "", error: "", notification: "",
      }
      const next = { ...previous, revision: ++revision }
      switch (topic) {
        case "agent.session.renamed":
          next.title = payload.title
          break
        case "agent.cwd.changed":
          next.cwd = payload.cwd
          break
        case "agent.prompt.submit":
        case "agent.tool.starting":
          next.status = "working"
          next.error = ""
          next.notification = ""
          break
        case "agent.stop":
          next.status = "idle"
          next.error = ""
          next.notification = ""
          break
        case "agent.notification":
          next.status = "attention"
          next.notification = payload.message
          break
        case "agent.error":
          next.status = "error"
          next.error = payload.error
          break
        case "agent.session.end":
          next.status = "deleted"
          break
      }
      snapshots.set(sessionID, next)
      const owners = topic === "agent.session.end"
        ? [...observed.values()].flatMap((sessions) => {
          const owner = sessions.get(sessionID)
          return owner ? [owner] : []
        })
        : [...bindings.values()].filter((owner) => owner.sessionID === sessionID)
      delivery = delivery.then(async () => {
        for (const owner of owners) {
          await registration.events.emit("signal", {
            ...owner, serverEpoch, revision: next.revision, topic, payload,
          })
        }
      }).catch((error) => noteFailure(topic, error, "RPC event"))
    }

    function remember(sessionID, session, previous) {
      if (previous?.cwd !== session.cwd) enqueue("agent.cwd.changed", sessionID, { cwd: session.cwd })
      if (session.title && previous?.title !== session.title) {
        enqueue("agent.session.renamed", sessionID, { title: session.title })
      }
    }

    const hooks = await WtAgentHooks({
      directory,
      resolveSession: (sessionID) => ctx.session.get({ sessionID }),
      ownsPane: false,
      deliver: enqueue,
      onSession: remember,
    })
    async function ensureRootOrReportDeletion(sessionID) {
      if (snapshots.get(sessionID)?.status === "deleted") return hooks.rootToken(sessionID)
      const lookup = await hooks.ensureRoot(sessionID)
      if (disposed) unavailable()
      if (lookup.root && hooks.rootToken(sessionID) !== lookup.token) unavailable()
      if (!lookup.root && snapshots.get(sessionID)?.status !== "deleted") {
        if (lookup.child) fail("wt.invalid_root", "OpenCode pane requires a root session")
        if (!lookup.missing) fail("wt.session_lookup_unavailable", "OpenCode root lookup is temporarily unavailable")
        enqueue("agent.session.end", sessionID, { reason: "deleted" })
      }
      return hooks.rootToken(sessionID)
    }
    function ownerKey(terminalID, sessionID) {
      return `${terminalID}\0${sessionID}`
    }
    function isOwner(input) {
      const owner = bindings.get(ownerKey(input.terminalID, input.sessionID))
      return sameOwner(owner, input)
    }
    function lostOrReplaced(input) {
      const key = ownerKey(input.terminalID, input.sessionID)
      if (input.serverEpoch !== serverEpoch && !bindings.has(key) && !clients.has(input.clientID) &&
          !slotChanges.has(key) && !clientChanges.has(input.clientID)) {
        fail("wt.binding_lost", "OpenCode hook server was replaced")
      }
      notCurrent()
    }
    function checkOwner(input) {
      if (disposed) unavailable()
      if (!isOwner(input)) lostOrReplaced(input)
    }
    function removeOwner(owner) {
      const key = ownerKey(owner.terminalID, owner.sessionID)
      if (sameOwner(bindings.get(key), owner)) {
        bindings.delete(key)
        changed(slotChanges, key)
      }
      if (sameOwner(clients.get(owner.clientID), owner)) {
        clients.delete(owner.clientID)
        changed(clientChanges, owner.clientID)
      }
    }
    async function readState(sessionID) {
      try {
        return await ctx.session.get({ sessionID })
      } catch (error) {
        if (confirmedMissingSession(error, sessionID)) return
        noteFailure("session.get", error, "session lookup")
        fail("wt.session_lookup_unavailable", "OpenCode session state is temporarily unavailable")
      }
    }
    const facts = (info) => JSON.stringify([
      info?.id, info?.parentID, info?.location, info?.title, info?.time?.busy, info?.time?.idle, info?.outcome,
    ])
    async function rebuild(sessionID) {
      const token = hooks.rootToken(sessionID)
      if (!token || disposed) unavailable()
      const eventVersion = eventVersions.get(sessionID)
      const prior = snapshots.get(sessionID)
      const check = () => {
        if (disposed || hooks.rootToken(sessionID) !== token ||
            eventVersions.get(sessionID) !== eventVersion || snapshots.get(sessionID) !== prior) unavailable()
      }
      const first = await readState(sessionID)
      check()
      if (!first) {
        enqueue("agent.session.end", sessionID, { reason: "deleted" })
        return
      }
      let permissions, forms
      try {
        permissions = await ctx.permission.list({ sessionID })
        forms = await ctx.session.form.list({ sessionID })
      } catch (error) {
        noteFailure("pending input", error, "session lookup")
        fail("wt.session_lookup_unavailable", "OpenCode pending input is temporarily unavailable")
      }
      const last = await readState(sessionID)
      check()
      if (!last) {
        enqueue("agent.session.end", sessionID, { reason: "deleted" })
        return
      }
      if (facts(first) !== facts(last)) unavailable()
      if (last.parentID || last.id !== sessionID || last.location?.directory !== directory) {
        fail("wt.invalid_root", "OpenCode pane requires a root in the current location")
      }
      if (!last.time || typeof last.time !== "object" || Array.isArray(last.time) ||
          !Array.isArray(permissions) || !Array.isArray(forms) ||
          (last.outcome !== undefined && !["succeeded", "failed", "interrupted"].includes(last.outcome)) ||
          [last.time.busy, last.time.idle].some((time) => time !== undefined && !Number.isFinite(time))) {
        fail("wt.session_lookup_unavailable", "OpenCode returned invalid current session state")
      }
      const working = last.time.busy !== undefined &&
        (last.time.idle === undefined || last.time.busy > last.time.idle)
      const status = permissions.length || forms.length ? "attention" :
        working ? "working" : last.outcome === "failed" ? "error" : "idle"
      const current = snapshots.get(sessionID)
      if (current.cwd !== last.location.directory) {
        enqueue("agent.cwd.changed", sessionID, { cwd: last.location.directory })
      }
      if (current.title !== (last.title || "")) {
        enqueue("agent.session.renamed", sessionID, { title: last.title || "" })
      }
      if (current.status !== status) {
        if (status === "attention") enqueue("agent.notification", sessionID, { message: "OpenCode is waiting for input" })
        else if (status === "working") enqueue("agent.prompt.submit", sessionID)
        else if (status === "error") enqueue("agent.error", sessionID, { error: "OpenCode session error" })
        else enqueue("agent.stop", sessionID)
      }
      dirty.delete(sessionID)
    }
    function queueRebuild(sessionID, retry = 0) {
      const token = hooks.rootToken(sessionID)
      if (disposed || !token) return
      const previous = rebuilds.get(sessionID)
      if (previous?.token === token && previous.pending) return
      if (previous?.timer) clearTimeout(previous.timer)
      const state = { token, pending: true }
      rebuilds.set(sessionID, state)
      delivery = delivery.then(async () => {
        if (!disposed && rebuilds.get(sessionID) === state &&
            hooks.rootToken(sessionID) === token && dirty.has(sessionID)) await rebuild(sessionID)
      }).then(() => {
        if (rebuilds.get(sessionID) === state) rebuilds.delete(sessionID)
      }).catch((error) => {
        noteFailure("state reconciliation", error, "session lookup")
        if (rebuilds.get(sessionID) !== state) return
        if (disposed || hooks.rootToken(sessionID) !== token ||
            !dirty.has(sessionID) || retry >= retryDelays.length) {
          rebuilds.delete(sessionID)
          return
        }
        state.pending = false
        state.timer = setTimeout(() => {
          if (rebuilds.get(sessionID) !== state) return
          rebuilds.delete(sessionID)
          if (hooks.rootToken(sessionID) === token) queueRebuild(sessionID, retry + 1)
        }, retryDelays[retry])
        state.timer.unref?.()
      })
    }
    async function prepare(sessionID, authoritative = false) {
      const token = await ensureRootOrReportDeletion(sessionID)
      if (disposed || hooks.rootToken(sessionID) !== token) unavailable()
      if (snapshots.get(sessionID)?.status === "deleted") {
        return { sessionID, token, snapshot: snapshots.get(sessionID) }
      }
      if (!token) unavailable()
      if (recoverySupported && (authoritative || dirty.has(sessionID) || snapshots.get(sessionID)?.status === "unknown")) {
        await rebuild(sessionID)
      }
      if (disposed || hooks.rootToken(sessionID) !== token) unavailable()
      return { sessionID, token, snapshot: snapshots.get(sessionID) }
    }
    function checkPrepared({ sessionID, token, snapshot }) {
      if (disposed || hooks.rootToken(sessionID) !== token || snapshots.get(sessionID) !== snapshot) unavailable()
    }
    async function bind(input) {
      if (disposed) unavailable()
      const key = ownerKey(input.terminalID, input.sessionID)
      if (input.expectedEpoch && input.expectedEpoch !== serverEpoch) lostOrReplaced(input)
      const owner = {
        clientID: input.clientID, terminalID: input.terminalID, paneID: input.paneID,
        sessionID: input.sessionID, generation: input.generation, serverEpoch,
      }
      let attempt = attempts.get(input.clientID)
      if (attempt && input.generation < attempt.owner.generation) notCurrent()
      if (attempt?.owner.generation === input.generation) {
        if (!sameOwner(attempt.owner, owner)) notCurrent()
        if (isOwner(owner)) {
          const prepared = await prepare(input.sessionID, true)
          checkOwner(owner)
          checkPrepared(prepared)
          return snapshotFor(input.sessionID)
        }
        if (attempt.completed) notCurrent()
        if (attempt.pending) return attempt.pending
      } else {
        const explicit = !input.mode || input.mode === "claim"
        if (!explicit) {
          const initialRetry = input.mode === "retry" && !input.serverEpoch && input.expectedEpoch === serverEpoch
          if (!recoverySupported && !initialRetry) {
            fail("wt.recovery_unsupported", "OpenCode session/input recovery APIs are required")
          }
          if (input.mode === "recover" && input.serverEpoch === serverEpoch) notCurrent()
          if (bindings.has(key) || clients.has(input.clientID) ||
              slotChanges.has(key) || clientChanges.has(input.clientID)) notCurrent()
        }
        attempt = {
          owner, completed: false,
          slotVersion: slotChanges.get(key), clientVersion: clientChanges.get(input.clientID),
        }
        attempts.set(input.clientID, attempt)
      }
      const work = async () => {
        const prepared = await prepare(input.sessionID, true)
        if (disposed) unavailable()
        if (attempts.get(input.clientID) !== attempt || slotChanges.get(key) !== attempt.slotVersion ||
            clientChanges.get(input.clientID) !== attempt.clientVersion) notCurrent()
        checkPrepared(prepared)
        if (snapshots.get(input.sessionID)?.status === "deleted") {
          attempt.completed = true
          return snapshotFor(input.sessionID)
        }
        const prior = clients.get(input.clientID)
        if (prior) removeOwner(prior)
        const previous = bindings.get(key)
        if (previous) {
          removeOwner(previous)
          if (previous.clientID !== input.clientID) {
            delivery = delivery.then(() => registration.events.emit("signal", {
              ...previous, revision: snapshots.get(input.sessionID)?.revision ?? 0,
              topic: "agent.session.unbind", payload: {},
            })).catch((error) => noteFailure("agent.session.unbind", error, "RPC event"))
          }
        }
        bindings.set(key, owner)
        clients.set(input.clientID, owner)
        changed(slotChanges, key)
        changed(clientChanges, input.clientID)
        if (!observed.has(input.clientID)) observed.set(input.clientID, new Map())
        observed.get(input.clientID).set(input.sessionID, owner)
        attempt.completed = true
        const snapshot = snapshots.get(input.sessionID)
        if (snapshot.status === "unknown") snapshot.status = input.running ? "working" : "idle"
        return { ...snapshotFor(input.sessionID), cwd: snapshot.cwd || input.cwd, title: snapshot.title || input.title }
      }
      attempt.pending = work()
      try { return await attempt.pending }
      finally { attempt.pending = undefined }
    }
    registration = await ctx.rpc.register(bindingRpc, {
      hello: method(async () => {
        if (disposed) unavailable()
        return { serverEpoch, recoverySupported }
      }),
      bind: method(bind),
      cancel: method(async (input) => {
        if (disposed) unavailable()
        if (input.serverEpoch && input.serverEpoch !== serverEpoch) return { canceled: false }
        const attempt = attempts.get(input.clientID)
        if (attempt && attempt.owner.generation > input.generation) return { canceled: false }
        const owner = { ...input, serverEpoch }
        if (attempt?.owner.generation === input.generation && !sameOwner(attempt.owner, owner)) notCurrent()
        if (isOwner(owner)) removeOwner(owner)
        attempts.set(input.clientID, { owner, completed: true, canceled: true })
        const subscriptions = observed.get(input.clientID)
        if (sameOwner(subscriptions?.get(input.sessionID), owner)) {
          subscriptions.delete(input.sessionID)
          if (!subscriptions.size) observed.delete(input.clientID)
        }
        return { canceled: true }
      }),
      unbind: method(async (input) => {
        const detached = isOwner(input)
        if (detached) removeOwner(input)
        return { detached }
      }),
      snapshot: method(async (input) => {
        checkOwner(input)
        const prepared = await prepare(input.sessionID)
        checkOwner(input)
        checkPrepared(prepared)
        return snapshotFor(input.sessionID)
      }),
      observe: method(async (input) => {
        if (disposed) unavailable()
        const previous = observed.get(input.clientID)?.get(input.sessionID)
        const clientVersion = clientChanges.get(input.clientID)
        const prepared = await prepare(input.sessionID)
        if (disposed) unavailable()
        if (observed.get(input.clientID)?.get(input.sessionID) !== previous ||
            clientChanges.get(input.clientID) !== clientVersion) notCurrent()
        checkPrepared(prepared)
        if (!observed.has(input.clientID)) observed.set(input.clientID, new Map())
        const subscriptions = observed.get(input.clientID)
        if ((subscriptions.get(input.sessionID)?.generation ?? 0) > input.generation) {
          notCurrent()
        }
        const issued = attempts.get(input.clientID)
        if (issued && (issued.owner.generation > input.generation ||
            issued.canceled && issued.owner.generation === input.generation)) {
          const current = subscriptions.get(input.sessionID)
          if (!sameOwner(current, input)) notCurrent()
        }
        subscriptions.set(input.sessionID, { ...input, serverEpoch })
        return snapshotFor(input.sessionID)
      }),
      forget: method(async ({ clientID, serverEpoch: epoch, generation }) => {
        if (epoch !== serverEpoch || (attempts.get(clientID)?.owner.generation ?? 0) > generation) return {}
        const owner = clients.get(clientID)
        if (owner) removeOwner(owner)
        changed(clientChanges, clientID)
        const attempt = attempts.get(clientID)
        if (attempt) attempt.completed = true
        observed.delete(clientID)
        return {}
      }),
    })
    await ctx.session.hook("prompt", (event) => {
      changed(eventVersions, event.sessionID)
      if (recoverySupported) dirty.add(event.sessionID)
      return hooks["chat.message"](event)
    })
    await ctx.tool.hook("execute.before", (event) => {
      changed(eventVersions, event.sessionID)
      if (recoverySupported) dirty.add(event.sessionID)
      return hooks["tool.execute.before"](event, { args: event.input })
    })

    const controller = new AbortController()
    const events = (async () => {
      try {
        for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
          if (controller.signal.aborted) break
          // The public stream can include events from other locations. Each
          // plugin instance only owns sessions in its own location.
          if (event.location && (
            event.location.directory !== directory ||
            event.location.workspaceID !== ctx.location.workspaceID
          )) continue
          const data = event.data || event.properties || {}
          const sessionID = data.sessionID || data.info?.id || data.form?.sessionID
          if (sessionID) changed(eventVersions, sessionID)
          if (event.type === "session.created" && snapshots.get(sessionID)?.status === "deleted") {
            snapshots.delete(sessionID)
          }
          if (event.type === "session.deleted" && !hooks.rootToken(sessionID)) {
            enqueue("agent.session.end", sessionID, { reason: "deleted" })
          }
          const pendingEvent = /^(permission|question|form)\./.test(event.type)
          if (!(recoverySupported && pendingEvent)) await hooks.event({ event })
          if (recoverySupported && sessionID && hooks.rootToken(sessionID) &&
              (pendingEvent || /^session\.(status|idle|execution\.)/.test(event.type))) {
            dirty.add(sessionID)
            queueRebuild(sessionID)
          }
        }
      } catch (error) {
        if (!controller.signal.aborted) noteFailure("event.subscribe", error, "event subscription")
      }
    })()

    return async () => {
      disposed = true
      controller.abort()
      for (const state of rebuilds.values()) clearTimeout(state.timer)
      rebuilds.clear()
      await hooks.dispose()
      await events
      await delivery
      await registration.dispose()
      bindings.clear()
      clients.clear()
      observed.clear()
    }
  },
}
