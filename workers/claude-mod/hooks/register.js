// One worker-owned session. Match only prompts we submitted and their top-level turns.
// Forward redacted tool arguments, outputs, thinking/text progress, and usage over the bridge.
let socketPath, queued, current, polling = false
let telemetryChain = Promise.resolve()

const RESERVED_TOOL_KEYS = new Set(["tool", "tool_use_id", "agentId", "requestMeta", "consent"])
const STREAM_FLUSH_INTERVAL_MS = 400
const MAX_ARG_CHARS = 1024
const MAX_OUTPUT_CHARS = 2048
const MAX_BLOCK_CHARS = 4096

function clip(value, maxChars) {
  if (typeof value !== "string") return ""
  if (value.length <= maxChars) return value
  return value.slice(0, Math.max(0, maxChars - 1)) + "…"
}

async function redact($, raw, maxChars) {
  if (typeof raw !== "string" || !raw) return ""
  const preClipped = raw.length > maxChars * 2 ? raw.slice(0, maxChars * 2) : raw
  let cleaned = preClipped
  try {
    const redacted = await $.session.redact(preClipped)
    if (typeof redacted === "string") cleaned = redacted
  } catch {
    // Fall back to pre-clipped text if redact is unavailable on this engine build.
  }
  return clip(cleaned, maxChars)
}

async function readSessionUsage($) {
  try {
    const info = await $.session.usage()
    if (!info || typeof info !== "object") return null
    const out = {}
    if (info.context && typeof info.context === "object") {
      out.context = {
        tokens: typeof info.context.tokens === "number" ? info.context.tokens : null,
        window: typeof info.context.window === "number" ? info.context.window : null,
        percent: typeof info.context.percent === "number" ? info.context.percent : null,
      }
    }
    if (info.cost && typeof info.cost === "object" && typeof info.cost.usd === "number") {
      out.costUsd = info.cost.usd
    }
    return Object.keys(out).length ? out : null
  } catch {
    return null
  }
}

async function sanitizeToolArgs($, e) {
  const out = {}
  let count = 0
  for (const [key, val] of Object.entries(e || {})) {
    if (RESERVED_TOOL_KEYS.has(key) || val === undefined || val === null) continue
    if (count >= 12) break
    if (typeof val === "string") {
      out[key] = await redact($, val, MAX_ARG_CHARS)
      count += 1
    } else if (typeof val === "number" || typeof val === "boolean") {
      out[key] = val
      count += 1
    } else if (Array.isArray(val) || typeof val === "object") {
      try {
        out[key] = await redact($, JSON.stringify(val), MAX_ARG_CHARS)
        count += 1
      } catch {
        // Ignore non-serializable values.
      }
    }
  }
  return out
}

function extractResultText(r) {
  if (!r || typeof r !== "object") return ""
  if (typeof r.text === "string" && r.text.trim()) return r.text
  if (typeof r.result === "string" && r.result.trim()) return r.result
  if (r.result && typeof r.result === "object") {
    const parts = []
    if (typeof r.result.stderr === "string" && r.result.stderr.trim()) parts.push(r.result.stderr.trim())
    if (typeof r.result.stdout === "string" && r.result.stdout.trim()) parts.push(r.result.stdout.trim())
    if (parts.length) return parts.join("\n")
    try {
      return JSON.stringify(r.result)
    } catch {
      return ""
    }
  }
  return ""
}

async function exchange($, event) {
  const res = await $.http.fetch("http://localhost/bridge", {
    socketPath, method: "POST", redirect: "manual", timeoutMs: 2000,
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ ...event, session: await $.session.id() })
  })
  if (!res.ok) throw Error("Misakas bridge unavailable")
  return res.text ? JSON.parse(res.text) : null
}

function enqueue($, buildEvent) {
  telemetryChain = telemetryChain
    .then(async () => {
      const event = typeof buildEvent === "function" ? await buildEvent() : buildEvent
      if (event) await exchange($, event)
    })
    .catch(() => {})
}

async function flushTelemetry() {
  try {
    await telemetryChain
  } catch {
    // Telemetry failures never abort the turn.
  }
}

// A steer can wait behind a long tool call. Keep polling for cancellation
// until Claude accepts it or the owning turn ends.
async function steer($, tag, cmd) {
  const result = await $.prompt.submit({ text: "[Misakas steer]\n" + cmd.text, wait: false })
  if (current === tag) {
    await exchange($, { ...tag, kind: result.drop ? "failure" : "ack", seq: cmd.seq })
  }
}

async function tick($) {
  if (polling || queued) return
  polling = true
  try {
    const state = (await $.session.info()).state?.status
    const ready = !current && state === "idle"
    const cmd = await exchange($, { kind: "poll", ready, state, ...current })
    if (!cmd) return
    if (cmd.kind === "run" && ready && !current) {
      queued = cmd.ticket
      const result = await $.prompt.submit({ text: "[Misakas " + cmd.ticket + "]\n" + cmd.prompt })
      if (result.drop) await exchange($, { kind: "failure", ticket: cmd.ticket })
    } else if (current && current.ticket === cmd.ticket && current.turn === cmd.turn) {
      const tag = current
      if (cmd.kind === "cancel") {
        await $.turn.abort({ turnId: tag.turn })
      } else if (cmd.kind === "steer") {
        void steer($, tag, cmd).catch(() => {
          if (current === tag) void exchange($, { ...tag, kind: "failure" }).catch(() => {})
        })
      }
    }
  } catch {
    // The worker bounds missed polls and deliveries. Never replay a prompt.
  } finally {
    polling = false
  }
}

export function register(on) {
  on("session.start", async ($, e, next) => {
    socketPath = await $.env.get("MISAKAS_PTY_SOCKET")
    if (socketPath && e.isInteractive) {
      await exchange($, { kind: "hello", interactive: e.isInteractive })
      $.clock.every(200, () => { void tick($) })
    }
    return next(e)
  })

  on("turn.start", async ($, e, next) => {
    if (e.agentId === undefined && queued && e.text.includes("[Misakas " + queued + "]\n")) {
      current = { ticket: queued, turn: e.turnId }
      queued = undefined
      const sessionUsage = await readSessionUsage($)
      await exchange($, { kind: "start", ...current, sessionUsage })
    }
    return next(e)
  })

  on("turn.step", async function* ($, e, next) {
    if (e.agentId !== undefined || !current || e.turnId !== current.turn) {
      return yield* next(e)
    }
    const tag = current
    const stepIndex = typeof e.index === "number" ? e.index : 0
    const startedAt = Date.now()
    const blocks = new Map()
    let stopChunk = null

    enqueue($, {
      ...tag,
      kind: "step_start",
      step: stepIndex,
      model: e.model ?? null,
      effort: e.effort ?? null,
      messageCount: typeof e.messageCount === "number" ? e.messageCount : null,
    })

    const flushBlock = (blockIndex, block, status) => {
      const textSnapshot = block.text
      const durationMs = status === "done" ? Math.max(0, Date.now() - block.startedAt) : null
      enqueue($, async () => {
        const redacted = await redact($, textSnapshot, MAX_BLOCK_CHARS)
        return {
          ...tag,
          kind: "step_block",
          step: stepIndex,
          block: blockIndex,
          blockKind: block.kind,
          status,
          text: redacted,
          durationMs,
        }
      })
    }

    const stream = next(e)
    while (true) {
      const { value, done } = await stream.next()
      if (done) {
        try {
          for (const [blockIndex, block] of blocks.entries()) {
            if (!block.closed) {
              block.closed = true
              flushBlock(blockIndex, block, "done")
            }
          }
          const durationMs = Math.max(0, Date.now() - startedAt)
          const usage = (value && value.usage) || (stopChunk && stopChunk.usage) || null
          const stopReason = (value && value.stopReason) ?? (stopChunk && stopChunk.stopReason) ?? null
          enqueue($, async () => ({
            ...tag,
            kind: "step_end",
            step: stepIndex,
            model: (usage && usage.model) || e.model || null,
            effort: e.effort ?? null,
            stopReason,
            usage,
            sessionUsage: await readSessionUsage($),
            durationMs,
          }))
        } catch {
          // Never interfere with the settled step result.
        }
        return value
      }
      try {
        if (value && (value.kind === "thinking" || value.kind === "text")) {
          const idx = typeof value.index === "number" ? value.index : 0
          let block = blocks.get(idx)
          if (!block) {
            block = { kind: value.kind, text: "", startedAt: Date.now(), lastSentAt: 0, closed: false }
            blocks.set(idx, block)
          }
          if (typeof value.text === "string" && value.text && block.text.length < MAX_BLOCK_CHARS * 2) {
            block.text += value.text
          }
          const now = Date.now()
          if (block.text.trim() && (block.lastSentAt === 0 || now - block.lastSentAt >= STREAM_FLUSH_INTERVAL_MS)) {
            block.lastSentAt = now
            flushBlock(idx, block, "running")
          }
        } else if (value && value.kind === "stop") {
          stopChunk = value
        }
      } catch {
        // Never drop or corrupt chunks on observation failure.
      }
      yield value
    }
  })

  on("tool.call", async ($, e, next) => {
    if (!current) return next(e)
    const tag = current
    await flushTelemetry()
    const startedAt = Date.now()
    const args = await sanitizeToolArgs($, e)
    const event = {
      ...tag,
      kind: "tool",
      name: e.tool,
      id: e.tool_use_id,
      args,
      ...(e.agentId !== undefined ? { agentId: e.agentId } : {}),
    }
    await exchange($, { ...event, status: "running" }).catch(() => {})
    const r = await next(e)
    const durationMs = Math.max(0, Date.now() - startedAt)
    const isErr = Boolean(r && (r.deny || r.isError))
    const deny = r && typeof r.deny === "string" ? await redact($, r.deny, MAX_OUTPUT_CHARS) : null
    const rawOut = extractResultText(r)
    const output = rawOut ? await redact($, rawOut, MAX_OUTPUT_CHARS) : ""
    const error = isErr ? (deny || output) : ""
    await exchange($, {
      ...event,
      status: isErr ? "error" : "done",
      durationMs,
      ...(deny ? { deny } : {}),
      ...(error ? { error } : {}),
      ...(output ? { output } : {}),
    }).catch(() => {})
    return r
  })

  on("agent.spawn", async ($, e, next) => {
    if (!current) return next(e)
    const tag = current
    const desc = await redact($, e.description || "", MAX_ARG_CHARS)
    enqueue($, {
      ...tag,
      kind: "subagent",
      status: "running",
      id: e.tool_use_id || null,
      subagentType: e.subagentType || "subagent",
      description: desc,
    })
    return next(e)
  })

  on("agent.report", async ($, e, next) => {
    if (!current) return next(e)
    const tag = current
    const text = await redact($, e.text || "", MAX_ARG_CHARS)
    enqueue($, {
      ...tag,
      kind: "subagent",
      status: e.status === "completed" ? "done" : "error",
      agentId: e.agentId || null,
      subagentType: e.subagentType || "subagent",
      reportStatus: e.status || "completed",
      text,
    })
    return next(e)
  })

  on("session.compact", async ($, e, next) => {
    if (!current) return next(e)
    const tag = current
    const startedAt = Date.now()
    const trigger = typeof e.trigger === "string" ? e.trigger : "auto"
    enqueue($, { ...tag, kind: "compact", status: "running", trigger })
    const r = await next(e)
    const durationMs = Math.max(0, Date.now() - startedAt)
    enqueue($, {
      ...tag,
      kind: "compact",
      status: r && r.skip ? "done" : "done",
      trigger,
      skipped: Boolean(r && r.skip),
      durationMs,
    })
    return r
  })

  on("turn.complete", async ($, e, next) => {
    if (e.agentId === undefined && current && e.turnId === current.turn) {
      const tag = current
      current = undefined
      await flushTelemetry()
      const sessionUsage = await readSessionUsage($)
      const refusal = e.reason === "refusal" && e.refusal ? {
        category: e.refusal.category ?? null,
        explanation: e.refusal.explanation ? await redact($, e.refusal.explanation, MAX_ARG_CHARS) : null,
      } : null
      await exchange($, {
        ...tag,
        kind: "end",
        reason: e.reason,
        answer: e.answer,
        durationMs: typeof e.durationMs === "number" ? Math.max(0, Math.round(e.durationMs)) : null,
        usage: e.usage ?? null,
        sessionUsage,
        refusal,
      })
    }
    return next(e)
  })
}
