// Managed by Intelligent Terminal: wt-agent-hooks

const text = { type: "string", minLength: 1 };
const identity = {
  clientID: text,
  terminalID: text,
  paneID: text,
  sessionID: text,
  generation: { type: "integer", minimum: 1 },
};
const binding = {
  type: "object",
  properties: { ...identity, serverEpoch: text },
  required: [...Object.keys(identity), "serverEpoch"],
  additionalProperties: false,
};
const recovery = {
  serverEpoch: text,
  recoverySupported: { type: "boolean" },
};
const errors = Object.fromEntries([
  "wt.binding_lost",
  "wt.binding_not_current",
  "wt.hook_unavailable",
  "wt.session_lookup_unavailable",
  "wt.invalid_root",
  "wt.recovery_unsupported",
].map((name) => [name, {
  type: "object", properties: recovery, required: Object.keys(recovery), additionalProperties: false,
}]));
const snapshot = {
  type: "object",
  properties: {
    ...recovery,
    revision: { type: "integer", minimum: 0 },
    status: { type: "string", enum: ["unknown", "idle", "working", "attention", "error", "deleted"] },
    cwd: { type: "string" },
    title: { type: "string" },
    error: { type: "string" },
    notification: { type: "string" },
  },
  required: [...Object.keys(recovery), "revision", "status", "cwd", "title", "error", "notification"],
  additionalProperties: false,
};

export const bindingRpc = {
  id: "wt-agent-hooks",
  methods: {
    hello: {
      input: { type: "object", properties: {}, additionalProperties: false },
      output: {
        type: "object", properties: recovery, required: Object.keys(recovery), additionalProperties: false,
      },
    },
    bind: {
      input: {
        ...binding,
        properties: {
          ...identity,
          serverEpoch: text,
          expectedEpoch: text,
          mode: { type: "string", enum: ["claim", "recover", "retry"] },
          cwd: text,
          title: { type: "string" },
          running: { type: "boolean" },
        },
        required: [...Object.keys(identity), "cwd", "title", "running"],
      },
      output: snapshot,
    },
    cancel: {
      input: { ...binding, required: Object.keys(identity) },
      output: {
        type: "object",
        properties: { canceled: { type: "boolean" } },
        required: ["canceled"],
        additionalProperties: false,
      },
    },
    unbind: {
      input: binding,
      output: {
        type: "object",
        properties: { detached: { type: "boolean" } },
        required: ["detached"],
        additionalProperties: false,
      },
    },
    snapshot: {
      input: binding,
      output: snapshot,
    },
    observe: {
      input: binding,
      output: snapshot,
    },
    forget: {
      input: {
        type: "object",
        properties: { clientID: text, serverEpoch: text, generation: identity.generation },
        required: ["clientID", "serverEpoch", "generation"],
        additionalProperties: false,
      },
      output: {
        type: "object",
        properties: {},
        additionalProperties: false,
      },
    },
  },
  events: {
    signal: {
      schema: {
        type: "object",
        properties: {
          ...identity,
          serverEpoch: text,
          revision: { type: "integer", minimum: 0 },
          topic: {
            type: "string",
            enum: [
              "agent.session.unbind",
              "agent.session.renamed",
              "agent.cwd.changed",
              "agent.prompt.submit",
              "agent.tool.starting",
              "agent.stop",
              "agent.notification",
              "agent.error",
              "agent.session.end",
            ],
          },
          payload: { type: "object", additionalProperties: true },
        },
        required: [...binding.required, "revision", "topic", "payload"],
        additionalProperties: false,
      },
    },
  },
};

for (const method of Object.values(bindingRpc.methods)) method.errors = errors;
