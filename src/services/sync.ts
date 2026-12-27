import { invoke } from "@tauri-apps/api/core";
import { isMacOS } from "@/services/platform";

/**
 * 多设备同步引擎。
 *
 * 设计沿用「一个同步码 = 账号 + 密钥」：
 *
 *   同步码（默认 XP2 高熵 128-bit Base32 密钥；向下兼容旧版 XP1 与 6 位数字码）
 *     └─ master
 *          ├─ room_id     = HKDF(master, "xpaste-room-v1")     公开，给中继/局域网路由用
 *          ├─ content_key = HKDF(master, "xpaste-content-v1")  AES-256-GCM 内容密钥，永不出本机
 *          ├─ proof       = HKDF(master, "xpaste-auth-v1")     中继鉴权凭证
 *          └─ lan_auth    = HKDF(master, "xpaste-lan-auth-v1") 局域网 UDP/TCP HMAC-SHA256 鉴权密钥
 *
 * 中继与局域网监听端口都只能看到密文与 IV；局域网广播与推送均附带 HMAC-SHA256 与时间戳防重放，
 * 防止同网段嗅探 roomId 后伪造推送或污染邻居表。
 */

const STORAGE_KEY = "xpaste.sync.v1";

/** 旧版 6 位数字同步码长度（仅作向下兼容）。 */
export const CODE_LENGTH = 6;

/** 新版 XP2 同步码载荷字节数：16 字节 = 128-bit 熵，编码为 26 位 Base32。 */
const XP2_BYTES = 16;

/** 旧版 6 位数字码空间有限，继续保留 12 万次 PBKDF2 拉伸以兼容旧端。 */
const LEGACY_CODE_ITERATIONS = 120_000;

/** 默认中继地址：构建时通过 VITE_XPASTE_RELAY 注入；留空时自动退化为局域网直连。 */
export const DEFAULT_RELAY = String(import.meta.env.VITE_XPASTE_RELAY ?? "").trim();

/** 单次搬运条数与体积上限，与服务端限制对齐。 */
const PUSH_BATCH = 50;
const PULL_BATCH_TIMEOUT_MS = 15000;
const PUSH_BATCH_TIMEOUT_MS = 45000;
const PUSH_MAX_BYTES = 8 * 1024 * 1024;

/** 首次开启同步时只回推最近 7 天，避免把几年的历史一次性灌进中继或对端。 */
const INITIAL_BACKFILL_MS = 7 * 24 * 3600 * 1000;

/** 最多保留的对端水位条目数，避免长期漫游后 localStorage 无限膨胀。 */
const MAX_PEER_WATERMARKS = 64;

export type SyncMode = "both" | "send" | "receive";

export interface SyncWatermark {
  ts: number;
  id: number;
}

export interface SyncConfig {
  enabled: boolean;
  /** 同步码（新版 XP2-... 高熵码，兼容旧版 XP1-... 与 6 位数字） */
  code: string;
  /** 同步方向，默认双向 */
  mode: SyncMode;
  /** 中继地址，可以带 ?sharecode= */
  relay: string;
  /** 只在局域网内直连，不走中继 */
  lanOnly: boolean;
  /** 手动登记的对端地址（`ip:port`） */
  manualPeers: string[];
  /** 已经拉到的中继序号 */
  cursor: number;
  /** 已经推上去的本地时间戳水位（created_at） */
  pushedUpTo: number;
  /** 同毫秒复合游标的最后一条本地记录 ID */
  pushedUpToId: number;
  /** 局域网通道默认起始水位（新发现的邻居从这里开始补发） */
  lanPushedUpTo: number;
  /** 按对端地址独立维护的局域网发送水位，避免 A 收到 B 没收到导致 B 永久丢消息 */
  lanPeerWatermarks: Record<string, SyncWatermark>;
  deviceName: string;
  /** 是否连图片一起同步 */
  syncImages: boolean;
  lastSyncAt: number;
  lastError: string;
  lastPulled: number;
  lastPushed: number;
}

export interface SyncStatus {
  running: boolean;
  busy: boolean;
  lastSyncAt: number;
  lastPulled: number;
  lastPushed: number;
  lastError: string;
  lanPeers: number;
  lanPeerNames: string[];
  lanUnreachable: string[];
  skipped: number;
}

interface Keys {
  roomId: string;
  key: CryptoKey;
  proof: string;
  lanAuthKey: string;
}

interface ExportedItem {
  id: number;
  format: string;
  category: string;
  text: string | null;
  html: string | null;
  color: string | null;
  filePath: string | null;
  image?: string | null;
  createdAt: number;
  copyCount: number;
}

interface SealedRecord {
  id: string;
  iv: string;
  ct: string;
  ts: number;
}

interface RemoteRecord extends SealedRecord {
  seq: number;
}

interface LanRecord {
  id: string;
  kind: string;
  iv: string;
  ct: string;
  ts: number;
}

interface LanPeer {
  addr: string;
  device: string;
  lastSeenMs: number;
  manual?: boolean;
}

interface LanProbe {
  addr: string;
  device: string;
  ok: boolean;
  error: string;
}

interface PublishResult {
  acceptedAddrs: string[];
  failures: string[];
}

export interface LanDiagnosis {
  started: boolean;
  roomConfigured: boolean;
  device: string;
  servicePort: number;
  discoveryPort: number;
  localAddrs: string[];
  lastError: string;
  peers: LanProbe[];
  inbox: number;
}

export interface AddPeerResult {
  addr: string;
  ok: boolean;
  message: string;
}

const enc = new TextEncoder();
const dec = new TextDecoder();

const B32_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

// ── 配置持久化 ────────────────────────────────────────────────

function defaultConfig(): SyncConfig {
  return {
    enabled: false,
    code: "",
    mode: "both",
    relay: DEFAULT_RELAY,
    lanOnly: false,
    manualPeers: [],
    cursor: 0,
    pushedUpTo: 0,
    pushedUpToId: 0,
    lanPushedUpTo: 0,
    lanPeerWatermarks: {},
    deviceName: isMacOS ? "Mac" : "PC",
    syncImages: false,
    lastSyncAt: 0,
    lastError: "",
    lastPulled: 0,
    lastPushed: 0
  };
}

function sanitizeWatermarks(raw: unknown): Record<string, SyncWatermark> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const result: Record<string, SyncWatermark> = {};
  for (const [addr, val] of Object.entries(raw as Record<string, unknown>)) {
    if (!val || typeof val !== "object") continue;
    const ts = Number((val as { ts?: unknown }).ts);
    const id = Number((val as { id?: unknown }).id);
    if (Number.isFinite(ts) && ts >= 0) {
      result[addr] = { ts, id: Number.isFinite(id) && id >= 0 ? id : 0 };
    }
  }
  return result;
}

export function loadConfig(): SyncConfig {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return defaultConfig();
    const parsed = JSON.parse(raw) as Partial<SyncConfig>;
    const merged: SyncConfig = { ...defaultConfig(), ...parsed };

    if (!merged.relay && DEFAULT_RELAY) {
      merged.relay = DEFAULT_RELAY;
    }
    if (!Array.isArray(merged.manualPeers)) {
      merged.manualPeers = [];
    }
    if (typeof merged.pushedUpToId !== "number" || !Number.isFinite(merged.pushedUpToId)) {
      merged.pushedUpToId = 0;
    }
    if (typeof parsed.lanPushedUpTo !== "number" || !parsed.lanPushedUpTo) {
      merged.lanPushedUpTo = merged.pushedUpTo || Date.now() - INITIAL_BACKFILL_MS;
    }
    merged.lanPeerWatermarks = sanitizeWatermarks(parsed.lanPeerWatermarks);

    const normalized = merged.code ? normalizeCode(merged.code) : "";
    if (merged.code && !normalized) {
      merged.code = "";
      merged.enabled = false;
      merged.cursor = 0;
    } else if (normalized && normalized !== merged.code) {
      merged.code = normalized;
      try {
        window.localStorage.setItem(STORAGE_KEY, JSON.stringify(merged));
      } catch {
        // 写不进去就只在本次会话使用规范化后的值
      }
    }
    return merged;
  } catch {
    return defaultConfig();
  }
}

export function saveConfig(patch: Partial<SyncConfig>): SyncConfig {
  const next = { ...loadConfig(), ...patch };
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    // 写不进去就只在本次会话生效
  }
  window.dispatchEvent(new CustomEvent("xpaste:sync-config", { detail: next }));
  return next;
}

export function subscribeConfig(listener: (config: SyncConfig) => void): () => void {
  const handler = (event: Event) => listener((event as CustomEvent<SyncConfig>).detail);
  window.addEventListener("xpaste:sync-config", handler);
  return () => window.removeEventListener("xpaste:sync-config", handler);
}

// ── 同步码（高熵 XP2 + 兼容旧版 XP1 与 6 位数字）────────────────

function base32Encode(bytes: Uint8Array): string {
  let bits = 0;
  let value = 0;
  let out = "";
  for (const byte of bytes) {
    value = (value << 8) | byte;
    bits += 8;
    while (bits >= 5) {
      out += B32_ALPHABET[(value >>> (bits - 5)) & 31];
      bits -= 5;
    }
  }
  if (bits > 0) {
    out += B32_ALPHABET[(value << (5 - bits)) & 31];
  }
  return out;
}

function base32Decode(text: string): Uint8Array<ArrayBuffer> {
  let bits = 0;
  let value = 0;
  const out: number[] = [];
  for (const char of text) {
    const index = B32_ALPHABET.indexOf(char);
    if (index < 0) continue;
    value = (value << 5) | index;
    bits += 5;
    if (bits >= 8) {
      out.push((value >>> (bits - 8)) & 0xff);
      bits -= 8;
    }
  }
  return new Uint8Array(out);
}

function groupBy4(raw: string): string {
  return raw.replace(/(.{4})(?=.)/g, "$1-");
}

/** 生成新的高熵同步码：128-bit 随机数（XP2-XXXX-XXXX-...，26 位 Base32）。 */
export function generateCode(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(XP2_BYTES));
  return `XP2-${groupBy4(base32Encode(bytes))}`;
}

/** 判断是否为旧版 6 位低熵数字同步码（兼容旧端，界面提示可随时换新高熵码）。 */
export function isWeakLegacyCode(code: string): boolean {
  return /^\d{6}$/.test(code);
}

/** 格式化展示同步码：6 位数字按 3+3 分组，XP2/XP1 原样分组展示。 */
export function formatSyncCode(code: string): string {
  if (!code) return "";
  if (/^\d{6}$/.test(code)) {
    return `${code.slice(0, 3)} ${code.slice(3)}`;
  }
  return code;
}

/**
 * 归一化用户输入的同步码；格式不对返回 null。
 *
 * 支持三种形态：
 * 1. 新版高熵码：`XP2-XXXX-...`（128-bit Base32，忽略大小写/空格/连字符）
 * 2. 旧版长码：`XP1-...`（256-bit Base32，完整保留原始 256-bit 熵，不再降级为 6 位数字）
 * 3. 旧版短码：6 位数字（例如 `123 456`），用于与未升级设备互通
 */
export function normalizeCode(input: string): string | null {
  const trimmed = input.trim();
  if (!trimmed) return null;

  if (/^XP2/i.test(trimmed)) {
    const body = trimmed.replace(/^XP2-?/i, "").toUpperCase().replace(/[^A-Z2-7]/g, "");
    const bytes = base32Decode(body);
    if (bytes.length !== XP2_BYTES) return null;
    return `XP2-${groupBy4(base32Encode(bytes))}`;
  }

  const xp1Body = trimmed.replace(/^XP1-?/i, "").toUpperCase().replace(/[^A-Z2-7]/g, "");
  const looksXp1 = /^XP1/i.test(trimmed) || (/[A-Za-z]/.test(trimmed) && xp1Body.length >= 48);
  if (looksXp1) {
    const bytes = base32Decode(xp1Body);
    if (bytes.length !== 32) return null;
    return `XP1-${groupBy4(base32Encode(bytes))}`;
  }

  // 允许粘贴无前缀的 26 位 Base32（XP2 本体）
  if (/[A-Za-z]/.test(trimmed)) {
    const bare = trimmed.toUpperCase().replace(/[^A-Z2-7]/g, "");
    if (bare.length === 26) {
      const bytes = base32Decode(bare);
      if (bytes.length === XP2_BYTES) {
        return `XP2-${groupBy4(base32Encode(bytes))}`;
      }
    }
    return null;
  }

  const digits = trimmed.replace(/\D/g, "");
  return digits.length === CODE_LENGTH ? digits : null;
}

// ── 密钥推导与加解密 ──────────────────────────────────────────

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** 分块转 Base64，避免大图单字节拼接退化或 `apply` 栈溢出。 */
function toBase64(bytes: Uint8Array): string {
  const CHUNK = 0x8000;
  const parts: string[] = [];
  for (let i = 0; i < bytes.length; i += CHUNK) {
    const slice = bytes.subarray(i, Math.min(i + CHUNK, bytes.length));
    parts.push(String.fromCharCode(...slice));
  }
  return window.btoa(parts.join(""));
}

function fromBase64(text: string): Uint8Array<ArrayBuffer> {
  const binary = window.atob(text);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
  return out;
}

const keyCache = new Map<string, Promise<Keys>>();

function deriveKeys(code: string): Promise<Keys> {
  const cached = keyCache.get(code);
  if (cached) return cached;
  const task = deriveKeysUncached(code);
  keyCache.set(code, task);
  task.catch(() => keyCache.delete(code));
  return task;
}

async function deriveMasterBytes(code: string): Promise<Uint8Array<ArrayBuffer>> {
  if (/^XP2-/i.test(code)) {
    const body = code.replace(/^XP2-/i, "").replace(/[^A-Z2-7]/g, "");
    const raw = base32Decode(body);
    if (raw.length !== XP2_BYTES) {
      throw new Error("同步码格式无效");
    }
    const ikm = await crypto.subtle.importKey("raw", raw, "HKDF", false, ["deriveBits"]);
    return new Uint8Array(
      await crypto.subtle.deriveBits(
        {
          name: "HKDF",
          hash: "SHA-256",
          salt: enc.encode("xpaste-master-xp2-v1"),
          info: enc.encode("xpaste-code-xp2")
        },
        ikm,
        256
      )
    );
  }

  if (/^XP1-/i.test(code)) {
    const body = code.replace(/^XP1-/i, "").replace(/[^A-Z2-7]/g, "");
    const raw = base32Decode(body);
    if (raw.length !== 32) {
      throw new Error("同步码格式无效");
    }
    return raw;
  }

  if (/^\d{6}$/.test(code)) {
    const material = await crypto.subtle.importKey(
      "raw",
      enc.encode(`xpaste-code-v2:${code}`),
      "PBKDF2",
      false,
      ["deriveBits"]
    );
    return new Uint8Array(
      await crypto.subtle.deriveBits(
        {
          name: "PBKDF2",
          hash: "SHA-256",
          salt: enc.encode("xpaste-salt-v2"),
          iterations: LEGACY_CODE_ITERATIONS
        },
        material,
        256
      )
    );
  }

  throw new Error("同步码格式无效");
}

async function deriveKeysUncached(code: string): Promise<Keys> {
  const master = await deriveMasterBytes(code);

  const base = await crypto.subtle.importKey("raw", master, "HKDF", false, [
    "deriveBits",
    "deriveKey"
  ]);

  const roomBits = new Uint8Array(
    await crypto.subtle.deriveBits(
      {
        name: "HKDF",
        hash: "SHA-256",
        salt: enc.encode("xpaste-room-v1"),
        info: new Uint8Array(0)
      },
      base,
      128
    )
  );
  const roomId = toHex(roomBits);

  const contentKey = await crypto.subtle.deriveKey(
    {
      name: "HKDF",
      hash: "SHA-256",
      salt: roomBits,
      info: enc.encode("xpaste-content-v1")
    },
    base,
    { name: "AES-GCM", length: 256 },
    false,
    ["encrypt", "decrypt"]
  );

  const proof = toHex(
    new Uint8Array(
      await crypto.subtle.deriveBits(
        {
          name: "HKDF",
          hash: "SHA-256",
          salt: enc.encode("xpaste-auth-v1"),
          info: enc.encode(roomId)
        },
        base,
        256
      )
    )
  );

  const lanAuthKey = toHex(
    new Uint8Array(
      await crypto.subtle.deriveBits(
        {
          name: "HKDF",
          hash: "SHA-256",
          salt: enc.encode("xpaste-lan-auth-v1"),
          info: enc.encode(roomId)
        },
        base,
        256
      )
    )
  );

  return { roomId, key: contentKey, proof, lanAuthKey };
}

async function sealItem(keys: Keys, item: ExportedItem, deviceName: string): Promise<LanRecord> {
  const id = crypto.randomUUID();
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const payload = {
    v: 1,
    format: item.format,
    category: item.category,
    text: item.text,
    html: item.html,
    color: item.color,
    filePath: item.filePath,
    image: item.image ?? null,
    createdAt: item.createdAt,
    copyCount: item.copyCount,
    device: deviceName
  };
  const ct = await crypto.subtle.encrypt(
    { name: "AES-GCM", iv, additionalData: enc.encode(`${keys.roomId}|${id}`) },
    keys.key,
    enc.encode(JSON.stringify(payload))
  );
  return {
    id,
    kind: "text",
    iv: toBase64(iv),
    ct: toBase64(new Uint8Array(ct)),
    ts: Date.now()
  };
}

async function openRecord(keys: Keys, record: SealedRecord) {
  const iv = fromBase64(record.iv);
  const plain = await crypto.subtle.decrypt(
    { name: "AES-GCM", iv, additionalData: enc.encode(`${keys.roomId}|${record.id}`) },
    keys.key,
    fromBase64(record.ct)
  );
  const payload = JSON.parse(dec.decode(new Uint8Array(plain))) as {
    format?: string;
    category?: string;
    text?: string | null;
    html?: string | null;
    color?: string | null;
    filePath?: string | null;
    image?: string | null;
    createdAt?: number;
    copyCount?: number;
    device?: string | null;
  };
  return {
    format: payload.format ?? "text",
    category: payload.category ?? "text",
    text: payload.text ?? null,
    html: payload.html ?? null,
    color: payload.color ?? null,
    filePath: payload.filePath ?? null,
    image: payload.image ?? null,
    createdAt: payload.createdAt ?? record.ts ?? Date.now(),
    copyCount: payload.copyCount ?? 1,
    device: payload.device ?? null
  };
}

// ── 传输 ──────────────────────────────────────────────────────

function isLoopbackHost(hostname: string): boolean {
  return hostname === "localhost" || hostname === "127.0.0.1" || hostname === "[::1]";
}

/**
 * 拼中继地址：保留子路径前缀（适配反向代理部署在 /sync 等子路径的场景），
 * 并强制校验证书协议（除本机回环调试外必须使用 HTTPS，防止 x-xp-proof 明文泄露）。
 */
export function buildRelayEndpoint(relay: string, path: string): string {
  const base = new URL(relay);
  if (base.protocol !== "https:" && !(base.protocol === "http:" && isLoopbackHost(base.hostname))) {
    throw new Error("中继地址必须使用 HTTPS 协议");
  }
  const share = base.searchParams.get("sharecode");
  const basePath = base.pathname.replace(/\/+$/, "");
  const cleanPath = path.startsWith("/") ? path : `/${path}`;
  const target = new URL(`${basePath}${cleanPath}`, base.origin);
  if (share) {
    target.searchParams.set("sharecode", share);
  }
  return target.toString();
}

async function request(
  relay: string,
  path: string,
  init: { method: string; proof: string; body?: string; timeout?: number; signal?: AbortSignal }
): Promise<any> {
  const controller = new AbortController();
  const onParentAbort = () => controller.abort();
  if (init.signal) {
    if (init.signal.aborted) {
      throw new DOMException("Aborted", "AbortError");
    }
    init.signal.addEventListener("abort", onParentAbort, { once: true });
  }
  const timer = window.setTimeout(
    () => controller.abort(),
    init.timeout ?? PULL_BATCH_TIMEOUT_MS
  );
  try {
    const response = await fetch(buildRelayEndpoint(relay, path), {
      method: init.method,
      body: init.body,
      signal: controller.signal,
      headers: {
        "content-type": "application/json",
        "x-xp-proof": init.proof
      }
    });
    const text = await response.text();
    let body: any = null;
    try {
      body = text ? JSON.parse(text) : null;
    } catch {
      body = null;
    }
    if (!response.ok) {
      const reason = body?.error ?? `HTTP ${response.status}`;
      throw new Error(
        response.status === 403 ? "同步码与房间不匹配" : `中继返回：${reason}`
      );
    }
    return body;
  } finally {
    window.clearTimeout(timer);
    init.signal?.removeEventListener("abort", onParentAbort);
  }
}

// ── 同步主流程 ────────────────────────────────────────────────

let timer: number | null = null;
let busy = false;
/** 单调递增代次：切换房间/关闭同步时立即使进行中的旧请求失效并中止。 */
let syncGeneration = 0;
let activeAbortController: AbortController | null = null;

function bumpGeneration() {
  syncGeneration += 1;
  activeAbortController?.abort();
  activeAbortController = null;
}

let status: SyncStatus = {
  running: false,
  busy: false,
  lastSyncAt: 0,
  lastPulled: 0,
  lastPushed: 0,
  lastError: "",
  lanPeers: 0,
  lanPeerNames: [],
  lanUnreachable: [],
  skipped: 0
};

function setStatus(patch: Partial<SyncStatus>) {
  status = { ...status, ...patch };
  window.dispatchEvent(new CustomEvent("xpaste:sync-status", { detail: status }));
}

export function getStatus(): SyncStatus {
  return status;
}

export function subscribeStatus(listener: (value: SyncStatus) => void): () => void {
  const handler = (event: Event) => listener((event as CustomEvent<SyncStatus>).detail);
  window.addEventListener("xpaste:sync-status", handler);
  return () => window.removeEventListener("xpaste:sync-status", handler);
}

/** 导出并加密一批本地新增内容，使用 (createdAt, id) 复合水位避免同毫秒记录漏同步。 */
async function collectSealed(
  config: SyncConfig,
  keys: Keys,
  since: SyncWatermark
): Promise<{ items: LanRecord[]; watermark: SyncWatermark }> {
  const batch = await invoke<ExportedItem[]>("sync_export_items", {
    sinceTs: since.ts,
    sinceId: since.id,
    limit: PUSH_BATCH,
    includeImages: config.syncImages
  });
  const items: LanRecord[] = [];
  let bytes = 0;
  let watermark: SyncWatermark = { ts: since.ts, id: since.id };
  for (const item of batch) {
    if (item.format === "image" && (!config.syncImages || !item.image)) {
      watermark = { ts: item.createdAt, id: item.id };
      continue;
    }
    const sealed = await sealItem(keys, item, config.deviceName);
    if (items.length > 0 && bytes + sealed.ct.length > PUSH_MAX_BYTES) break;
    items.push(sealed);
    bytes += sealed.ct.length;
    watermark = { ts: item.createdAt, id: item.id };
  }
  return { items, watermark };
}

async function pushOnce(
  config: SyncConfig,
  keys: Keys,
  gen: number,
  signal: AbortSignal
): Promise<number> {
  const since: SyncWatermark = { ts: config.pushedUpTo, id: config.pushedUpToId };
  const { items, watermark } = await collectSealed(config, keys, since);
  if (gen !== syncGeneration) return 0;

  if (items.length === 0) {
    if (watermark.ts !== since.ts || watermark.id !== since.id) {
      saveConfig({ pushedUpTo: watermark.ts, pushedUpToId: watermark.id });
    }
    return 0;
  }

  await request(config.relay, "/api/push", {
    method: "POST",
    proof: keys.proof,
    body: JSON.stringify({ room: keys.roomId, items }),
    timeout: config.syncImages ? PUSH_BATCH_TIMEOUT_MS : PULL_BATCH_TIMEOUT_MS,
    signal
  });
  if (gen !== syncGeneration) return 0;

  if (watermark.ts !== since.ts || watermark.id !== since.id) {
    saveConfig({ pushedUpTo: watermark.ts, pushedUpToId: watermark.id });
  }
  return items.length;
}

async function importRecords(
  keys: Keys,
  records: SealedRecord[]
): Promise<{ imported: number; skipped: number }> {
  if (records.length === 0) return { imported: 0, skipped: 0 };
  const incoming = [];
  let skipped = 0;
  for (const record of records) {
    try {
      incoming.push(await openRecord(keys, record));
    } catch {
      skipped += 1;
    }
  }
  if (incoming.length === 0) return { imported: 0, skipped };
  await invoke<number>("sync_import_items", { items: incoming });
  return { imported: incoming.length, skipped };
}

async function pullOnce(
  config: SyncConfig,
  keys: Keys,
  gen: number,
  signal: AbortSignal
): Promise<{ imported: number; skipped: number }> {
  const result = await request(
    config.relay,
    `/api/pull?room=${encodeURIComponent(keys.roomId)}&since=${config.cursor}`,
    { method: "GET", proof: keys.proof, signal }
  );
  if (gen !== syncGeneration) return { imported: 0, skipped: 0 };

  const records: RemoteRecord[] = Array.isArray(result?.items) ? result.items : [];
  const { imported, skipped } = await importRecords(keys, records);
  if (gen !== syncGeneration) return { imported: 0, skipped: 0 };

  const rawSeq = result?.seq;
  const nextCursor =
    typeof rawSeq === "number" && Number.isFinite(rawSeq) ? rawSeq : config.cursor;
  if (nextCursor !== config.cursor) {
    saveConfig({ cursor: nextCursor });
  }
  return { imported, skipped };
}

// ── 局域网直连 ────────────────────────────────────────────────

async function lanPeersOf(config: SyncConfig, keys: Keys): Promise<LanPeer[]> {
  await invoke("lan_sync_configure", {
    room: keys.roomId,
    device: config.deviceName,
    authKey: keys.lanAuthKey
  });
  await applyManualPeers(config);
  return invoke<LanPeer[]>("lan_sync_peers");
}

let lastProbeAt = 0;
let lastProbe: LanProbe[] = [];

/** 把底层局域网错误翻译成可执行提示。注意先匹配更具体的「拒绝接收」，避免被「拒绝」误吞。 */
export function explainLanError(raw: string): string {
  const text = raw || "";
  if (/拒绝接收|鉴权|MAC/i.test(text)) return "被对端拒绝，两台的同步码可能不一致";
  if (/refused|拒绝/i.test(text)) return "对端端口拒绝连接：那台设备可能没在运行、没开启同步，或被防火墙拦截";
  if (/timed? ?out|超时/i.test(text)) return "连接超时，多半是防火墙或网络隔离（AP 隔离）";
  if (/unreachable|No route|网络不可达/i.test(text)) return "网络不可达，两台设备可能不在同一网段";
  return text || "连接失败";
}

function formatProbeHost(probe: LanProbe): string {
  const host = probe.addr.split(":")[0] || probe.addr;
  return probe.device ? `${probe.device} · ${host}` : host;
}

async function probePeers(peers: LanPeer[]): Promise<LanProbe[]> {
  if (peers.length === 0) {
    lastProbeAt = 0;
    lastProbe = [];
    return [];
  }
  if (Date.now() - lastProbeAt < 20_000) return lastProbe;
  lastProbeAt = Date.now();
  lastProbe = await invoke<LanProbe[]>("lan_sync_probe").catch(() => []);
  return lastProbe;
}

function invalidateProbeCache() {
  lastProbeAt = 0;
  lastProbe = [];
}

async function applyManualPeers(config: SyncConfig): Promise<void> {
  for (const addr of config.manualPeers ?? []) {
    await invoke("lan_sync_add_peer", { addr }).catch(() => {});
  }
}

export async function addManualPeer(input: string): Promise<AddPeerResult> {
  const config = loadConfig();
  if (!config.enabled || !config.code) {
    throw new Error("请先开启同步，再加入设备");
  }
  const keys = await deriveKeys(config.code);
  await invoke("lan_sync_configure", {
    room: keys.roomId,
    device: config.deviceName,
    authKey: keys.lanAuthKey
  });
  const addr = await invoke<string>("lan_sync_add_peer", { addr: input });
  if (!config.manualPeers.includes(addr)) {
    saveConfig({ manualPeers: [...config.manualPeers, addr] });
  }
  invalidateProbeCache();

  const probes = await invoke<LanProbe[]>("lan_sync_probe").catch(() => []);
  const mine = probes.find((probe) => probe.addr === addr);
  if (!mine) {
    return {
      addr,
      ok: false,
      message: `已添加 ${addr}，但对方还没回应：确认那台设备也已开启同步并使用同一个同步码`
    };
  }
  return {
    addr,
    ok: mine.ok,
    message: mine.ok ? `已连上 ${mine.device || addr}` : explainLanError(mine.error)
  };
}

export function removeManualPeer(addr: string): SyncConfig {
  void invoke("lan_sync_remove_peer", { addr }).catch(() => {});
  invalidateProbeCache();
  const current = loadConfig();
  const nextPeers = (current.manualPeers ?? []).filter((item) => item !== addr);
  const nextWatermarks = { ...current.lanPeerWatermarks };
  delete nextWatermarks[addr];
  return saveConfig({ manualPeers: nextPeers, lanPeerWatermarks: nextWatermarks });
}

export async function lanLocalAddrs(): Promise<string[]> {
  return invoke<string[]>("lan_sync_local_addrs").catch(() => []);
}

export async function lanDiagnose(): Promise<LanDiagnosis | null> {
  return invoke<LanDiagnosis>("lan_sync_diagnose").catch(() => null);
}

function prunePeerWatermarks(
  watermarks: Record<string, SyncWatermark>,
  activeAddrs: Set<string>
): Record<string, SyncWatermark> {
  const keys = Object.keys(watermarks);
  if (keys.length <= MAX_PEER_WATERMARKS) return watermarks;
  const sorted = keys.sort((a, b) => {
    const aActive = activeAddrs.has(a) ? 1 : 0;
    const bActive = activeAddrs.has(b) ? 1 : 0;
    if (aActive !== bActive) return bActive - aActive;
    return (watermarks[b]?.ts ?? 0) - (watermarks[a]?.ts ?? 0);
  });
  const next: Record<string, SyncWatermark> = {};
  for (const key of sorted.slice(0, MAX_PEER_WATERMARKS)) {
    next[key] = watermarks[key];
  }
  return next;
}

/**
 * 跑一轮局域网同步：先收件入库，再按「每台邻居的独立水位」分组推送。
 * 这样多台邻居离线时长不同时，A 先收到不会推走 B 的水位，B 上线后会自动补齐。
 */
async function lanRound(
  config: SyncConfig,
  keys: Keys,
  peers: LanPeer[],
  gen: number,
  base: { pulled?: number; pushed?: number; tolerant?: boolean } = {}
): Promise<void> {
  const probes = await probePeers(peers);
  if (gen !== syncGeneration) return;

  const unreachable = probes
    .filter((probe) => !probe.ok)
    .map((probe) => `${formatProbeHost(probe)}：${explainLanError(probe.error)}`);

  let pulled = 0;
  let skipped = 0;
  if (config.mode !== "send") {
    const inbox = await invoke<LanRecord[]>("lan_sync_take");
    if (gen !== syncGeneration) return;
    const result = await importRecords(keys, inbox);
    pulled = result.imported;
    skipped = result.skipped;
  }

  let pushed = 0;
  if (config.mode !== "receive" && peers.length > 0) {
    const freshConfig = loadConfig();
    const defaultWm: SyncWatermark = {
      ts: freshConfig.lanPushedUpTo || Date.now() - INITIAL_BACKFILL_MS,
      id: 0
    };
    const watermarks: Record<string, SyncWatermark> = { ...freshConfig.lanPeerWatermarks };

    // 按当前水位分组，相同水位的邻居只加密导出一次并批量推送
    const groups = new Map<string, { wm: SyncWatermark; addrs: string[] }>();
    for (const peer of peers) {
      const wm = watermarks[peer.addr] ?? defaultWm;
      const key = `${wm.ts}:${wm.id}`;
      const existing = groups.get(key);
      if (existing) {
        existing.addrs.push(peer.addr);
      } else {
        groups.set(key, { wm, addrs: [peer.addr] });
      }
    }

    let watermarksDirty = false;
    let totalAcceptedPeers = 0;
    let hadPendingItems = false;
    const failureReasons: string[] = [];

    for (const group of groups.values()) {
      if (gen !== syncGeneration) return;
      const { items, watermark } = await collectSealed(freshConfig, keys, group.wm);
      if (gen !== syncGeneration) return;

      if (items.length === 0) {
        if (watermark.ts !== group.wm.ts || watermark.id !== group.wm.id) {
          for (const addr of group.addrs) {
            watermarks[addr] = watermark;
          }
          watermarksDirty = true;
        }
        continue;
      }

      hadPendingItems = true;
      const publishRes = await invoke<PublishResult>("lan_sync_publish", {
        items,
        targetAddrs: group.addrs
      });
      if (gen !== syncGeneration) return;

      if (publishRes.acceptedAddrs.length > 0) {
        totalAcceptedPeers += publishRes.acceptedAddrs.length;
        pushed = Math.max(pushed, items.length);
        for (const addr of publishRes.acceptedAddrs) {
          watermarks[addr] = watermark;
        }
        watermarksDirty = true;
      }
      if (publishRes.failures.length > 0) {
        failureReasons.push(...publishRes.failures);
      }
    }

    if (watermarksDirty) {
      const activeSet = new Set(peers.map((p) => p.addr));
      const pruned = prunePeerWatermarks(watermarks, activeSet);
      saveConfig({ lanPeerWatermarks: pruned });
    }

    if (hadPendingItems && totalAcceptedPeers === 0 && !base.tolerant) {
      const reason =
        failureReasons[0] || (await invoke<string>("lan_sync_error").catch(() => ""));
      const detail = unreachable[0] || explainLanError(reason) || "对端没有响应";
      throw new Error(`发送失败：${detail}`);
    }
  }

  if (gen !== syncGeneration) return;
  const now = Date.now();
  const totalPulled = (base.pulled ?? 0) + pulled;
  const totalPushed = (base.pushed ?? 0) + pushed;
  saveConfig({ lastSyncAt: now, lastError: "", lastPulled: totalPulled, lastPushed: totalPushed });
  setStatus({
    busy: false,
    lastSyncAt: now,
    lastPulled: totalPulled,
    lastPushed: totalPushed,
    lastError: "",
    lanPeers: peers.length,
    lanPeerNames: peers.map((peer) => peer.device || "设备"),
    lanUnreachable: unreachable,
    skipped
  });
}

async function relayRound(
  config: SyncConfig,
  keys: Keys,
  peers: LanPeer[],
  gen: number,
  signal: AbortSignal
): Promise<{ pulled: number; pushed: number }> {
  await request(config.relay, "/api/room", {
    method: "POST",
    proof: keys.proof,
    body: JSON.stringify({ room: keys.roomId }),
    signal
  });
  if (gen !== syncGeneration) return { pulled: 0, pushed: 0 };

  let pushed = 0;
  if (config.mode !== "receive") {
    for (let round = 0; round < 3; round += 1) {
      if (gen !== syncGeneration) return { pulled: 0, pushed };
      const count = await pushOnce(loadConfig(), keys, gen, signal);
      pushed += count;
      if (count === 0) break;
    }
  }

  let pulled = 0;
  let skipped = 0;
  if (config.mode !== "send") {
    const result = await pullOnce(loadConfig(), keys, gen, signal);
    pulled = result.imported;
    skipped = result.skipped;

    const inbox = await invoke<LanRecord[]>("lan_sync_take").catch(() => [] as LanRecord[]);
    if (inbox.length > 0 && gen === syncGeneration) {
      const local = await importRecords(keys, inbox);
      pulled += local.imported;
      skipped += local.skipped;
    }
  }

  if (gen !== syncGeneration) return { pulled, pushed };
  const now = Date.now();
  saveConfig({ lastSyncAt: now, lastError: "", lastPulled: pulled, lastPushed: pushed });
  setStatus({
    busy: false,
    lastSyncAt: now,
    lastPulled: pulled,
    lastPushed: pushed,
    lastError: "",
    lanPeers: peers.length,
    lanPeerNames: peers.map((peer) => peer.device || "设备"),
    lanUnreachable: peers.length === 0 ? [] : status.lanUnreachable,
    skipped
  });
  return { pulled, pushed };
}

/** 跑一轮完整同步：有中继时中继与局域网并行，无中继或仅局域网时自动走局域网直连。 */
export async function syncNow(): Promise<SyncStatus> {
  const config = loadConfig();
  if (!config.enabled || !config.code) {
    return status;
  }
  if (busy) return status;

  const gen = syncGeneration;
  const controller = new AbortController();
  activeAbortController = controller;

  busy = true;
  setStatus({ busy: true });
  try {
    const keys = await deriveKeys(config.code);
    if (gen !== syncGeneration) return status;

    const useRelay = !config.lanOnly && Boolean(config.relay);
    const peers = await lanPeersOf(config, keys).catch(() => [] as LanPeer[]);
    if (gen !== syncGeneration) return status;

    if (!useRelay) {
      await lanRound(loadConfig(), keys, peers, gen);
    } else {
      try {
        const relay = await relayRound(config, keys, peers, gen, controller.signal);
        if (gen !== syncGeneration) return status;
        if (peers.length > 0) {
          try {
            await lanRound(loadConfig(), keys, peers, gen, {
              pulled: relay.pulled,
              pushed: relay.pushed,
              tolerant: true
            });
          } catch {
            if (gen === syncGeneration) {
              setStatus({
                lanPeers: peers.length,
                lanPeerNames: peers.map((peer) => peer.device || "设备")
              });
            }
          }
        }
      } catch (error) {
        if (gen !== syncGeneration) return status;
        if (peers.length === 0) throw error;
        await lanRound(loadConfig(), keys, peers, gen);
      }
    }
  } catch (error) {
    if (gen === syncGeneration) {
      const message = error instanceof Error ? error.message : String(error);
      saveConfig({ lastError: message });
      setStatus({ busy: false, lastError: message });
    }
  } finally {
    if (activeAbortController === controller) {
      activeAbortController = null;
    }
    busy = false;
    if (gen !== syncGeneration) {
      setStatus({ busy: false });
    }
  }
  return status;
}

let deviceNameResolved = false;
export async function ensureDeviceName(): Promise<string> {
  const current = loadConfig().deviceName;
  if (deviceNameResolved) return current;
  deviceNameResolved = true;
  if (current && !/^(Mac|PC|Device)$/.test(current)) return current;
  const label = await invoke<string>("device_label").catch(() => "");
  if (!label || label === current) return current;
  saveConfig({ deviceName: label });
  return label;
}

export async function enableSync(code?: string): Promise<void> {
  await ensureDeviceName();
  const current = loadConfig();
  const nextCode = code ?? current.code ?? "";
  const normalized = nextCode ? normalizeCode(nextCode) : generateCode();
  if (!normalized) {
    throw new Error("同步码格式无效");
  }

  const isNewRoom = !current.code || current.code !== normalized;
  if (isNewRoom) {
    bumpGeneration();
    invalidateProbeCache();
  }
  const floor = Date.now() - INITIAL_BACKFILL_MS;
  saveConfig({
    enabled: true,
    code: normalized,
    cursor: isNewRoom ? 0 : current.cursor,
    pushedUpTo: isNewRoom ? floor : current.pushedUpTo,
    pushedUpToId: isNewRoom ? 0 : current.pushedUpToId,
    lanPushedUpTo: isNewRoom ? floor : current.lanPushedUpTo || floor,
    lanPeerWatermarks: isNewRoom ? {} : current.lanPeerWatermarks,
    lastError: ""
  });
  startSync();
  void syncNow();
}

export function disableSync(): void {
  bumpGeneration();
  stopSync();
  saveConfig({ enabled: false, lastError: "" });
}

export function setSyncImages(enabled: boolean): SyncConfig {
  const current = loadConfig();
  const floor = Date.now() - INITIAL_BACKFILL_MS;
  const pushedUpTo = enabled ? Math.min(current.pushedUpTo, floor) : current.pushedUpTo;
  const pushedUpToId = enabled ? 0 : current.pushedUpToId;
  const lanPushedUpTo = enabled ? Math.min(current.lanPushedUpTo, floor) : current.lanPushedUpTo;
  const lanPeerWatermarks: Record<string, SyncWatermark> = {};
  if (enabled) {
    for (const [addr, wm] of Object.entries(current.lanPeerWatermarks)) {
      lanPeerWatermarks[addr] = { ts: Math.min(wm.ts, floor), id: 0 };
    }
  } else {
    Object.assign(lanPeerWatermarks, current.lanPeerWatermarks);
  }
  const next = saveConfig({
    syncImages: enabled,
    pushedUpTo,
    pushedUpToId,
    lanPushedUpTo,
    lanPeerWatermarks
  });
  if (enabled && next.enabled) {
    void syncNow();
  }
  return next;
}

export function rotateCode(): string {
  bumpGeneration();
  invalidateProbeCache();
  const code = generateCode();
  const floor = Date.now() - INITIAL_BACKFILL_MS;
  saveConfig({
    code,
    cursor: 0,
    pushedUpTo: floor,
    pushedUpToId: 0,
    lanPushedUpTo: floor,
    lanPeerWatermarks: {},
    lastError: ""
  });
  if (loadConfig().enabled) {
    startSync();
    void syncNow();
  }
  return code;
}

const POLL_INTERVAL_MS = 5000;

export function startSync(): void {
  void ensureDeviceName();
  const config = loadConfig();
  if (!config.enabled || !config.code) {
    stopSync();
    return;
  }
  // 即使构建时未配置中继地址，局域网直连仍可直接工作，与 SyncSettings.vue 逻辑保持一致
  setStatus({ running: true });
  if (timer != null) return;
  timer = window.setInterval(() => {
    void syncNow();
  }, POLL_INTERVAL_MS);
  void syncNow();
}

export function stopSync(): void {
  if (timer != null) {
    window.clearInterval(timer);
    timer = null;
  }
  void invoke("lan_sync_stop").catch(() => {});
  setStatus({
    running: false,
    busy: false,
    lanPeers: 0,
    lanPeerNames: [],
    lanUnreachable: [],
    skipped: 0
  });
}

export function setLanOnly(enabled: boolean): SyncConfig {
  const current = loadConfig();
  const floor = Date.now() - INITIAL_BACKFILL_MS;
  const patch: Partial<SyncConfig> = { lanOnly: enabled, lastError: "" };
  if (enabled && (!current.lanPushedUpTo || current.lanPushedUpTo < floor)) {
    patch.lanPushedUpTo = floor;
  }
  const next = saveConfig(patch);
  if (next.enabled) {
    // 若先前轮询未启动，切换后立刻拉起定时器并触发同步
    startSync();
    void syncNow();
  }
  return next;
}

export function setSyncMode(mode: SyncMode): SyncConfig {
  const next = saveConfig({ mode, lastError: "" });
  if (next.enabled) {
    void syncNow();
  }
  return next;
}
