// A client of one terminal: opens the socket, joins the output, and keeps the messages about it.
import type { Context } from "./scenario"

const BASE = "/api/experimental/persistent-pty"

export type Terminal = ReturnType<typeof open>
export function open(t: Context, id: string, query: Record<string, string> = {}, headers: Record<string, string> = t.server.headers) {
  const url = `${t.server.base.replace("http", "ws")}${BASE}/${id}/connect?${new URLSearchParams(query)}`
  const ws = new WebSocket(url, { headers } as never)
  ws.binaryType = "arraybuffer"
  t.used.add(`GET ${BASE}/${id}/connect`)
  const messages: any[] = []
  const decoder = new TextDecoder()
  let output = "", closed: { code: number; reason: string } | undefined
  ws.addEventListener("message", (e) => {
    if (typeof e.data === "string") messages.push(JSON.parse(e.data))
    else output += decoder.decode(e.data as ArrayBuffer, { stream: true })
  })
  ws.addEventListener("close", (e) => (closed = { code: e.code, reason: e.reason }))
  const until = (what: string, check: () => unknown) => t.server.until(what, check as () => boolean)
  /** One framed message: 1 is input, 0 only takes control and sets the size. */
  const frame = (type: number, cols: number, rows: number, text = "") => {
    const body = new TextEncoder().encode(text), bytes = new Uint8Array(5 + body.length), view = new DataView(bytes.buffer)
    bytes[0] = type; view.setUint16(1, cols); view.setUint16(3, rows); bytes.set(body, 5)
    ws.send(bytes)
  }
  return {
    ws, frame,
    get output() { return output },
    get closed() { return closed },
    send: (text: string) => ws.send(text),
    ready: () => until("the terminal's current state", () => messages.some((m) => m.type === "replay_complete") || closed),
    shows: (text: string) => until(`the terminal to show ${JSON.stringify(text)}`, () => output.includes(text)),
    told: (type: string) => until(`the message ${type}`, () => messages.some((m) => m.type === type)),
    ended: () => until("the socket to close", () => closed),
    /** What this client was told, without how the output was cut or how far apart in time it came. */
    seen: () => ({
      messages: messages.filter((m) => m.type !== "keepalive").map(({ checkpoint, attachmentID, ...m }) => ({ ...m, ...(attachmentID ? { attachmentID: attachmentID.length === 36 ? "<random>" : attachmentID } : {}), ...(checkpoint === undefined ? {} : { checkpoint: checkpoint ? "<screen>" : "" }) })),
      output,
      ...(closed ? { closed } : {}),
    }),
  }
}
