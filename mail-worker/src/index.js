// Outbound mail sender for gnvipi, running on Cloudflare Workers.
//
// POST /send  {"to":"a@b","subject":"…","text":"…"}
//   Authorization: Bearer <MAIL_TOKEN>
//
// Delivery goes through an SMTP relay (Brevo by default) over a Workers TCP
// socket with opportunistic TLS on port 587, because Workers cannot open port
// 25 and the Email Service binding only reaches verified destinations on the
// Free plan.

import { connect } from "cloudflare:sockets";

const CRLF = "\r\n";
const TIMEOUT_MS = 20_000;

class LineSocket {
  constructor(socket) {
    this.socket = socket;
    this.reader = socket.readable.getReader();
    this.writer = socket.writable.getWriter();
    this.decoder = new TextDecoder();
    this.buffer = "";
  }

  async line() {
    for (;;) {
      const index = this.buffer.indexOf(CRLF);
      if (index >= 0) {
        const line = this.buffer.slice(0, index);
        this.buffer = this.buffer.slice(index + 2);
        return line;
      }
      const { value, done } = await this.reader.read();
      if (done) {
        if (this.buffer.length === 0) return null;
        const rest = this.buffer;
        this.buffer = "";
        return rest;
      }
      this.buffer += this.decoder.decode(value, { stream: true });
    }
  }

  // Reads one reply, consuming `250-…` continuation lines.
  async reply() {
    let line = await this.line();
    if (line === null) throw new Error("smtp: connection closed");
    while (line.length > 3 && line[3] === "-") {
      line = await this.line();
      if (line === null) throw new Error("smtp: connection closed");
    }
    return { code: Number(line.slice(0, 3)), line };
  }

  async expect(code) {
    const { code: got, line } = await this.reply();
    if (got !== code) throw new Error(`smtp: expected ${code}, got ${line}`);
    return line;
  }

  release() {
    try { this.reader.releaseLock(); } catch {}
    try { this.writer.releaseLock(); } catch {}
  }

  send(text) {
    return this.writer.write(new TextEncoder().encode(text + CRLF));
  }

  async command(text, code) {
    await this.send(text);
    return this.expect(code);
  }
}

function envelope(from, to, subject, text) {
  const body = text
    .split(/\r?\n/)
    .map((line) => (line.startsWith(".") ? `.${line}` : line))
    .join(CRLF);
  return [
    `From: gnvipi <${from}>`,
    `To: <${to}>`,
    `Subject: ${subject}`,
    "MIME-Version: 1.0",
    "Content-Type: text/plain; charset=utf-8",
    `Date: ${new Date().toUTCString()}`,
    `Message-ID: <${crypto.randomUUID()}@${from.split("@")[1]}>`,
    "",
    body,
    ".",
  ].join(CRLF);
}

async function deliver(env, { to, subject, text }) {
  if (!env.BREVO_USER || !env.BREVO_PASS || !env.MAIL_FROM) {
    throw new Error("mail sender is not configured");
  }
  const from = env.MAIL_FROM;
  const host = env.SMTP_HOST || "smtp-relay.brevo.com";
  const port = Number(env.SMTP_PORT || 465);
  const implicitTls = port === 465;

  let socket = connect(
    { hostname: host, port },
    { secureTransport: implicitTls ? "on" : "starttls" },
  );
  await socket.opened;
  let link = new LineSocket(socket);
  await link.expect(220);
  await link.command(`EHLO ${host}`, 250);

  if (!implicitTls) {
    await link.command("STARTTLS", 220);
    link.release();
    socket = socket.startTls();
    link = new LineSocket(socket);
    await link.command(`EHLO ${host}`, 250);
  }

  await link.command("AUTH LOGIN", 334);
  await link.command(btoa(env.BREVO_USER), 334);
  await link.command(btoa(env.BREVO_PASS), 235);

  await link.command(`MAIL FROM:<${from}>`, 250);
  await link.command(`RCPT TO:<${to}>`, 250);
  await link.command("DATA", 354);
  await link.send(envelope(from, to, subject, text));
  await link.expect(250);
  await link.command("QUIT", 221).catch(() => {});
  await socket.close().catch(() => {});
}

async function withTimeout(work) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error("smtp: timed out")), TIMEOUT_MS);
  });
  try {
    return await Promise.race([work, timeout]);
  } finally {
    clearTimeout(timer);
  }
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (request.method !== "POST" || url.pathname !== "/send") {
      return new Response("not found", { status: 404 });
    }
    const auth = request.headers.get("authorization") || "";
    const presented = auth.startsWith("Bearer ") ? auth.slice(7) : "";
    if (!(await secretMatches(presented, env.MAIL_TOKEN || ""))) {
      return new Response("forbidden", { status: 403 });
    }

    let body;
    try {
      body = await request.json();
    } catch {
      return json({ error: "invalid json" }, 400);
    }
    // Header values must never carry CR/LF: that is SMTP header injection.
    const to = headerValue(body?.to, 254);
    const subject = headerValue(body?.subject, 200);
    const text = typeof body?.text === "string" ? body.text : "";
    if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(to) || !subject || !text) {
      return json({ error: "to, subject and text are required" }, 400);
    }

    try {
      await withTimeout(deliver(env, { to, subject, text }));
      return json({ ok: true });
    } catch (error) {
      return json({ error: String(error?.message || error) }, 502);
    }
  },
};

/** Strips CR/LF and control characters, then trims to a header-size budget. */
function headerValue(raw, maxLength) {
  if (typeof raw !== "string") return "";
  return raw.replace(/[\r\n\u0000-\u001f\u007f]+/g, " ").trim().slice(0, maxLength);
}

/** Compares fixed-length digests so the token comparison does not leak bytes. */
async function secretMatches(presented, expected) {
  if (!expected || typeof presented !== "string") return false;
  const encoder = new TextEncoder();
  const [a, b] = await Promise.all([
    crypto.subtle.digest("SHA-256", encoder.encode(presented)),
    crypto.subtle.digest("SHA-256", encoder.encode(expected)),
  ]);
  const left = new Uint8Array(a);
  const right = new Uint8Array(b);
  let diff = 0;
  for (let i = 0; i < left.length; i += 1) diff |= left[i] ^ right[i];
  return diff === 0;
}

function json(value, status = 200) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });
}