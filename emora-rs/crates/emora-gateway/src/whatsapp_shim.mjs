// EMORA WhatsApp sidecar (Fase 7) — Baileys tidak punya padanan Rust
// matang, jadi koneksi WA tetap di Node, logika handler di Rust.
// Protokol JSON-lines stdin/stdout dengan proses Rust:
//   keluar: {type:"log"|"pairing_code"|"connection"|"message"|"response"|"fatal", ...}
//   masuk:  {id, method, params} → dibalas {type:"response", id, ok, result|error}
// Perilaku koneksi memport gateway/whatsapp/main.js + lib/socket.js:
// pairing code (bukan QR), auth multi-file, reconnect maks 5x,
// 401 hapus sesi, 403 berhenti, 428 tunggu 15 detik, lock file PID.
import { createRequire } from "node:module";
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import crypto from "node:crypto";

const root = process.argv[2] || process.cwd();
const authDir = process.env.EMORA_WA_AUTH_DIR || path.join(root, "session");
const downloadDir =
  process.env.EMORA_WA_DOWNLOAD_DIR || path.join(root, "downloads", "whatsapp");
const phone = (process.env.WA_PHONE_NUMBER || "").replace(/\D/g, "");
const oneshot = process.env.EMORA_WA_ONESHOT === "1";

function emit(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}
function log(message) {
  emit({ type: "log", message: String(message) });
}

let baileys;
try {
  const requireFromRoot = createRequire(path.join(root, "package.json"));
  baileys = requireFromRoot("@whiskeysockets/baileys");
} catch (e1) {
  try {
    baileys = await import("@whiskeysockets/baileys");
  } catch {
    emit({
      type: "fatal",
      message:
        "Baileys (@whiskeysockets/baileys) tidak ditemukan di node_modules. Jalankan 'npm install' di folder EMORA, atau nonaktifkan WhatsApp di gateway config.",
    });
    process.exit(1);
  }
}
const {
  default: makeWASocket,
  useMultiFileAuthState,
  DisconnectReason,
  fetchLatestBaileysVersion,
  makeCacheableSignalKeyStore,
  getContentType,
  downloadMediaMessage,
  jidDecode,
  Browsers,
} = baileys;

let pino;
try {
  const requireFromRoot = createRequire(path.join(root, "package.json"));
  pino = requireFromRoot("pino");
} catch {
  pino = () => ({ level: "silent", child: () => pino(), info() {}, warn() {}, error() {}, debug() {}, trace() {} });
}
const silent = pino({ level: "silent" });

if (!phone) {
  emit({ type: "fatal", message: "[WA] WA_PHONE_NUMBER tidak ditemukan. Gateway dibatalkan." });
  process.exit(1);
}

// Lock file (main.js): satu instance saja.
const lockFile = path.join(root, "wa.lock");
if (!oneshot) {
  try {
    const pid = parseInt(fs.readFileSync(lockFile, "utf8").trim(), 10);
    if (pid && pid !== process.pid) {
      try {
        process.kill(pid, 0);
        emit({ type: "fatal", message: `[WA] Instance lain sudah berjalan (PID: ${pid}). Hentikan dulu sebelum menjalankan ulang.` });
        process.exit(1);
      } catch {
        log("[WA] Lock basi ditemukan, diabaikan.");
      }
    }
  } catch {}
  try { fs.writeFileSync(lockFile, String(process.pid)); } catch {}
}
function releaseLock() {
  try {
    if (fs.readFileSync(lockFile, "utf8").trim() === String(process.pid)) fs.unlinkSync(lockFile);
  } catch {}
}
process.on("exit", releaseLock);

let sock = null;
let retryCount = 0;
let isReconnecting = false;
const MAX_RETRY = 5;
const RETRY_DELAYS = [5000, 10000, 15000, 20000, 30000];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function decodeJid(jid) {
  if (!jid) return jid;
  if (/:\d+@/gi.test(jid)) {
    const decoded = jidDecode(jid);
    return decoded ? `${decoded.user}@${decoded.server}` : jid;
  }
  return jid;
}

function extractBody(m, mtype) {
  const msg = m.message || {};
  try {
    switch (mtype) {
      case "interactiveResponseMessage":
        return JSON.parse(msg.interactiveResponseMessage?.nativeFlowResponseMessage?.paramsJson || "{}").id || "";
      case "conversation":
        return msg.conversation || "";
      case "imageMessage":
      case "videoMessage":
        return msg[mtype]?.caption || "";
      case "extendedTextMessage":
        return msg.extendedTextMessage?.text || "";
      case "buttonsResponseMessage":
        return msg.buttonsResponseMessage?.selectedButtonId || "";
      case "listResponseMessage":
        return msg.listResponseMessage?.singleSelectReply?.selectedRowId || "";
      case "templateButtonReplyMessage":
        return msg.templateButtonReplyMessage?.selectedId || "";
      default:
        return "";
    }
  } catch {
    return "";
  }
}

const MEDIA_KINDS = {
  imageMessage: "image",
  videoMessage: "video",
  documentMessage: "document",
  audioMessage: "audio",
  stickerMessage: "sticker",
};

function normalizeMessage(m) {
  if (!m.message) return null;
  let mtype = getContentType(m.message);
  if (["ephemeralMessage", "viewOnceMessage", "viewOnceMessageV2"].includes(mtype)) {
    m.message = m.message[mtype].message;
    mtype = getContentType(m.message);
  }
  const body = extractBody(m, mtype);
  const mediaKind = MEDIA_KINDS[mtype] || null;
  const mediaMsg = mediaKind ? m.message[mtype] : null;
  const ctx =
    m.message?.extendedTextMessage?.contextInfo ||
    mediaMsg?.contextInfo ||
    null;
  return {
    key: {
      remoteJid: m.key.remoteJid,
      participant: m.key.participant || null,
      fromMe: !!m.key.fromMe,
      id: m.key.id,
    },
    pushName: m.pushName || "Unknown",
    mtype,
    body,
    media: mediaKind
      ? {
          kind: mediaKind,
          mime: mediaMsg?.mimetype || "application/octet-stream",
          caption: mediaMsg?.caption || "",
          fileName: mediaMsg?.fileName || null,
        }
      : null,
    quoted: ctx?.stanzaId
      ? { id: ctx.stanzaId, participant: ctx.participant || null }
      : null,
    raw: m,
  };
}

async function createSocket() {
  const { state, saveCreds } = await useMultiFileAuthState(authDir);
  const { version } = await fetchLatestBaileysVersion();
  const s = makeWASocket({
    version,
    logger: silent,
    browser: Browsers.macOS("Chrome"),
    auth: {
      creds: state.creds,
      keys: makeCacheableSignalKeyStore(state.keys, silent),
    },
    markOnlineOnConnect: true,
    generateHighQualityLinkPreview: true,
    syncFullHistory: false,
    connectTimeoutMs: 60000,
    keepAliveIntervalMs: 30000,
    defaultQueryTimeoutMs: 60000,
    retryRequestDelayMs: 250,
  });
  s.ev.on("creds.update", saveCreds);
  return { sock: s, wasRegistered: !!state.creds.registered };
}

async function scheduleReconnect() {
  if (isReconnecting) return;
  isReconnecting = true;
  retryCount++;
  if (retryCount > MAX_RETRY) {
    emit({ type: "fatal", message: "Gagal reconnect setelah 5x percobaan. Bot dihentikan." });
    releaseLock();
    process.exit(1);
  }
  const delay = RETRY_DELAYS[Math.min(retryCount, RETRY_DELAYS.length - 1)];
  log(`[WA] Reconnect percobaan ${retryCount}/${MAX_RETRY} dalam ${delay / 1000}s...`);
  await sleep(delay);
  isReconnecting = false;
  startBot();
}

async function startBot() {
  let created;
  try {
    created = await createSocket();
  } catch (e) {
    log(`[WA] Gagal membuat socket: ${e.message}`);
    scheduleReconnect();
    return;
  }
  sock = created.sock;
  const wasRegistered = created.wasRegistered;
  let pairingRequested = false;

  sock.ev.on("connection.update", async (update) => {
    const { connection, lastDisconnect, qr } = update;
    if (!wasRegistered && !pairingRequested && qr !== undefined) {
      pairingRequested = true;
      try {
        log(`[ PAIRING ] Meminta kode untuk nomor ${phone}...`);
        const code = await sock.requestPairingCode(phone, process.env.PAIRING_CODE || undefined);
        emit({ type: "pairing_code", code });
        log(`[ KODE PAIRING ] ${code}`);
      } catch (e) {
        log(`[WA] Gagal meminta pairing code: ${e.message}`);
      }
    }
    if (connection === "open") {
      retryCount = 0;
      isReconnecting = false;
      log("[ SUCCESS ] Bot berhasil terhubung");
      emit({
        type: "connection",
        state: "open",
        me: decodeJid(sock.user?.id || ""),
      });
    } else if (connection === "close") {
      const statusCode = lastDisconnect?.error?.output?.statusCode;
      log(`[ KONEKSI ] Terputus — status: ${statusCode}`);
      emit({ type: "connection", state: "close", statusCode: statusCode || null });
      sock = null;
      if (oneshot) {
        if (statusCode !== DisconnectReason.loggedOut) {
          emit({ type: "fatal", message: "WhatsApp connection closed unexpectedly" });
        }
        process.exit(statusCode === DisconnectReason.loggedOut ? 1 : 1);
      }
      if (statusCode === 428) {
        log("Koneksi direbut instance lain (428). Pastikan tidak ada proses bot lain yang berjalan! Menunggu 15 detik sebelum reconnect...");
        await sleep(15000);
        scheduleReconnect();
      } else if (statusCode === DisconnectReason.loggedOut || statusCode === 401) {
        if (wasRegistered) {
          log("[WA] Akun logout. Menghapus sesi...");
          try { fs.rmSync(authDir, { recursive: true, force: true }); } catch {}
        } else {
          log("[WA] Koneksi ditutup saat proses pairing.");
        }
        scheduleReconnect();
      } else if (statusCode === 403) {
        emit({ type: "fatal", message: "[WA] Nomor diblokir oleh WhatsApp. Bot dihentikan." });
        releaseLock();
        process.exit(1);
      } else {
        log("[ RECONNECT ] Menyambungkan ulang...");
        scheduleReconnect();
      }
    }
  });

  sock.ev.on("messages.upsert", ({ messages }) => {
    for (const m of messages || []) {
      const normalized = normalizeMessage(m);
      if (normalized) emit({ type: "message", message: normalized });
    }
  });
}

// ── Request dari Rust ────────────────────────────────────────────────────────
async function handleRequest(method, params) {
  if (method === "stop") {
    try { sock?.end(new Error("stopped by manager")); } catch {}
    releaseLock();
    setTimeout(() => process.exit(0), 50);
    return { stopped: true };
  }
  if (!sock) throw new Error("WhatsApp client belum aktif.");
  switch (method) {
    case "send_text": {
      const opts = params.quoted
        ? { quoted: params.quoted }
        : undefined;
      await sock.sendMessage(params.jid, { text: params.text }, opts);
      return { sent: true };
    }
    case "send_document": {
      await sock.sendMessage(params.jid, {
        document: { url: params.path },
        fileName: path.basename(params.path),
        caption: params.caption || "",
      });
      return { sent: true };
    }
    case "presence": {
      await sock.sendPresenceUpdate(params.state, params.jid);
      return { ok: true };
    }
    case "group_metadata": {
      const meta = await sock.groupMetadata(params.jid);
      return {
        subject: meta.subject || null,
        participants: (meta.participants || []).map((p) => ({
          id: p.id,
          jid: p.jid || null,
          lid: p.lid || null,
          admin: p.admin || null,
          name: p.notify || p.name || null,
        })),
      };
    }
    case "group_participants": {
      const res = await sock.groupParticipantsUpdate(
        params.jid,
        params.participants,
        params.action
      );
      return { results: (res || []).map((r) => ({ jid: r.jid, status: String(r.status) })) };
    }
    case "delete_message": {
      await sock.sendMessage(params.jid, { delete: params.key });
      return { ok: true };
    }
    case "download_media": {
      const buffer = await downloadMediaMessage(
        params.raw,
        "buffer",
        {},
        { logger: silent, reuploadRequest: sock.updateMediaMessage }
      );
      fs.mkdirSync(downloadDir, { recursive: true });
      const mime = params.mime || "application/octet-stream";
      const ext = (mime.split("/")[1] || "bin").split(";")[0].trim() || "bin";
      const filename = `wa_${Date.now()}_${crypto.randomBytes(4).toString("hex")}.${ext}`;
      const filePath = path.join(downloadDir, filename);
      fs.writeFileSync(filePath, buffer);
      return { path: filePath, filename, size: buffer.length, mime };
    }
    case "lid_for_pn": {
      try {
        const lid = await sock.signalRepository.lidMapping.getLIDForPN(
          `${params.number}@s.whatsapp.net`
        );
        return { lid: lid ? lid.split("@")[0] : null };
      } catch {
        return { lid: null };
      }
    }
    default:
      throw new Error(`method sidecar tidak dikenal: ${method}`);
  }
}

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", async (line) => {
  if (!line.trim()) return;
  let req;
  try {
    req = JSON.parse(line);
  } catch {
    return;
  }
  try {
    const result = await handleRequest(req.method, req.params || {});
    emit({ type: "response", id: req.id, ok: true, result });
  } catch (e) {
    emit({ type: "response", id: req.id, ok: false, error: e.message || String(e) });
  }
});
rl.on("close", () => {
  releaseLock();
  process.exit(0);
});

startBot();
