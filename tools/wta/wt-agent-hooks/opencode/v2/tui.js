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
    const options = { location: context.location };
    const controller = new AbortController();
    const observed = new Map();
    const observing = new Map();
    const compatibilityNoted = new Set();
    const retired = new Set();
    const pendingReleases = new Set();
    let bound;
    let candidate;
    let generation = 0;
    let revision = 0;
    let desired;
    let intent = 0;
    let permit = false;
    let connected = false;
    let disposed = false;
    let evictedSessionID;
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
    function selected() {
      const route = context.ui.router.current();
      if (route.type !== "session") return;
      const session = context.data.session.get(route.sessionID);
      if (!session || session.parentID || !session.location?.directory) return;
      return {
        sessionID: route.sessionID, cwd: session.location.directory, title: session.title || "",
        running: context.data.session.status(route.sessionID) === "running",
      };
    }
    function matches(signal, owner, pending = false) {
      return owner &&
        ["clientID", "terminalID", "paneID", "sessionID", "generation"]
          .every((key) => signal[key] === owner[key]) &&
        (pending && !owner.expectedEpoch || signal.serverEpoch === (owner.expectedEpoch || owner.serverEpoch));
    }
    function current(expected, owner) {
      return !disposed && expected === intent && selected()?.sessionID === owner.sessionID;
    }
    async function release(owner = bound) {
      if (!owner) return;
      pendingReleases.add(owner);
      try {
        await rpc.unbind(identity(owner), options);
      } catch (error) {
        console.error("wt-agent-hooks: pane release failed", error);
      }
      if (bound === owner || bound?.clientID === owner.clientID &&
          bound.sessionID === owner.sessionID && bound.generation <= owner.generation) bound = undefined;
      try {
        await bridge("agent.session.unbind", owner.sessionID, {});
        pendingReleases.delete(owner);
      } catch (error) {
        console.error("wt-agent-hooks: pane bridge release failed", error);
      }
    }
    async function report(topic, owner, payload, expected) {
      if (!current(expected, owner)) return false;
      await bridge(topic, owner.sessionID, payload);
      return current(expected, owner);
    }
    async function reconcile(snapshot, owner, initial, expected) {
      if (!current(expected, owner)) return false;
      if (snapshot.status === "deleted") {
        if (!await report("agent.session.end", owner, { reason: "deleted", pane_owner: false }, expected)) return false;
        if (!await report("agent.session.unbind", owner, {}, expected)) return false;
        observed.delete(owner.sessionID);
        if (bound === owner) bound = undefined;
        return true;
      }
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
          ...next, mode,
          ...(expectedEpoch ? { expectedEpoch } : {}),
          ...(previousEpoch ? { serverEpoch: previousEpoch } : {}),
        },
        expected: intent, sent: false, signals: [],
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
        evictedSessionID = owner.sessionID;
        permit = false;
        if (bound?.sessionID === owner.sessionID) await release();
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
        const next = selected();
        if (!next || next.sessionID !== owner.sessionID || evictedSessionID === next.sessionID) return;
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
          const hello = await rpc.hello({}, options);
          if (!current(attempt.expected, attempt.input) || candidate !== attempt) return;
          attempt.input.expectedEpoch = hello.serverEpoch;
        }
        const request = { ...attempt.input, mode: attempt.sent ? "retry" : attempt.input.mode };
        attempt.sent = true;
        snapshot = await rpc.bind(request, options);
      } catch (error) {
        await rejected(error, attempt.input, attempt);
        return;
      }
      const owner = { ...identity({ ...attempt.input, serverEpoch: snapshot.serverEpoch }) };
      if (!current(attempt.expected, owner) || candidate !== attempt) {
        observed.set(owner.sessionID, owner);
        await release(owner);
        if (candidate === attempt) candidate = undefined;
        return;
      }
      attempt.input.expectedEpoch = snapshot.serverEpoch;
      if (snapshot.status === "deleted") {
        if (bound?.sessionID === owner.sessionID) {
          await reconcile(snapshot, bound, false, attempt.expected);
        }
        observed.delete(owner.sessionID);
        await rpc.unbind(identity(owner), options);
        candidate = undefined;
        return;
      }
      observed.set(owner.sessionID, owner);
      if (!await report("agent.session.start", owner, {
        cwd: snapshot.cwd || selected()?.cwd,
        title: snapshot.title || selected()?.title,
        running: snapshot.status === "working" || snapshot.status === "attention",
      }, attempt.expected)) {
        await release(owner);
        candidate = undefined;
        return;
      }
      // The native bridge has no generation fence; a newer start supersedes old cleanup.
      for (const previous of pendingReleases) {
        if (previous.sessionID === owner.sessionID && previous.generation < owner.generation) {
          pendingReleases.delete(previous);
        }
      }
      bound = owner;
      revision = 0;
      if (!await reconcile(snapshot, owner, true, attempt.expected)) {
        await release(owner);
        candidate = undefined;
        return;
      }
      const signals = attempt.signals;
      candidate = undefined;
      for (const signal of signals) {
        if (matches(signal, owner)) await forward(signal);
      }
    }
    async function forward(signal) {
      const owner = bound;
      if (!matches(signal, owner) || !current(intent, owner)) return;
      const expected = intent;
      if (signal.topic === "agent.session.unbind") {
        if (!await report("agent.session.unbind", owner, {}, expected)) return;
        evictedSessionID = owner.sessionID;
        permit = false;
        bound = undefined;
        return;
      }
      if (signal.revision <= revision) return;
      if (!await report(signal.topic, owner, { ...signal.payload, pane_owner: false }, expected)) return;
      revision = signal.revision;
      if (signal.topic === "agent.session.end") {
        if (!await report("agent.session.unbind", owner, {}, expected)) return;
        observed.delete(owner.sessionID);
        bound = undefined;
      } else if (signal.topic === "agent.cwd.changed") {
        owner.cwd = signal.payload.cwd;
      } else if (signal.topic === "agent.session.renamed") {
        owner.title = signal.payload.title;
      }
    }
    async function deletion(snapshot, owner, expected) {
      if (disposed || observed.get(owner.sessionID) !== expected ||
          bound?.sessionID === owner.sessionID || snapshot.status !== "deleted") return;
      await bridge("agent.session.end", owner.sessionID, { reason: "deleted", pane_owner: false });
      if (observed.get(owner.sessionID) === expected) observed.delete(owner.sessionID);
    }
    async function recoverDetached() {
      const detached = [...observed].filter(([sessionID]) =>
        bound?.sessionID !== sessionID && candidate?.input.sessionID !== sessionID &&
        ![...retired].some((attempt) => attempt.input.sessionID === sessionID));
      if (!detached.length || disposed) return;
      let epoch;
      try { epoch = (await rpc.hello({}, options)).serverEpoch; }
      catch (error) {
        console.error("wt-agent-hooks: detached session lookup failed", error);
        return;
      }
      for (const [sessionID, previous] of detached) {
        if (disposed) return;
        if (bound?.sessionID === sessionID || observed.get(sessionID) !== previous) continue;
        const owner = previous.serverEpoch === epoch ? previous :
          { ...previous, serverEpoch: epoch, generation: ++generation };
        observed.set(sessionID, owner);
        const pending = { owner, signals: [] };
        observing.set(sessionID, pending);
        try {
          const snapshot = await rpc.observe(identity(owner), options);
          if (disposed || observed.get(sessionID) !== owner) continue;
          const adopted = { ...owner, serverEpoch: snapshot.serverEpoch };
          observed.set(sessionID, adopted);
          await deletion(snapshot, adopted, adopted);
          for (const signal of pending.signals) {
            if (matches(signal, adopted)) await deletion({ status: "deleted" }, adopted, adopted);
          }
        } catch (error) {
          console.error("wt-agent-hooks: detached session lookup failed", error);
        } finally {
          if (observing.get(sessionID) === pending) observing.delete(sessionID);
        }
      }
    }
    async function cleanRetired() {
      for (const attempt of retired) {
        try {
          const input = identity({ ...attempt.input, serverEpoch: attempt.input.expectedEpoch });
          await rpc.cancel(input, options);
          const previous = observed.get(input.sessionID);
          if (previous && previous.generation <= input.generation) {
            observed.set(input.sessionID, { ...previous, generation: ++generation });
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
      const expected = intent;
      const next = selected();
      for (const owner of pendingReleases) await release(owner);
      if (bound && bound.sessionID !== next?.sessionID) await release();
      if (candidate && !current(candidate.expected, candidate.input)) {
        const abandoned = candidate;
        candidate = undefined;
        if (abandoned.sent) retired.add(abandoned);
      }
      await cleanRetired();
      if (disposed || expected !== intent) return;
      try {
        if (next && evictedSessionID !== next.sessionID) {
          if (candidate) {
            await bind(candidate);
          } else if (permit) {
            permit = false;
            await bind(begin("claim", next));
          } else if (bound) {
            const owner = bound;
            const expected = intent;
            try {
              const snapshot = await rpc.snapshot(identity(owner), options);
              if (bound === owner && current(expected, owner) && snapshot.revision > revision) {
                if (!await reconcile(snapshot, owner, false, expected)) await release(owner);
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
      const next = selected();
      if (next?.sessionID !== desired?.sessionID) {
        ++intent;
        permit = Boolean(next);
        evictedSessionID = undefined;
        if (refreshing) followup = true;
      }
      desired = next;
      void requestRefresh().catch(() => {});
    }
    function receive(event) {
      const signal = event.data;
      if (event.location && context.location &&
          (event.location.directory !== context.location.directory ||
           event.location.workspaceID !== context.location.workspaceID)) return;
      if (signal.clientID !== clientID || signal.terminalID !== terminalID || signal.paneID !== paneID) return;
      if (candidate && matches(signal, candidate.input, true)) {
        candidate.signals.push(signal);
      } else if (matches(signal, bound)) {
        void enqueue(() => forward(signal)).catch(() => {});
      } else if (signal.topic === "agent.session.end") {
        const pending = observing.get(signal.sessionID);
        if (pending && matches(signal, { ...pending.owner, expectedEpoch: undefined }, true)) {
          pending.signals.push(signal);
        } else {
          const owner = observed.get(signal.sessionID);
          if (matches(signal, owner)) {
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
          for (const owner of pendingReleases) await release(owner);
          if (candidate?.sent) retired.add(candidate);
          candidate = undefined;
          await cleanRetired();
          if (bound) await release();
          for (const serverEpoch of new Set([...observed.values()].map((owner) => owner.serverEpoch))) {
            try { await rpc.forget({ clientID, serverEpoch, generation }, options); }
            catch (error) { console.error("wt-agent-hooks: client cleanup failed", error); }
          }
          observed.clear();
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
