// Terminals. The shell in them is a small loop that answers every line, so that the screen is the same each time.
import path from "node:path"
import { scenario, type Context as T } from "../lib/scenario"
import { open } from "../lib/terminal"

const BASE = "/api/experimental/persistent-pty"
const LOOP = `stty -echo; echo ready; while read -r line; do case "$line" in size) stty size;; bye) exit 7;; many) seq 1 60;; *) echo "got $line";; esac; done`
const of = (id: string) => `/api/experimental/session/${id}/terminal`
const make = async (t: T, session: string, extra: object = {}) =>
  (await t.call("POST", of(session), { command: "/bin/sh", args: ["-c", LOOP], cwd: t.project, title: "Loop", env: { MARK: "x" }, ...extra })).body.data?.id as string
/** The screen as text; the encoded one is only checked to be there. */
async function screen(t: T, id: string, shows: string) {
  const look = () => t.server.fetch("GET", `${BASE}/${id}/snapshot`)
  const { body } = await t.server.until(`the screen to show ${shows}`, async () => { const r = await look(); return r.body.data?.text.includes(shows) && r })
  t.used.add(`GET ${BASE}/${id}/snapshot`)
  t.note("screen", { ...body.data, checkpoint: body.data.checkpoint.length ? "<screen>" : "" })
}
const gone = (t: T, session: string) => t.server.until("the terminal to be gone", async () => !(await t.quiet("GET", of(session))).length)

export default [
  scenario("terminal", async (t) => {
    const id = await t.session("terminal")
    let pty = ""
    await t.step("none yet", () => t.call("GET", of(id)))
    await t.step("open one", async () => { pty = await make(t, id); await screen(t, pty, "ready"); await t.call("GET", of(id)) })
    await t.step("type into it", async () => {
      const a = open(t, pty); await a.ready(); a.send("hello\n"); await a.shows("got hello"); t.note("client", a.seen()); a.ws.close(); await a.ended()
      await screen(t, pty, "got hello")
    })
    await t.step("come back later", async () => {
      const a = open(t, pty); await a.ready(); t.note("everything again", a.seen()); a.ws.close(); await a.ended()
      const { output } = (await t.quiet("GET", of(id)))[0]
      const b = open(t, pty, { cursor: String(output.tail) }); await b.ready(); b.send("more\n"); await b.shows("got more"); t.note("only what is new", b.seen()); b.ws.close(); await b.ended()
    })
    await t.step("another size", async () => { await t.call("PUT", `${BASE}/${pty}`, { size: { cols: 100, rows: 30 } }); const a = open(t, pty, { cursor: "0" }); await a.ready(); a.send("size\n"); await a.shows("30 100"); a.ws.close(); await a.ended(); await screen(t, pty, "30 100") })
    await t.step("another name", async () => { await t.call("PUT", `${BASE}/${pty}`, { title: "Mine" }); await t.call("PUT", `${BASE}/${pty}`, { title: null }); await t.call("PUT", `${BASE}/${pty}`, {}) })
    await t.step("close it", async () => { await t.call("DELETE", `${BASE}/${pty}`); await t.call("GET", of(id)); await t.call("DELETE", `${BASE}/${pty}`) })
    await t.step("its program ends", async () => { const own = await make(t, id); const a = open(t, own); await a.ready(); await a.shows("ready"); a.send("bye\n"); await a.told("exited"); await a.ended(); t.note("client", a.seen()); await gone(t, id) })
  }),

  scenario("two clients at one terminal", async (t) => {
    const id = await t.session("shared"), pty = await make(t, id, { size: { cols: 80, rows: 24 } })
    await screen(t, pty, "ready")
    const a = open(t, pty, { input_protocol: "1", attachment_id: "first" }); await a.ready()
    await t.step("one types, one looks", async () => {
      const b = open(t, pty, { role: "observer", attachment_id: "second", input_protocol: "1" }); await b.ready()
      a.frame(1, 80, 24, "one\n"); await a.shows("got one"); await b.shows("got one")
      b.ws.close(); await b.ended(); t.note("looking", b.seen())
    })
    await t.step("the other takes over", async () => {
      const b = open(t, pty, { attachment_id: "second", input_protocol: "1", takeover: "true" }); await b.ready()
      b.frame(1, 90, 20, "two\n"); await b.shows("got two"); await a.shows("got two"); await t.quietEvents(300)
      b.frame(1, 90, 20, "size\n"); await b.shows("20 90"); t.note("took over", b.seen())
      a.frame(0, 70, 10); await t.quietEvents(300); a.frame(1, 70, 10, "size\n"); await a.shows("10 70"); await b.shows("10 70")
      b.ws.close(); await b.ended(); t.note("took over", b.seen())
    })
    await t.step("a frame that means nothing", async () => { a.frame(9, 70, 10, "no\n"); a.frame(1, 0, 10, "no\n"); a.ws.send(new Uint8Array([1, 0])); a.frame(1, 70, 10, "still\n"); await a.shows("got still"); a.ws.close(); await a.ended(); t.note("first", a.seen()) })
    await t.step("the screen after a lot of output", async () => { const b = open(t, pty); await b.ready(); b.send("many\n"); await b.shows("60\r\n"); b.ws.close(); await b.ended(); await screen(t, pty, "60") })
    await t.step("gone with its session", async () => { await t.call("DELETE", `/api/session/${id}`); await gone(t, id); await t.call("GET", `${BASE}/${pty}/snapshot`) })
  }),

  scenario("tickets and wrong requests of a terminal", async (t) => {
    const id = await t.session("tickets"), pty = await make(t, id), url = `${BASE}/${pty}/connect-token`
    await screen(t, pty, "ready")
    const upgrade = { connection: "Upgrade", upgrade: "websocket", "sec-websocket-version": "13", "sec-websocket-key": "dGhlIHNhbXBsZSBub25jZQ==" }
    const token = async () => (await (await fetch(t.server.base + url, { method: "POST", headers: { ...t.server.headers, "x-opencode-ticket": "1" } })).json() as any).data
    await t.step("get a ticket", async () => {
      const { ticket, ...rest } = await token(); t.note("ticket", { ticket: typeof ticket, ...rest })
      await t.plain("without the header", "POST", url, t.server.headers); await t.plain("without a login", "POST", url, { "x-opencode-ticket": "1" })
      await t.plain("of another page", "POST", url, { ...t.server.headers, "x-opencode-ticket": "1", origin: "http://evil.test" }); await t.plain("of a terminal that does not exist", "POST", `${BASE}/pty_persistent_99/connect-token`, { ...t.server.headers, "x-opencode-ticket": "1" })
    })
    await t.step("use it once", async () => {
      const { ticket } = await token()
      const a = open(t, pty, { ticket }, {}); await a.ready(); a.send("in\n"); await a.shows("got in"); a.ws.close(); await a.ended()
      await t.plain("again", "GET", `${BASE}/${pty}/connect?ticket=${ticket}`, upgrade)
      await t.plain("made up", "GET", `${BASE}/${pty}/connect?ticket=x`, upgrade); await t.plain("without one", "GET", `${BASE}/${pty}/connect`, upgrade); await t.plain("empty", "GET", `${BASE}/${pty}/connect?ticket=`, upgrade)
      await t.plain("a ticket opens nothing else", "GET", `${of(id)}?ticket=${(await token()).ticket}`)
      await t.plain("from another page", "GET", `${BASE}/${pty}/connect`, { ...t.server.headers, ...upgrade, origin: "http://evil.test" }); await t.plain("a wrong position", "GET", `${BASE}/${pty}/connect?cursor=-1`, { ...t.server.headers, ...upgrade })
    })
    await t.step("a terminal that does not exist", async () => {
      const a = open(t, "pty_persistent_99"); await a.ended(); t.note("client", a.seen())
      await t.call("GET", `${BASE}/pty_persistent_99/snapshot`); await t.call("PUT", `${BASE}/pty_persistent_99`, { title: "x" }); await t.call("DELETE", `${BASE}/pty_nothing`); await t.call("DELETE", `${BASE}/nothing`)
    })
    await t.step("cannot be opened", async () => {
      await make(t, id, { cwd: path.join(t.project, "gone") }); await make(t, id, { cwd: t.file("a.txt") }); await make(t, id, { size: { cols: 0, rows: 5 } }); await make(t, id, { title: undefined }); await make(t, "nobody")
    })
    await t.step("a wrong size", async () => { await t.call("PUT", `${BASE}/${pty}`, { size: { cols: 0, rows: 1 } }) })
    await t.step("gone after a restart", async () => { await t.server.kill("SIGTERM"); await t.server.start(); await t.call("GET", of(id)); await t.call("GET", `${BASE}/${pty}/snapshot`) })
  }),
]
