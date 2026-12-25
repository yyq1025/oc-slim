// `/goal`: rounds, verdicts of the reviewer, and what ends it.
import { Context } from "../lib/scenario"
import { Server, sleep } from "../lib/server"
import { allow, edit, last, look, type Probe, row, sh } from "./help"

type Say = string | ((n: number, body: any) => string | Response)

/** The reviewer says what `verdicts` holds, one after another; the last one stays. */
const reviewer = (s: Server, ...verdicts: Say[]) => {
  const real = (s.model as any).answer.bind(s.model)
  let n = 0
  ;(s as any).prompts = []
  ;(s.model as any).answer = async (request: Request) => {
    const body = await request.clone().json() as any
    const last = JSON.stringify(body.messages.at(-1)?.content ?? "")
    if (!last.includes("You are now the reviewer")) return real(request)
    ;(s as any).prompts.push(
      typeof body.messages.at(-1).content === "string"
        ? body.messages.at(-1).content
        : body.messages.at(-1).content.map((p: any) => p.text).join(""),
    )
    const say = verdicts[Math.min(n++, verdicts.length - 1)]!
    const text = typeof say === "string" ? say : say(n, body)
    if (text instanceof Response) return text
    return Response.json({
            id: "x",
            object: "chat.completion",
            created: 1,
            model: "fake",
            choices: [{ index: 0, message: { role: "assistant", content: text }, finish_reason: "stop" }],
            usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
          }).status === 200 && body.stream
      ? new Response(
        `data: ${
          JSON.stringify({
            id: "x",
            object: "chat.completion.chunk",
            created: 1,
            model: "fake",
            choices: [{ index: 0, delta: { role: "assistant", content: text }, finish_reason: "stop" }],
            usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
          })
        }\n\ndata: [DONE]\n\n`,
        { headers: { "content-type": "text/event-stream" } },
      )
      : Response.json({
        id: "x",
        object: "chat.completion",
        created: 1,
        model: "fake",
        choices: [{ index: 0, message: { role: "assistant", content: text }, finish_reason: "stop" }],
        usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
      })
  }
}

const v = (verdict: string, reason: string, next_step?: string) =>
  JSON.stringify({ verdict, reason, ...(next_step ? { next_step } : {}) })

const goalOf = async (t: Context, id: string) => {
  const g = (await t.server.fetch("POST", t.at("/api/rpc/opencode.goal/get"), { input: { sessionID: id } })).body
    ?.output
  if (!g) return g
  const { id: _, boot, updatedAt, ...rest } = g
  return { ...rest, ids: [typeof _, typeof boot, typeof updatedAt] }
}

const goal = async (t: Context, id: string, text: string, more: object = {}) => {
  const r = await t.server.fetch("POST", `/api/session/${id}/command`, { name: "goal", text, ...more })
  return [r.status, r.body?.message ?? null]
}

const lines = async (t: Context, id: string) =>
  (await t.messages(id)).map((
    m,
  ) => [
    m.type,
    m.text ?? m.content?.map((c: any) => c.text ?? c.name),
    m.description,
    m.metadata && { ...m.metadata, goalID: typeof m.metadata.goalID },
    m.outcome,
  ])

const clean = (t: Context, id: string, x: any) =>
  JSON.parse(JSON.stringify(x).replaceAll(id, "<id>").replaceAll(t.server.root, ""))

const full = async (t: Context, id: string) =>
  clean(t, id, {
    goal: await goalOf(t, id),
    lines: await lines(t, id),
    title: (await t.server.fetch("GET", `/api/session/${id}`)).body.data.title,
    events: t.server.events.filter((e) => e.type.startsWith("rpc.")).map((
      e,
    ) => [
      e.type,
      !!e.location,
      e.data.sessionID,
      e.data.goal && [e.data.goal.status, e.data.goal.rounds, e.data.goal.stalls, e.data.goal.reason],
    ]),
    prompts: (t.server as any).prompts,
  })

const settled = async (t: Context, id: string) => {
  await sleep(300)
  await t.idle(id)
  await sleep(300)
  await t.idle(id)
}

export const probes: Record<string, Probe> = {
  "rounds until done": {
    config: (s) => {
      reviewer(
        s,
        v("continue", "tests missing", "run them"),
        "Well: ```json\n" + v("continue", "still <missing>") + "\n```",
        v("done", "all green"),
      )
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      const r = await goal(t, id, '"Ship  <it> & ${feedback}"')
      await settled(t, id)
      return { r, ...(await full(t, id)) }
    },
  },
  "stalls": {
    config: (s) => {
      reviewer(s, v("continue", "Same  thing"), v("continue", "same thing"))
      return allow
    },
    run: async (t) => {
      const id = await t.session("Named")
      const r = await goal(t, id, "Do it")
      await settled(t, id)
      const at = await goalOf(t, id)
      return { r, at, resume: await goal(t, id, "RESUME"), ...(await settled(t, id), await full(t, id)) }
    },
  },
  "no verdict, blocked, paused": {
    config: (s) => {
      reviewer(s, "hm", "hm", v("blocked", "needs a key"), v("paused", "not offered"), v("done", "ok"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      await goal(t, id, "one")
      await settled(t, id)
      const one = await goalOf(t, id)
      await goal(t, id, "two")
      await settled(t, id)
      const two = await goalOf(t, id)
      await goal(t, id, "three")
      await settled(t, id)
      return { one, two, ...(await full(t, id)) }
    },
  },
  "the words of the user": {
    config: (s) => {
      reviewer(s, v("paused", "they said stop"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      await goal(t, id, sh("sleep 1"))
      await sleep(400)
      await t.say(id, "please STOP now")
      await settled(t, id)
      return full(t, id)
    },
  },
  "controls": {
    config: (s) => {
      reviewer(s, v("done", "ok"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      const out: any[] = []
      for (const c of ["", "pause", "resume", "clear", "x".repeat(4001)]) out.push(await goal(t, id, c))
      await goal(t, id, "‘quoted’")
      await settled(t, id)
      for (const c of ["", "pause", "resume", "clear"]) out.push(await goal(t, id, c))
      out.push(await goalOf(t, id))
      return clean(t, id, { out, events: t.server.events.filter((e) => e.type.startsWith("rpc.")).length })
    },
  },
  "with a file": {
    config: (s) => {
      reviewer(s, v("done", "ok"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      const r = await goal(t, id, "look at this", {
        files: [{ uri: `data:text/plain;base64,${Buffer.from("FILE").toString("base64")}`, name: "a.txt" }],
      })
      await settled(t, id)
      return { r, ...(await full(t, id)) }
    },
  },
  "a command in the background": {
    config: (s) => {
      reviewer(s, v("wait", "the build"), v("done", "built"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      await goal(t, id, `DO shell ${JSON.stringify({ command: "sleep 2; echo built", background: true })}`)
      await sleep(1000)
      const waiting = await goalOf(t, id)
      await sleep(2500)
      await settled(t, id)
      const r: any = await full(t, id)
      return { waiting, goal: r.goal, prompts: r.prompts, types: r.lines.map((l: any) => l[0]) }
    },
  },
  "interrupted, and failed": {
    config: (s) => {
      reviewer(s, v("done", "ok"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      await goal(t, id, "DO hang")
      await sleep(500)
      await t.server.fetch("POST", `/api/session/${id}/interrupt`, {})
      await settled(t, id)
      const one = await goalOf(t, id)
      const two = await t.session()
      await goal(t, two, "DO fail 400")
      await settled(t, two)
      return { one, two: await goalOf(t, two) }
    },
  },
  "a restart": {
    config: (s) => {
      reviewer(s, v("done", "ok"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      await goal(t, id, "DO hang")
      await sleep(500)
      await edit(t, () => {})
      await sleep(800)
      const g = await goalOf(t, id)
      const key = look(
        t,
        (db) => row(db, "select key from kv where key like 'plugin:%session:%'").map((r) => r.key.replace(id, "<id>")),
      )
      await t.server.fetch("DELETE", `/api/session/${id}`)
      await sleep(300)
      return { g, key, left: look(t, (db) => row(db, "select key from kv where key like 'plugin:%session:%'").length) }
    },
  },
  "taken back": {
    config: (s) => {
      reviewer(s, v("done", "ok"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "before")
      await t.idle(id)
      await goal(t, id, "do it")
      await settled(t, id)
      const kick = (await t.messages(id)).find((m) => m.type === "synthetic")!
      await t.server.fetch("POST", `/api/session/${id}/revert/stage`, { messageID: kick.id })
      await t.server.fetch("POST", `/api/session/${id}/revert/commit`, {})
      await sleep(500)
      return {
        goal: await goalOf(t, id),
        last: t.server.events.filter((e) => e.type.startsWith("rpc.")).at(-1)?.data.goal,
      }
    },
  },
  "reminded after a summary": {
    config: (s) => {
      reviewer(s, v("continue", "more"), v("done", "ok"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "before")
      await t.idle(id)
      await goal(t, id, sh("sleep 1"))
      await sleep(300)
      await t.server.fetch("POST", `/api/session/${id}/compact`, {})
      await settled(t, id)
      await sleep(500)
      await settled(t, id)
      const r: any = await full(t, id)
      return { goal: r.goal, lines: r.lines.map((l: any) => [l[0], l[2], l[3], String(l[1]).slice(0, 60)]) }
    },
  },
  "too long for the reviewer": {
    config: (s) => {
      const no = () =>
        Response.json({
          error: {
            message: "This model's maximum context length is 10 tokens",
            type: "invalid_request_error",
            code: "context_length_exceeded",
          },
        }, { status: 400 })
      reviewer(s, no, v("done", "ok"))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      await goal(t, id, "do it")
      await settled(t, id)
      await sleep(500)
      await settled(t, id)
      const r: any = await full(t, id)
      return { goal: r.goal, types: r.lines.map((l: any) => l[0]) }
    },
  },
  "errors of the reviewer": {
    config: (s) => {
      reviewer(s, () => Response.json({ error: { message: "no", type: "invalid_request_error" } }, { status: 400 }))
      return allow
    },
    run: async (t) => {
      const id = await t.session()
      await goal(t, id, "do it")
      await settled(t, id)
      return goalOf(t, id)
    },
  },
}
