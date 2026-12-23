// Managed by Intelligent Terminal: wt-agent-hooks
import { createEffect, createRoot } from "solid-js";
import { bindingRpc } from "./rpc.js";

async function bridge(topic, sessionID, data) {
  const executable = process.env.WTCLI_PATH || "wtcli.exe";
  const child = Bun.spawn({
    cmd: [executable, "agent-hook", "--cli-source", "opencode", "--event", topic],
    stdin: new TextEncoder().encode(JSON.stringify({ session_id: sessionID, ...data })),
    stdout: "ignore",
    stderr: "ignore",
    windowsHide: true,
  });
  const code = await child.exited;
  if (code !== 0) throw new Error(`wt-agent-hooks: ${topic} exited with ${code}`);
}

export default {
  id: "wt-agent-hooks",
  setup(context) {
    if (
      process.platform !== "win32" ||
      !process.env.WT_COM_CLSID ||
      !process.env.WT_SESSION ||
      process.env.OPENCODE_CLIENT === "acp"
    ) return;

    const terminalID = process.env.WT_COM_CLSID;
    const paneID = process.env.WT_SESSION;
    const clientID = crypto.randomUUID();
    const rpc = context.client.rpc(bindingRpc);
    const controller = new AbortController();
    const observed = new Map();
    const observing = new Map();
    const compatibilityNoted = new Set();
    const retired = new Set();
    const pendingReleases = new Map();
    const cleanupScopes = new Map();
    let bound;
    let candidate;
    let generation = 0;
    let revision = 0;
    let desired;
    let routeKey;
    let ready = false;
    let navigation = 0;
    let intent = 0;
    let permit = false;
    let connected = false;
    let disposed = false;
    let evicted;
    let delivery = Promise.resolve();
    let refreshing;
    let followup = false;

    function identity(owner) {
      const { clientID, terminalID, paneID, sessionID, generation, serverEpoch } = owner;
      return { clientID, terminalID, paneID, sessionID, generation, serverEpoch };
    }
    function enqueue(work) {
      const result = delivery.then(work);
      delivery = result.catch((error) => console.error("wt-agent-hooks: pane sync failed", error));
      return result;
    }
    function sameLocation(a, b) {
      return Boolean(a?.directory && b?.directory &&
        a.directory === b.directory && a.workspaceID === b.workspaceID);
    }
    function sameSelection(a, b) {
      return Boolean(a && b && a.sessionID === b.sessionID && sameLocation(a.location, b.location));
    }
    function locationKey(location) {
      return JSON.stringify([location.directory, location.workspaceID ?? null]);
    }
    function ownerKey(owner) {
      return JSON.stringify([locationKey(owner.location), owner.sessionID]);
    }
    function options(owner) {
      return { location: { directory: owner.location.directory } };
    }
    function rememberScope(owner, serverEpoch) {
      cleanupScopes.set(JSON.stringify([locationKey(owner.location), serverEpoch]),
        { location: owner.location, serverEpoch });
    }
    function selection() {
      const route = context.ui.router.current();
      const key = JSON.stringify([route.type, route.sessionID]);
      if (route.type !== "session") return { key, home: route.type === "home", ready: false };
      const session = context.data.session.get(route.sessionID);
      const location = session?.location?.directory && {
        directory: session.location.directory, workspaceID: session.location.workspaceID,
      };
      const next = {
        location,
        sessionID: route.sessionID, cwd: location?.directory, title: session?.title || "",
        running: context.data.session.status(route.sessionID) === "running",
      };
      return { key, next, ready: Boolean(session && !session.parentID &&
        sameLocation(location, context.location)) };
    }
    function syncSelection() {
      const view = selection();
      const navigated = view.key !== routeKey;
      const moved = !navigated && view.next?.location && desired?.location &&
        !sameSelection(view.next, desired);
      if (navigated) {
        ++navigation;
        permit = Boolean(view.next);
        evicted = undefined;
        desired = view.next;
      } else if (view.next?.location) desired = view.next;
      if (navigated || moved || ready !== view.ready) {
        ++intent;
        if (refreshing) followup = true;
      }
      routeKey = view.key;
      ready = view.ready;
      return view;
    }
    function matches(event, owner, pending = false) {
      const signal = event.data;
      return owner && sameLocation(event.location, owner.location) &&
        ["clientID", "terminalID", "paneID", "sessionID", "generation"]
          .every((key) => signal[key] === owner[key]) &&
        (pending && !owner.expectedEpoch || signal.serverEpoch === (owner.expectedEpoch || owner.serverEpoch));
    }
    function current(expected, owner) {
      if (disposed) return false;
      syncSelection();
      return ready && expected === intent && sameSelection(desired, owner);
    }
    async function release(owner = bound) {
      if (!owner) return;
      let pending = pendingReleases.get(owner);
      if (!pending) pendingReleases.set(owner, pending = { rpc: false, native: false });
      if (!pending.rpc) {
        try {
          await rpc.unbind(identity(owner), options(owner));
          pending.rpc = true;
        } catch (error) {
          console.error("wt-agent-hooks: pane release failed", error);
        }
      }
      if (bound === owner || bound?.clientID === owner.clientID &&
          sameSelection(bound, owner) && bound.generation <= owner.generation) bound = undefined;
      if (!pending.native) {
        try {
          await bridge("agent.session.unbind", owner.sessionID, {});
          pending.native = true;
        } catch (error) {
          console.error("wt-agent-hooks: pane bridge release failed", error);
        }
      }
      if (pending.rpc && pending.native) pendingReleases.delete(owner);
    }
    async function report(topic, owner, payload, expected) {
      const valid = () => topic === "agent.session.end"
        ? !disposed && bound === owner
        : current(expected, owner);
      if (!valid()) return false;
      await bridge(topic, owner.sessionID, payload);
      if (topic === "agent.session.start") {
        // Native ownership changes even if readiness is lost during the bridge await.
        bound = owner;
        revision = 0;
        // The native bridge has no generation fence; a successful start supersedes old cleanup.
        for (const [previous, pending] of pendingReleases) {
          if (previous.sessionID === owner.sessionID && previous.generation < owner.generation) {
            pending.native = true;
            if (pending.rpc) pendingReleases.delete(previous);
          }
        }
      }
      return valid();
    }
    async function reconcile(snapshot, owner, initial, expected) {
      if (snapshot.status === "deleted") {
        if (!await report("agent.session.end", owner, { reason: "deleted", pane_owner: false }, expected)) return false;
        observed.delete(ownerKey(owner));
        await release(owner);
        return true;
      }
      if (!current(expected, owner)) return false;
      const updates = [];
      if (!initial && snapshot.cwd && snapshot.cwd !== owner.cwd) {
        updates.push(["agent.cwd.changed", { cwd: snapshot.cwd, pane_owner: false }]);
      }
      if (!initial && snapshot.title && snapshot.title !== owner.title) {
        updates.push(["agent.session.renamed", { title: snapshot.title, pane_owner: false }]);
      }
      if (snapshot.status === "working" && !initial) {
        updates.push(["agent.prompt.submit", { pane_owner: false }]);
      } else if (snapshot.status === "idle") {
        updates.push(["agent.stop", { pane_owner: false }]);
      } else if (snapshot.status === "attention") {
        updates.push(["agent.notification", {
          message: snapshot.notification || "OpenCode is waiting for input", pane_owner: false,
        }]);
      } else if (snapshot.status === "error") {
        updates.push(["agent.error", { error: snapshot.error || "OpenCode session error", pane_owner: false }]);
      }
      for (const [topic, payload] of updates) {
        if (!await report(topic, owner, payload, expected)) return false;
      }
      owner.cwd = snapshot.cwd || owner.cwd;
      owner.title = snapshot.title || owner.title;
      revision = snapshot.revision;
      return true;
    }
    function begin(mode, next, expectedEpoch, previousEpoch) {
      candidate = {
        input: {
          clientID, terminalID, paneID, sessionID: next.sessionID, generation: ++generation,
          cwd: next.cwd, title: next.title, running: next.running, location: next.location, mode,
          ...(expectedEpoch ? { expectedEpoch } : {}),
          ...(previousEpoch ? { serverEpoch: previousEpoch } : {}),
        },
        expected: intent, navigation, sent: false, signals: [],
      };
      return candidate;
    }
    function unsupported(epoch) {
      const key = `${intent}:${epoch}`;
      if (compatibilityNoted.has(key)) return;
      compatibilityNoted.add(key);
      console.error("wt-agent-hooks: automatic binding recovery requires OpenCode session/input APIs");
    }
    async function rejected(error, owner, attempt) {
      if (disposed || attempt && candidate !== attempt) return;
      if (attempt && !current(attempt.expected, owner)) return;
      if (error?.type === "wt.binding_not_current" || error?.type === "wt.invalid_root") {
        if (attempt) {
          if (attempt.sent) retired.add(attempt);
          candidate = undefined;
        }
        evicted = ownerKey(owner);
        permit = false;
        if (sameSelection(bound, owner)) await release();
        await cleanRetired();
        return;
      }
      if (error?.type === "wt.recovery_unsupported") {
        unsupported(error.data?.serverEpoch);
        if (attempt) candidate = undefined;
        return;
      }
      if (error?.type === "wt.binding_lost" && typeof error.data?.serverEpoch === "string") {
        if (!error.data.recoverySupported) {
          unsupported(error.data.serverEpoch);
          if (attempt) candidate = undefined;
          return;
        }
        const next = desired;
        if (!ready || !sameSelection(next, owner) || evicted === ownerKey(next)) return;
        const replacement = begin(owner.serverEpoch ? "recover" : "retry", next,
          error.data.serverEpoch, owner.serverEpoch);
        // A second replacement is learned on this opportunity, not retried in a loop.
        if (!attempt) await bind(replacement);
        return;
      }
      throw error;
    }
    async function bind(attempt) {
      if (!current(attempt.expected, attempt.input)) return;
      let snapshot;
      try {
        if (!attempt.input.expectedEpoch) {
          const hello = await rpc.hello({}, options(attempt.input));
          if (!current(attempt.expected, attempt.input) || candidate !== attempt) return;
          attempt.input.expectedEpoch = hello.serverEpoch;
        }
        const { location, ...input } = attempt.input;
        const request = { ...input, mode: attempt.sent ? "retry" : attempt.input.mode };
        if (!attempt.sent) permit = false;
        attempt.sent = true;
        rememberScope(attempt.input, attempt.input.expectedEpoch);
        snapshot = await rpc.bind(request, options(attempt.input));
      } catch (error) {
        await rejected(error, attempt.input, attempt);
        return;
      }
      const owner = {
        ...identity({ ...attempt.input, serverEpoch: snapshot.serverEpoch }), location: attempt.input.location,
      };
      rememberScope(owner, snapshot.serverEpoch);
      if (!current(attempt.expected, owner) || candidate !== attempt) {
        if (candidate === attempt && attempt.navigation === navigation && sameSelection(desired, owner)) return;
        observed.set(ownerKey(owner), owner);
        await release(owner);
        if (candidate === attempt) candidate = undefined;
        return;
      }
      attempt.input.expectedEpoch = snapshot.serverEpoch;
      if (snapshot.status === "deleted") {
        if (sameSelection(bound, owner)) {
          await reconcile(snapshot, bound, false, attempt.expected);
        }
        observed.delete(ownerKey(owner));
        pendingReleases.set(owner, { rpc: false, native: true });
        await release(owner);
        candidate = undefined;
        return;
      }
      observed.set(ownerKey(owner), owner);
      if (!await report("agent.session.start", owner, {
        cwd: snapshot.cwd || desired?.cwd,
        title: snapshot.title || desired?.title,
        running: snapshot.status === "working" || snapshot.status === "attention",
      }, attempt.expected)) {
        if (attempt.navigation !== navigation || !sameSelection(desired, owner) || disposed) {
          await release(owner);
          if (candidate === attempt) candidate = undefined;
        }
        return;
      }
      if (!await reconcile(snapshot, owner, true, attempt.expected)) {
        if (attempt.navigation !== navigation || !sameSelection(desired, owner) || disposed) {
          await release(owner);
          if (candidate === attempt) candidate = undefined;
        }
        return;
      }
      const signals = attempt.signals;
      candidate = undefined;
      for (const signal of signals) {
        if (matches(signal, owner)) await forward(signal);
      }
    }
    async function forward(event) {
      const signal = event.data;
      const owner = bound;
      if (disposed || !matches(event, owner)) return;
      if (signal.topic === "agent.session.unbind") {
        syncSelection();
        if (sameSelection(desired, owner)) {
          evicted = ownerKey(owner);
          permit = false;
        }
        await release(owner);
        return;
      }
      if (signal.revision <= revision) return;
      if (signal.topic === "agent.session.end") {
        await reconcile({ status: "deleted" }, owner, false, intent);
        return;
      }
      if (!current(intent, owner)) return;
      const expected = intent;
      if (!await report(signal.topic, owner, { ...signal.payload, pane_owner: false }, expected)) return;
      revision = signal.revision;
      if (signal.topic === "agent.cwd.changed") {
        owner.cwd = signal.payload.cwd;
      } else if (signal.topic === "agent.session.renamed") {
        owner.title = signal.payload.title;
      }
    }
    async function deletion(snapshot, owner, expected) {
      const key = ownerKey(owner);
      if (disposed || observed.get(key) !== expected || snapshot.status !== "deleted") return;
      if (bound?.sessionID === owner.sessionID || candidate?.input.sessionID === owner.sessionID) return;
      await bridge("agent.session.end", owner.sessionID, { reason: "deleted", pane_owner: false });
      if (observed.get(key) === expected) observed.delete(key);
    }
    async function recoverDetached() {
      const detached = [...observed].filter(([, owner]) =>
        !sameSelection(bound, owner) && !sameSelection(candidate?.input, owner) &&
        ![...retired].some((attempt) => sameSelection(attempt.input, owner)));
      if (!detached.length || disposed) return;
      const epochs = new Map();
      for (const [key, previous] of detached) {
        if (disposed) return;
        if (sameSelection(bound, previous) || observed.get(key) !== previous) continue;
        let pending;
        try {
          const scope = locationKey(previous.location);
          if (!epochs.has(scope)) epochs.set(scope, (await rpc.hello({}, options(previous))).serverEpoch);
          const epoch = epochs.get(scope);
          const owner = previous.serverEpoch === epoch ? previous :
            { ...previous, serverEpoch: epoch, generation: ++generation };
          observed.set(key, owner);
          pending = { owner, signals: [] };
          observing.set(key, pending);
          rememberScope(owner, epoch);
          const snapshot = await rpc.observe(identity(owner), options(owner));
          if (disposed || observed.get(key) !== owner) continue;
          const adopted = { ...owner, serverEpoch: snapshot.serverEpoch };
          observed.set(key, adopted);
          await deletion(snapshot, adopted, adopted);
          for (const signal of pending.signals) {
            if (matches(signal, adopted)) await deletion({ status: "deleted" }, adopted, adopted);
          }
        } catch (error) {
          console.error("wt-agent-hooks: detached session lookup failed", error);
        } finally {
          if (observing.get(key) === pending) observing.delete(key);
        }
      }
    }
    async function cleanRetired() {
      for (const attempt of retired) {
        try {
          const input = identity({ ...attempt.input, serverEpoch: attempt.input.expectedEpoch });
          await rpc.cancel(input, options(attempt.input));
          const key = ownerKey(attempt.input);
          const previous = observed.get(key);
          if (previous && previous.generation <= input.generation) {
            observed.set(key, { ...previous, generation: ++generation });
          }
          retired.delete(attempt);
        } catch (error) {
          if (["wt.binding_not_current", "wt.binding_lost", "wt.invalid_root",
            "wt.recovery_unsupported"].includes(error?.type)) retired.delete(attempt);
          else console.error("wt-agent-hooks: canceled binding cleanup failed", error);
        }
      }
    }
    async function refresh() {
      if (!connected || disposed) return;
      const view = syncSelection();
      const expected = intent;
      const next = desired;
      for (const owner of pendingReleases.keys()) await release(owner);
      if (bound && (view.home || next?.location && !sameSelection(bound, next))) await release();
      if (candidate && (candidate.navigation !== navigation ||
          next?.location && !sameSelection(candidate.input, next))) {
        const abandoned = candidate;
        candidate = undefined;
        if (abandoned.sent) retired.add(abandoned);
      }
      await cleanRetired();
      if (disposed || expected !== intent) return;
      try {
        if (ready && next && evicted !== ownerKey(next)) {
          if (candidate) {
            candidate.expected = intent;
            await bind(candidate);
          } else if (permit) {
            await bind(begin("claim", next));
          } else if (bound) {
            const owner = bound;
            const expected = intent;
            try {
              const snapshot = await rpc.snapshot(identity(owner), options(owner));
              if (bound === owner && snapshot.revision > revision &&
                  (snapshot.status === "deleted" || current(expected, owner))) {
                if (!await reconcile(snapshot, owner, false, expected) &&
                    (disposed || !sameSelection(desired, owner))) await release(owner);
              }
            } catch (error) {
              if (bound === owner && current(expected, owner)) await rejected(error, owner);
            }
          }
        }
      } finally {
        await recoverDetached();
      }
    }
    function requestRefresh() {
      if (!connected || disposed) return Promise.resolve();
      if (refreshing) return refreshing;
      const result = enqueue(refresh);
      refreshing = result;
      void result.finally(() => {
        if (refreshing === result) refreshing = undefined;
        if (followup) {
          followup = false;
          void requestRefresh().catch(() => {});
        }
      }).catch(() => {});
      return result;
    }
    function update() {
      syncSelection();
      void requestRefresh().catch(() => {});
    }
    function receive(event) {
      const signal = event.data;
      if (signal.clientID !== clientID || signal.terminalID !== terminalID || signal.paneID !== paneID) return;
      if (matches(event, bound) &&
          ["agent.session.end", "agent.session.unbind"].includes(signal.topic)) {
        void enqueue(() => forward(event)).catch(() => {});
      } else if (candidate && matches(event, candidate.input, true)) {
        candidate.signals.push(event);
      } else if (matches(event, bound)) {
        void enqueue(() => forward(event)).catch(() => {});
      } else if (signal.topic === "agent.session.end") {
        if (!event.location?.directory) return;
        const key = ownerKey({ sessionID: signal.sessionID, location: event.location });
        const pending = observing.get(key);
        if (pending && matches(event, { ...pending.owner, expectedEpoch: undefined }, true)) {
          pending.signals.push(event);
        } else {
          const owner = observed.get(key);
          if (matches(event, owner)) {
            void enqueue(() => deletion({ status: "deleted" }, owner, owner)).catch(() => {});
          }
        }
      }
    }
    async function watch() {
      while (!disposed) {
        try {
          for await (const event of context.client.event.subscribe({ signal: controller.signal })) {
            if (disposed) return;
            if (event.type === "server.connected") {
              connected = true;
              void requestRefresh().catch(() => {});
            } else if (event.type === "rpc.wt-agent-hooks.signal") {
              receive(event);
            }
          }
        } catch (error) {
          if (!disposed) console.error("wt-agent-hooks: server event stream failed", error);
        }
        connected = false;
        if (!disposed) await new Promise((resolve) => setTimeout(resolve, 1000));
      }
    }
    const stopRouteEffect = createRoot((stop) => {
      createEffect(() => { update(); });
      return stop;
    });
    // session.viewed is shared server data, not a local navigation gesture.
    const onViewed = context.data.on("session.viewed", () => update());
    const onCreated = context.data.on("session.created", () => update());
    const onDeleted = context.data.on("session.deleted", () => update());
    const watcher = watch();
    const timer = setInterval(() => { void requestRefresh().catch(() => {}); }, 30000);
    const dispose = async () => {
      if (disposed) return delivery;
      stopRouteEffect();
      onViewed();
      onCreated();
      onDeleted();
      clearInterval(timer);
      disposed = true;
      controller.abort();
      try {
        await enqueue(async () => {
          for (const owner of pendingReleases.keys()) await release(owner);
          if (candidate?.sent) retired.add(candidate);
          candidate = undefined;
          await cleanRetired();
          if (bound) await release();
          for (const { location, serverEpoch } of cleanupScopes.values()) {
            try { await rpc.forget({ clientID, serverEpoch, generation }, options({ location })); }
            catch (error) { console.error("wt-agent-hooks: client cleanup failed", error); }
          }
          observed.clear();
          observing.clear();
          cleanupScopes.clear();
        });
      } finally {
        await watcher;
      }
      await delivery;
    };
    dispose.flush = async () => {
      let pending;
      do { pending = delivery; await pending; await Promise.resolve(); } while (pending !== delivery);
    };
    return dispose;
  },
};
