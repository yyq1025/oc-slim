// Data that other versions of opencode have written, and what is left when it goes.
import { Database } from "bun:sqlite"
import fs from "node:fs"
import path from "node:path"
import { sleep } from "../lib/server"
import { edit, hash, inbox, look, type Probe, row } from "./help"

export const probes: Record<string, Probe> = {
  "job rows of other kinds": {
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "hi")
      await t.idle(id)
      const now = Date.now()
      const add = (db: Database, n: string, kind: string, status: string, output: string | null, recovery: object) =>
        db.query(
          "insert into job (notification_id,id,session_id,kind,title,status,output,recovery,time_created,time_updated) values (?,?,?,?,?,?,?,?,?,?)",
        ).run(
          `msg_${"0".repeat(11)}${n}${"a".repeat(14)}`,
          `job_${n}`,
          id,
          kind,
          "t",
          status,
          output,
          JSON.stringify(recovery),
          now,
          now,
        )
      try {
        await edit(t, (db) => {
          add(db, "1", "codemode", "completed", "OUTPUT-OF-SCRIPT", { kind: "codemode", sessionID: id, jobID: "job_1" })
          add(db, "2", "shell", "completed", "OUTPUT-OF-SHELL", {
            kind: "shell",
            sessionID: id,
            shellID: `sh_${"0".repeat(12)}${"a".repeat(14)}`,
            command: "make",
          })
          add(db, "3", "shell", "running", null, {
            kind: "shell",
            sessionID: id,
            shellID: `sh_${"0".repeat(12)}${"b".repeat(14)}`,
            command: "sleep  9",
          })
          add(db, "4", "image", "error", null, { kind: "image", sessionID: id, path: "a.png", model: "m" })
        })
      } catch (e) {
        return { started: false, why: String(e).slice(0, 300) }
      }
      await sleep(1500)
      const all = JSON.stringify([await t.messages(id), (await t.server.fetch("GET", `/api/session/${id}/inbox`)).body])
      return {
        notes: (await t.server.fetch("GET", `/api/session/${id}/inbox`)).body.data.map((x: any) => x.payload),
        started: true,
        script: all.includes("OUTPUT-OF-SCRIPT"),
        shell: all.includes("OUTPUT-OF-SHELL"),
        interrupted: /interrupt|restart/i.test(all),
      }
    },
  },
  "reverts without files, and old ones": {
    run: async (t) => {
      const a = await t.session("a"), b = await t.session("b")
      for (const id of [a, b]) {
        await t.say(id, "hi")
        await t.idle(id)
      }
      const m = async (id: string) => (await t.messages(id))[0].id, [ma, mb] = [await m(a), await m(b)]
      await edit(t, (db) => {
        db.query("update session_v2 set revert=? where id=?").run(JSON.stringify({ messageID: ma }), a)
        db.query("update session_v2 set revert=? where id=?").run(
          JSON.stringify({
            messageID: mb,
            files: [{ path: "a.txt", status: "modified", additions: 1, deletions: 0, patch: "" }],
          }),
          b,
        )
      })
      return {
        shown: (await t.server.fetch("GET", `/api/session/${b}`)).body.data.revert.files,
        withoutFiles: (await t.server.fetch("GET", `/api/session/${a}`)).status,
        old: (await t.server.fetch("GET", `/api/session/${b}`)).status,
        list: (await t.server.fetch("GET", "/api/session")).status,
      }
    },
  },
  "summary kept by the provider, and old kinds of messages": {
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "REMEMBER-THIS")
      await t.idle(id)
      const now = Date.now()
      await edit(t, (db) => {
        let seq = (db.query("select max(seq) n from session_message where session_id=?").get(id) as any).n
        const put = (n: string, type: string, data: object) =>
          db.query("insert into session_message values (?,?,?,?,?,?,?)").run(
            `msg_${"f".repeat(11)}${n}${"a".repeat(14)}`,
            id,
            type,
            ++seq,
            now,
            now,
            JSON.stringify({ time: { created: now, completed: now }, ...data }),
          )
        put("1", "shell", {
          shellID: `sh_${"0".repeat(12)}${"a".repeat(14)}`,
          command: "ls",
          status: "exited",
          exit: 0,
          output: { output: "SHELL-OUTPUT", cursor: 12, size: 12, truncated: false },
        })
        put("2", "skill", { skill: "x", name: "x", text: "SKILL-TEXT" })
        put("3", "compaction", {
          status: "completed",
          reason: "auto",
          summary: "",
          recent: "",
          model: { providerID: "other", id: "other" },
          native: { messages: [{ role: "assistant", content: [{ type: "text", text: "WINDOW" }] }] },
        })
        db.query("update event_sequence set seq=? where aggregate_id=?").run(seq + 1, id)
      })
      await t.say(id, "go on")
      await t.idle(id)
      const all = JSON.stringify(t.model.asked.at(-1)!.body.messages)
      return {
        all: t.model.asked.at(-1)!.body.messages.slice(1).map((m: any) => m.content),
        remembers: all.includes("REMEMBER-THIS"),
        shell: all.includes("SHELL-OUTPUT"),
        skill: all.includes("SKILL-TEXT"),
        emptySummary: /<summary>\\n\\n<\/summary>/.test(all),
      }
    },
  },
  "leftovers of a deleted session, and of a revert": {
    run: async (t) => {
      const ids = [await t.session("a"), await t.session("b"), await t.session("c")]
      for (const id of ids) {
        await t.say(id, "hi")
        await t.idle(id)
        await t.say(id, "again")
        await t.idle(id)
      }
      const dir = path.join(
        t.server.home,
        "data",
        t.server.target.prefix === "OPENCODE" ? "opencode" : "oc-slim",
        "blobs",
      )
      await edit(t, (db) =>
        ids.forEach((id, i) => {
          const m = row(db, "select id, seq from session_message where session_id=? and type='user' order by seq", id),
            now = Date.now(),
            h = hash(String(i + 1)),
            old = hash(String(i + 5))
          db.query(
            "insert into blob_v2 (id,session_id,hash,mime,bytes,time_created,time_updated) values (?,?,?,?,?,?,?)",
          ).run(`blob_${i}`, id, h, "image/png", 3, now, now)
          db.query("insert into blob_ref_v2 values (?,?,?,?)").run(id, m[1].id, `blob_${i}`, m[1].seq)
          db.query("insert into blob values (?,?,?,?,?,?,?)").run(old, "image/png", 3, 1, 1, Buffer.from("abc"), now)
          db.query("insert into blob_ref values (?,?,?,?)").run(id, m[1].id, old, m[1].seq)
          db.query("insert into codemode_repl_session values (?,?,?,?,?,?)").run(
            id,
            m[1].seq + 1,
            Buffer.from("x"),
            1,
            null,
            now,
          )
          db.query("insert into codemode_repl_blob values (?,?,?)").run(h, 1, Buffer.from("x"))
          db.query("insert into codemode_repl_blob_ref values (?,?)").run(id, h)
          for (const p of [path.join(dir, h.slice(0, 2), h), path.join(dir, h)]) {
            fs.mkdirSync(path.dirname(p), { recursive: true })
            if (!fs.existsSync(p)) fs.writeFileSync(p, "abc")
          }
        }))
      await t.server.fetch("DELETE", `/api/session/${ids[0]}`)
      const users = (await t.messages(ids[1]!)).filter((m) => m.type === "user")
      await t.server.fetch("POST", `/api/session/${ids[1]}/revert/stage`, { messageID: users[1].id })
      await t.server.fetch("POST", `/api/session/${ids[1]}/revert/commit`, {})
      await sleep(500)
      return look(t, (db) => ({
        v2: row(db, "select hash from blob_v2").map((r) => r.hash[0]),
        v2ref: row(db, "select count(*) n from blob_ref_v2")[0].n,
        old: row(db, "select hash from blob").map((r) => r.hash[0]),
        repl: row(db, "select count(*) n from codemode_repl_session")[0].n,
        replBlob: row(db, "select hash from codemode_repl_blob").map((r) => r.hash[0]),
      }))
    },
  },
  "tools left open": {
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "hi")
      await t.idle(id)
      const now = Date.now()
      await edit(t, (db) => {
        let seq = row(db, "select max(seq) n from session_message where session_id=?", id)[0].n
        const put = (n: string, type: string, data: object) =>
          db.query("insert into session_message values (?,?,?,?,?,?,?)").run(
            `msg_${"f".repeat(11)}${n}${"a".repeat(14)}`,
            id,
            type,
            ++seq,
            now,
            now,
            JSON.stringify(data),
          )
        const tool = (call: string, name: string, metadata?: object) => ({
          type: "tool",
          id: call,
          name,
          state: { status: "running", input: {}, metadata: metadata ?? {} },
          time: { created: now },
        })
        const base = {
          agent: "build",
          model: { id: "fake", providerID: "fake" },
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          cost: 0,
        }
        put("1", "assistant", { time: { created: now }, ...base, content: [tool("old", "shell")] })
        put("2", "compaction", { time: { created: now }, status: "completed", reason: "auto", summary: "SUMMARY" })
        put("3", "assistant", { time: { created: now, completed: now }, ...base, content: [tool("done", "shell")] })
        put("4", "assistant", {
          time: { created: now },
          ...base,
          native: { a: 1 },
          metadata: { b: 2 },
          content: [{ type: "text", text: "INLINE" }, tool("inline", "subagent", { sessionID: "ses_child" })],
        })
        db.query("update event_sequence set seq=? where aggregate_id=?").run(seq + 1, id)
      })
      await t.say(id, "go on")
      await t.idle(id)
      return (await t.messages(id)).filter((m) => m.type === "assistant").map((m) => ({
        native: m.native,
        metadata: m.metadata,
        done: !!m.time.completed,
        error: m.error?.message,
        content: m.content.map((
          c: any,
        ) => [c.type, c.text, c.state?.status, c.state?.error?.message, c.state?.metadata]),
      }))
    },
  },
  "working folder in metadata": {
    run: async (t) => {
      const id = await t.session()
      await edit(t, (db) =>
        db.query("update session_v2 set metadata=? where id=?").run(
          JSON.stringify({ x: 1, "$opencode_experimental_cwd": { absolute: "/tmp", environment: { id: "e" } } }),
          id,
        ))
      const before = (await t.server.fetch("GET", `/api/session/${id}`)).body.data.metadata
      const s = (await t.server.fetch("PATCH", `/api/session/${id}`, { metadata: { y: 2 } })).status
      return {
        before,
        s,
        after: (await t.server.fetch("GET", `/api/session/${id}`)).body.data.metadata,
        stored: look(t, (db) => row(db, "select metadata from session_v2 where id=?", id)[0].metadata),
      }
    },
  },
  "workspace of a moved session": {
    prepare: (s) => fs.mkdirSync(`${s.project}/sub`),
    run: async (t) => {
      const id = await t.session()
      await edit(t, (db) => db.query("update session_v2 set workspace_id='wrk_x' where id=?").run(id))
      const r = await t.server.fetch("POST", `/api/session/${id}/move`, { directory: t.file("sub") })
      await sleep(500)
      return {
        status: r.status,
        workspace: look(t, (db) => row(db, "select workspace_id from session_v2 where id=?", id)[0].workspace_id),
      }
    },
  },
  "older credential": {
    run: async (t) => {
      await edit(t, (db) => {
        const c = row(db, "pragma table_info(credential)")
        db.query(
          "insert into credential (id,integration_id,label,value,method_id,active,time_created,time_updated) values (?,?,?,?,?,?,?,?)",
        ).run(
          "cred_1",
          "azure",
          "old",
          JSON.stringify({ type: "key", key: "k", configuration: { resourceName: "RES" } }),
          "key",
          1,
          1,
          1,
        )
      })
      const p = (await t.quiet("GET", t.at("/api/provider"))).find((x: any) => x.id === "azure")
      return { listed: !!p, resource: p?.settings?.resourceName }
    },
  },
  "copy of a summary": {
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "hi")
      await t.idle(id)
      const now = Date.now()
      await edit(t, (db) => {
        let seq = row(db, "select max(seq) n from session_message where session_id=?", id)[0].n
        const put = (n: string, metadata: object) =>
          db.query("insert into session_message values (?,?,?,?,?,?,?)").run(
            `msg_${"f".repeat(11)}${n}${"a".repeat(14)}`,
            id,
            "compaction",
            ++seq,
            now,
            now,
            JSON.stringify({ time: { created: now }, status: "completed", reason: "auto", summary: "S", metadata }),
          )
        put("1", { keepID: "msg_gone", x: 1 })
        put("2", {
          subagents: [{ sessionID: "ses_1", agent: "a", description: "d" }],
          background: [],
          keepID: `msg_${"f".repeat(11)}1${"a".repeat(14)}`,
        })
        put("3", { subagents: [] })
        db.query("update event_sequence set seq=? where aggregate_id=?").run(seq + 1, id)
      })
      const f = await t.server.fetch("POST", `/api/session/${id}/fork`, {})
      if (f.status > 299) return f
      const ms = await t.messages(f.body.data.id)
      return ms.filter((m) => m.type === "compaction").map((m) => ({
        ...m.metadata,
        keepID: m.metadata?.keepID === ms[ms.length - 3].id ? "copied" : m.metadata?.keepID,
        has: "metadata" in m,
      }))
    },
  },
  "lost counter": {
    run: async (t) => {
      const id = await t.session()
      await t.say(id, "hi")
      await t.idle(id)
      await edit(t, (db) => db.query("delete from event_sequence where aggregate_id=?").run(id))
      const r = await t.say(id, "more")
      await t.idle(id)
      return (await t.messages(id)).map((m) => m.type)
    },
  },
}
