// What a second reading of the code has found: two things at once, and data that is not quite right.
import { Database } from "bun:sqlite"
import fs from "node:fs"
import path from "node:path"
import { Context } from "../lib/scenario"
import { Server, sleep } from "../lib/server"
import { allow, edit, fates, hash, inbox, look, PNG, type Probe, row, sh } from "./help"

type Body = { messages: any[]; tools?: any[] }
/** Answers the requests of the conversation itself with `answer`, as long as it gives one. */
const instead = (
  s: Server,
  answer: (n: number, body: Body) => Response | undefined | Promise<Response | undefined>,
) => {
  const model = s.model as any
  const real = model.answer.bind(model)
  model.count = 0
  model.answer = async (request: Request) => {
    const body = await request.clone().json() as Body
    return (body.tools?.length ? await answer(++model.count, body) : undefined) ?? real(request)
  }
}
const count = (t: Context) => (t.model as any).count as number
const sse = (...pieces: (object | string)[]) =>
  new Response(pieces.map((p) => `data: ${typeof p === "string" ? p : JSON.stringify(p)}\n\n`).join(""), {
    headers: { "content-type": "text/event-stream" },
  })
const chunk = (delta: object, finish: string | null = null) => ({
  id: "x",
  object: "chat.completion.chunk",
  created: 1,
  model: "fake",
  choices: [{ index: 0, delta, finish_reason: finish }],
})
const story = async (t: Context, id: string) =>
  (await t.messages(id)).map((
    m,
  ) => [
    m.type,
    m.finish,
    m.error?.type,
    m.retry && "retry",
    m.time.completed ? "closed" : "open",
    m.content?.map((c: any) => c.text ?? c.type).join(),
  ])
const told = (t: Context, type: string) => t.server.events.filter((e) => e.type === type).length
const TOO_LONG = {
  error: {
    message: "This model's maximum context length is 4096 tokens.",
    type: "invalid_request_error",
    code: "context_length_exceeded",
  },
}

/** Where a file is kept that belongs to messages. */
const blobFile = (t: Context, name: string) =>
  path.join(
    t.server.home,
    "data",
    t.server.target.prefix === "OPENCODE" ? "opencode" : "oc-slim",
    "blobs",
    name.slice(0, 2),
    name,
  )
/** The usual model, with something else about it. */
const own = (s: Server, change: object) => ({
  fake: {
    name: "Fake",
    package: "aisdk:@ai-sdk/openai-compatible",
    settings: { baseURL: s.model.url, apiKey: "x" },
    models: {
      fake: { name: "Fake", capabilities: { tools: true }, limit: { context: 200000, output: 32000 }, ...change },
    },
  },
})
const other = (s: Server, kind: string) => ({
  providers: {
    mine: {
      package: `@opencode/ai/providers/${kind}`,
      settings: { baseURL: s.model.url, apiKey: "x", transport: "http" },
      models: { m: { name: "M", capabilities: { tools: true }, limit: { context: 200000, output: 32000 } } },
    },
  },
})
const events = (...list: { type: string }[]) =>
  new Response(list.map((e) => `event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`).join(""), {
    headers: { "content-type": "text/event-stream" },
  })
/** The third answer begins, and then the provider finds the request too long. */
const late = (kind: string, begin: any, say: (text: string) => any[], fail: any): Probe => ({
  config: (s) => {
    let n = 0
    const asked: string[] = ((s as any).asked = [])
    ;(s.model as any).answer = async (request: Request) => {
      const body = await request.json() as any
      const text = JSON.stringify(body)
      const kind = text.includes("<template>") ? "summary" : body.tools?.length ? "turn" : "title"
      asked.push(kind)
      if (kind === "turn" && ++n === 3) return events(begin, fail)
      return events(begin, ...say(kind === "summary" ? "## Goal\nnone" : `words ${n}`))
    }
    return other(s, kind)
  },
  run: async (t) => {
    const id = await t.session("s", { model: { providerID: "mine", id: "m" } })
    for (const w of ["one", "two", "three"]) {
      await t.say(id, w)
      await t.idle(id)
    }
    return { asked: (t.server as any).asked, story: await story(t, id) }
  },
})
const response = (status: string, more: object = {}) => ({
  id: "r",
  object: "response",
  created_at: 1,
  model: "m",
  status,
  output: [],
  usage: null,
  ...more,
})

export const probes: Record<string, Probe> = {
  "patterns of a case in zsh": {
    config: () => ({
      shell: "/bin/zsh",
      permissions: [{ action: "*", resource: "*", effect: "allow" }, {
        action: "shell",
        resource: "rm *",
        effect: "deny",
      }],
    }),
    run: (t) =>
      fates(t, [
        "case x in a(.)) echo ok ;; esac",
        "case x in a(N)) echo ok ;; esac",
        "case x in (a|b)) echo ok ;; esac",
        "case x in (a) echo ok ;; esac",
        "echo *(N)",
      ]),
  },
  "too long, told after the answer began": {
    config: (s) => {
      instead(s, (n) => n === 3 ? sse(chunk({ role: "assistant" }), TOO_LONG) : undefined)
      return {}
    },
    run: async (t) => {
      const id = await t.session()
      for (const w of ["one", "two", "three"]) {
        await t.say(id, w)
        await t.idle(id)
      }
      await sleep(500)
      await t.idle(id)
      return { asked: count(t), story: await story(t, id) }
    },
  },
  "too many pictures, told after the answer began": {
    config: (s) => {
      instead(
        s,
        (_, body) =>
          JSON.stringify(body.messages).split("data:image/").length - 1 > 2
            ? sse(chunk({ role: "assistant" }), {
              error: {
                message: "At most 2 image(s) may be provided in one request.",
                type: "invalid_request_error",
                code: 400,
              },
            })
            : undefined,
      )
      return { providers: own(s, { capabilities: { tools: true, input: ["text", "image"] } }) }
    },
    run: async (t) => {
      const id = await t.session()
      for (let i = 0; i < 4; i++) {
        await t.say(id, `p${i}`, { files: [{ uri: `data:image/png;base64,${PNG}`, name: `p${i}.png` }] })
        await t.idle(id)
      }
      return { asked: count(t), story: await story(t, id) }
    },
  },
  "too long, told by Claude after the answer began": late(
    "anthropic",
    {
      type: "message_start",
      message: {
        id: "m",
        type: "message",
        role: "assistant",
        content: [],
        model: "m",
        usage: { input_tokens: 1, output_tokens: 1 },
      },
    },
    (
      text,
    ) => [
      { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
      { type: "content_block_delta", index: 0, delta: { type: "text_delta", text } },
      { type: "content_block_stop", index: 0 },
      { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } },
      { type: "message_stop" },
    ],
    {
      type: "error",
      error: { type: "invalid_request_error", message: "prompt is too long: 210000 tokens > 200000 maximum" },
    },
  ),
  "too long, told by GPT after the answer began": late(
    "openai",
    { type: "response.created", sequence_number: 0, response: response("in_progress") },
    (
      text,
    ) => [
      {
        type: "response.output_item.added",
        output_index: 0,
        item: { id: "i", type: "message", role: "assistant", status: "in_progress", content: [] },
      },
      {
        type: "response.content_part.added",
        item_id: "i",
        output_index: 0,
        content_index: 0,
        part: { type: "output_text", text: "", annotations: [] },
      },
      { type: "response.output_text.delta", item_id: "i", output_index: 0, content_index: 0, delta: text },
      { type: "response.output_text.done", item_id: "i", output_index: 0, content_index: 0, text },
      {
        type: "response.output_item.done",
        output_index: 0,
        item: {
          id: "i",
          type: "message",
          role: "assistant",
          status: "completed",
          content: [{ type: "output_text", text, annotations: [] }],
        },
      },
      {
        type: "response.completed",
        response: response("completed", { usage: { input_tokens: 1, output_tokens: 1, total_tokens: 2 } }),
      },
    ],
    {
      type: "response.failed",
      response: response("failed", {
        error: { code: "context_length_exceeded", message: "Your input exceeds the context window of this model." },
      }),
    },
  ),
  "an unknown end without a word": {
    config: (s) => {
      instead(s, () => sse(chunk({ role: "assistant" }), chunk({}, "weird"), "[DONE]"))
      return {}
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "x")
      await sleep(4000)
      const r = { asked: count(t), busy: await t.active(id), story: (await story(t, id)).slice(0, 3) }
      await t.server.fetch("POST", `/api/session/${id}/interrupt`, {})
      return r
    },
  },
  "cut off without a word": {
    config: (s) => {
      instead(s, (n) => n <= 2 ? sse(...(n === 1 ? [chunk({ role: "assistant" })] : [])) : undefined)
      return {}
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "x")
      await sleep(8000)
      await t.idle(id)
      return { asked: count(t), story: await story(t, id) }
    },
  },
  "a new answer after one that was cut off": {
    config: (s) => {
      instead(s, (n) => n === 1 ? sse(chunk({ role: "assistant", content: "half" })) : undefined)
      return {}
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "x")
      await sleep(1000)
      const waiting = await story(t, id)
      await sleep(3000)
      await t.idle(id)
      return { waiting, after: await story(t, id) }
    },
  },
  "stopped by the user before a new answer": {
    config: (s) => {
      instead(s, (n) => n === 1 ? sse(chunk({ role: "assistant", content: "half" })) : undefined)
      return {}
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "x")
      await sleep(1000)
      const before = told(t, "session.step.failed")
      await t.server.fetch("POST", `/api/session/${id}/interrupt`, {})
      await sleep(500)
      return { failed: [before, told(t, "session.step.failed")], story: await story(t, id) }
    },
  },
  "the server stops before a new answer": {
    config: (s) => {
      instead(s, (n) => n === 1 ? sse(chunk({ role: "assistant", content: "half" })) : undefined)
      return {}
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "x")
      await sleep(1000)
      await edit(t, () => {})
      await sleep(1500)
      await t.idle(id)
      return story(t, id)
    },
  },
  "a goal in a window that is too small": {
    config: (s) => {
      ;(s.model as any).summaries = 0
      s.model.size = () => 5000
      const real = (s.model as any).answer.bind(s.model)
      ;(s.model as any).answer = async (r: Request) => {
        const b = await r.clone().json() as Body
        if (JSON.stringify(b.messages.at(-1)).includes("<template>")) (s.model as any).summaries++
        if (JSON.stringify(b.messages.at(-1)).includes("You are now the reviewer")) {
          return sse(
            chunk({ role: "assistant", content: JSON.stringify({ verdict: "done", reason: "ok" }) }, "stop"),
            "[DONE]",
          )
        }
        return real(r)
      }
      return { ...allow, providers: own(s, { limit: { context: 3000, output: 500 } }) }
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "before")
      await sleep(500)
      await t.idle(id)
      const before = (t.model as any).summaries
      await t.server.fetch("POST", `/api/session/${id}/command`, { name: "goal", text: "Do it" })
      await sleep(5000)
      const summaries = (t.model as any).summaries - before
      const busy = await t.active(id)
      await t.server.fetch("POST", `/api/session/${id}/interrupt`, {})
      return {
        before,
        summaries: summaries > 6 ? "without end" : summaries,
        busy,
        types: summaries > 6 ? [] : (await t.messages(id)).map((m) => m.type),
      }
    },
  },
  "stopped while a tool server starts": {
    config: () => ({ mcp: { servers: { slow: { type: "local", command: ["/bin/sh", "-c", "sleep 4"] } } } }),
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "x")
      await sleep(1200)
      const asked = t.model.asked.length
      await t.server.fetch("POST", `/api/session/${id}/interrupt`, {})
      await sleep(5000)
      return { asked, waiting: await inbox(t, id), story: await story(t, id) }
    },
  },
  "a message that waits while old work fails": {
    config: (s) => {
      instead(s, async (n) => {
        if (n === 1) return undefined
        if (n > 2) return undefined
        await sleep(1500)
        return Response.json({ error: { message: "no", type: "test" } }, { status: 400 })
      })
      return {}
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "DO hang")
      await sleep(400)
      await t.server.kill("SIGKILL")
      await t.server.start()
      await sleep(700)
      await t.say(id, "second", { delivery: "queue" })
      await sleep(3500)
      return { asked: count(t), waiting: await inbox(t, id), busy: await t.active(id), story: await story(t, id) }
    },
  },
  "a message that waited before old work fails": {
    config: (s) => {
      instead(
        s,
        (n) => n === 2 ? Response.json({ error: { message: "no", type: "test" } }, { status: 400 }) : undefined,
      )
      return {}
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "DO hang")
      await sleep(400)
      await t.say(id, "second", { delivery: "queue" })
      await t.server.kill("SIGKILL")
      await t.server.start()
      await sleep(3000)
      return { asked: count(t), waiting: await inbox(t, id), busy: await t.active(id), story: await story(t, id) }
    },
  },
  "import what does not fit": {
    run: async (t) => {
      const id = await t.session("x")
      await t.say(id, "hi")
      await t.idle(id)
      const data = (await t.server.fetch("GET", `/api/experimental/session/${id}/export`)).body.data
      await t.server.fetch("DELETE", `/api/session/${id}`)
      const user = data.messages.find((m: any) => m.type === "user"),
        answer = data.messages.find((m: any) => m.type === "assistant"),
        idle = data.messages.find((m: any) => m.type === "idle")
      const without = (m: any, ...keys: string[]) =>
        Object.fromEntries(Object.entries(m).filter(([k]) => !keys.includes(k)))
      const time = { created: 1 }
      const tries: Record<string, any> = {
        "as it was": user,
        "user without text": without(user, "text"),
        "user with a number": { ...user, text: 1 },
        "user without time": without(user, "time"),
        "user with odd files": { ...user, files: [{ a: 1 }] },
        "user with odd metadata": { ...user, metadata: 3 },
        "user with more": { ...user, more: 1 },
        "idle without outcome": without(idle, "outcome"),
        "idle with an odd outcome": { ...idle, outcome: "odd" },
        "answer without content": without(answer, "content"),
        "answer without agent": without(answer, "agent"),
        "open answer without agent": { ...without(answer, "agent"), time },
        "open answer": { ...answer, time },
        "answer with odd content": { ...answer, content: [{ type: "text" }] },
        "answer with an odd tool": {
          ...answer,
          content: [{ type: "tool", id: "c", name: "read", state: { status: "completed" }, time }],
        },
        "answer without model": without(answer, "model"),
        "agent switched": { id: user.id, type: "agent-switched", agent: "build", time },
        "agent switched to nobody": { id: user.id, type: "agent-switched", time },
        "model switched": { id: user.id, type: "model-switched", model: { id: "a", providerID: "b" }, time },
        "model switched to nothing": { id: user.id, type: "model-switched", time },
        "synthetic": { id: user.id, type: "synthetic", text: "t", time },
        "synthetic without text": { id: user.id, type: "synthetic", time },
        "system without text": { id: user.id, type: "system", time },
        "skill without name": { id: user.id, type: "skill", text: "t", time },
        "shell without command": { id: user.id, type: "shell", status: "exited", time: { created: 1, completed: 2 } },
        "summary without status": { id: user.id, type: "compaction", time },
        "failed summary": {
          id: user.id,
          type: "compaction",
          status: "failed",
          reason: "auto",
          error: { type: "a", message: "b" },
          time,
        },
        "running summary without reason": { id: user.id, type: "compaction", status: "running", time },
        "an odd ID": { ...user, id: "x" },
        "text": "hello",
      }
      const out: Record<string, unknown> = {}
      for (const [name, message] of Object.entries(tries)) {
        const r = await t.server.fetch("POST", "/api/experimental/session/import", {
          ...data,
          messages: [message],
          location: data.info.location,
        })
        if (r.status !== 200) {
          out[name] = r.status
          continue
        }
        const back = await t.server.fetch("GET", `/api/session/${id}/message`)
        out[name] = [r.status, back.status, back.body?.data?.length]
        await t.server.fetch("DELETE", `/api/session/${id}`)
      }
      return out
    },
  },
  "instructions from a page that is gone": {
    config: () => ({ instructions: ["http://127.0.0.1:9/rules.md"] }),
    prepare: (s) => {
      fs.mkdirSync(`${s.project}/http:/127.0.0.1:9`, { recursive: true })
      fs.writeFileSync(`${s.project}/http:/127.0.0.1:9/rules.md`, "RULE-FROM-A-FOLDER")
    },
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "x")
      await t.idle(id)
      return JSON.stringify(t.model.asked[0]!.body).includes("RULE-FROM-A-FOLDER")
    },
  },
  "a file of a message that waited": {
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "one")
      await t.idle(id)
      const p = await t.say(id, "two", {
        delivery: "queue",
        resume: false,
        files: [{ uri: `data:image/png;base64,${PNG}`, name: "a.png" }],
      })
      await sleep(200)
      const item = (await t.server.fetch("GET", `/api/session/${id}/inbox`)).body.data[0].id
      const file = blobFile(t, hash("a"))
      fs.mkdirSync(path.dirname(file), { recursive: true })
      fs.writeFileSync(file, "abc")
      await edit(t, (db) => {
        const seq = row(db, "select max(seq) n from session_message where session_id=?", id)[0].n
        const payload = JSON.parse(row(db, "select payload from session_inbox where id=?", item)[0].payload)
        const { data: _, ...rest } = payload.files[0]
        payload.files = [{ ...rest, uri: `media:${hash("a")}` }]
        db.query("update session_inbox set payload=? where id=?").run(JSON.stringify(payload), item)
        db.query("insert into blob_v2 (id,session_id,hash,mime,bytes,time_created,time_updated) values (?,?,?,?,?,?,?)")
          .run("blob_1", id, hash("a"), "image/png", 1, 1, 1)
        db.query("insert into blob_ref_v2 values (?,?,?,?)").run(id, item, "blob_1", seq)
      })
      await t.say(id, "three")
      await sleep(500)
      await t.idle(id)
      const left = await inbox(t, id)
      return look(t, (db) => ({
        left,
        messages: row(db, "select type from session_message where session_id=? order by seq", id).map((r) => r.type),
        refs: row(
          db,
          "select r.message_id = ? own, (select m.seq from session_message m where m.id = r.message_id) = r.seq same from blob_ref_v2 r",
          item,
        ),
        blobs: row(db, "select count(*) n from blob_v2")[0].n,
      }))
    },
  },
  "a copy with parts that look alike": {
    run: async (t) => {
      const id = await t.session()
      for (const w of ["one", "two", "three", "four"]) {
        await t.say(id, w)
        await t.idle(id)
      }
      await edit(t, (db) => {
        const answers = row(
          db,
          "select id, seq, data from session_message where session_id=? and type='assistant' order by seq",
          id,
        )
        const [low, high] = [answers[0], answers.at(-1)]
        const tidy = (seq: number) => 1000 + seq
        db.query("update session_message set seq = seq + 1000 where session_id=?").run(id)
        db.query("update session_message set seq = 1 where id=?").run(low.id)
        db.query("update session_message set seq = 11 where id=?").run(high.id)
        const now = Date.now()
        void tidy
        db.query("insert into blob_v2 (id,session_id,hash,mime,bytes,time_created,time_updated) values (?,?,?,?,?,?,?)")
          .run("blob_1", id, hash("a"), "image/png", 1, 1, 1)
        const part = (message: string, ordinal: number, data: object) =>
          db.query(
            "insert or replace into session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data) values (?,?,?,?,?,?,?,?)",
          ).run(message, id, ordinal, "text", null, now, now, JSON.stringify(data))
        for (let i = 0; i < 11; i++) part(low.id, i, { type: "text", text: `low ${i}` })
        part(high.id, 0, { type: "text", text: 'see "media:x"' })
      })
      const r = await t.server.fetch("POST", `/api/session/${id}/fork`, {})
      const copy = r.body?.data?.id
      return {
        status: r.status,
        texts: look(
          t,
          (db) =>
            row(db, "select data from session_part where session_id=? order by data", copy).map((r) =>
              JSON.parse(r.data).text
            ),
        ),
      }
    },
  },
}
