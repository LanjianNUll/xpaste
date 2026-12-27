import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, "..");

/**
 * 在 Node 环境下将项目内的 TypeScript 模块编译并动态加载（隔离外部 Tauri 依赖），
 * 直接验证真实的源码逻辑而不是复制一份测试替身。
 */
async function loadTsModule(relPath, stubs = {}) {
  const fullPath = path.join(rootDir, relPath);
  let source = fs.readFileSync(fullPath, "utf8");

  // 替换 import.meta.env
  source = source.replace(/import\.meta\.env\.VITE_XPASTE_RELAY/g, JSON.stringify(""));

  // 将静态 import 替换为内联桩代码
  source = source.replace(
    /import\s+type\s+[\s\S]*?from\s+["'][^"']+["'];?/g,
    ""
  );
  source = source.replace(
    /import\s+\{([^}]+)\}\s+from\s+["']([^"']+)["'];?/g,
    (_m, names, spec) => {
      if (stubs[spec]) {
        const destructure = names
          .split(",")
          .map((n) => n.trim())
          .filter((n) => n && !n.startsWith("type "))
          .join(", ");
        if (!destructure) return "";
        return `const { ${destructure} } = globalThis.__XPASTE_STUBS[${JSON.stringify(spec)}];`;
      }
      return "";
    }
  );

  const transpiled = ts.transpileModule(source, {
    compilerOptions: {
      target: ts.ScriptTarget.ES2022,
      module: ts.ModuleKind.ESNext
    }
  });

  globalThis.__XPASTE_STUBS = { ...(globalThis.__XPASTE_STUBS || {}), ...stubs };
  const dataUrl = `data:text/javascript;base64,${Buffer.from(transpiled.outputText, "utf8").toString("base64")}`;
  return import(dataUrl);
}

// ── 1. clipboardFormat.ts 测试 ─────────────────────────────────

const clipboardFormat = await loadTsModule("src/utils/clipboardFormat.ts", {
  "@/services/api": { getClipboardImage: async () => "data:image/png;base64,AAAA" },
  "@/services/imageViewer": { openImageViewer: () => {} }
});

test("splitHighlightSegments: 安全分段且不注入 HTML 标签", () => {
  const segs = clipboardFormat.splitHighlightSegments("<script>alert(1)</script> hello", "script");
  assert.equal(segs.length, 5);
  assert.deepEqual(
    segs.map((s) => [s.text, s.match]),
    [
      ["<", false],
      ["script", true],
      [">alert(1)</", false],
      ["script", true],
      ["> hello", false]
    ]
  );

  // 正则元字符不会抛异常
  const regexSegs = clipboardFormat.splitHighlightSegments("a+b*(c)? [test]", "a+b*(c)?");
  assert.equal(regexSegs.filter((s) => s.match).length, 1);
  assert.equal(regexSegs[0].text, "a+b*(c)?");
});

test("normalizeSafeHttpUrl: 仅允许 http/https，拦截 javascript/file/data 协议", () => {
  assert.equal(clipboardFormat.normalizeSafeHttpUrl("https://github.com/LanjianNUll/xpaste"), "https://github.com/LanjianNUll/xpaste");
  assert.equal(clipboardFormat.normalizeSafeHttpUrl("www.example.com/path?a=1"), "https://www.example.com/path?a=1");
  assert.equal(clipboardFormat.normalizeSafeHttpUrl("http://localhost:8080/test"), "http://localhost:8080/test");
  assert.equal(clipboardFormat.normalizeSafeHttpUrl("javascript:alert(1)"), null);
  assert.equal(clipboardFormat.normalizeSafeHttpUrl("file:///C:/Windows/System32/calc.exe"), null);
  assert.equal(clipboardFormat.normalizeSafeHttpUrl("data:text/html,<script>alert(1)</script>"), null);
  assert.equal(clipboardFormat.normalizeSafeHttpUrl("not a url"), null);
});

test("safeCssColor: 严格校验合法 CSS 颜色并拒绝样式注入", () => {
  assert.equal(clipboardFormat.safeCssColor("#ff5500"), "#ff5500");
  assert.equal(clipboardFormat.safeCssColor("#abc"), "#abc");
  assert.equal(clipboardFormat.safeCssColor("rgb(12, 34, 56)"), "rgb(12, 34, 56)");
  assert.equal(clipboardFormat.safeCssColor("rgba(12, 34, 56, 0.5)"), "rgba(12, 34, 56, 0.5)");
  assert.equal(clipboardFormat.safeCssColor("hsl(210, 50%, 40%)"), "hsl(210, 50%, 40%)");
  assert.equal(clipboardFormat.safeCssColor("red; background-image: url(evil)"), null);
  assert.equal(clipboardFormat.safeCssColor("expression(alert(1))"), null);
  assert.equal(clipboardFormat.safeCssColor(null), null);
});

test("DST 安全日期区间计算: today/yesterday/beforeYesterday/custom 均为完整本地日界", () => {
  const { startTs, endTs } = clipboardFormat.dayRangeOf(2026, 2, 8);
  assert.equal(new Date(startTs).getHours(), 0);
  assert.equal(new Date(startTs).getMinutes(), 0);
  assert.equal(new Date(endTs).getHours(), 23);
  assert.equal(new Date(endTs).getMinutes(), 59);
  assert.equal(new Date(endTs).getSeconds(), 59);
  assert.equal(new Date(endTs).getMilliseconds(), 999);
  assert.ok(endTs > startTs);

  const custom = clipboardFormat.getFilterDateRange("customRange", [
    new Date(2026, 2, 1),
    new Date(2026, 2, 2)
  ]);
  assert.ok(custom !== null);
  assert.ok(custom.endTs > custom.startTs);
  assert.equal(clipboardFormat.getFilterDateRange("all", null), null);
});

test("filePreview 与 categoryLabel: 正确处理文件路径与 folder 分类", () => {
  assert.equal(clipboardFormat.categoryLabel.folder, "文件夹");
  assert.equal(clipboardFormat.categoryLabel.link, "链接");
  assert.equal(
    clipboardFormat.filePreview({
      id: 1,
      format: "file",
      category: "file",
      text: "C:\\Users\\demo\\a.txt\nC:\\Users\\demo\\b.txt",
      createdAt: 0,
      copyCount: 1,
      isFavorite: false
    }),
    "C:\\Users\\demo\\a.txt 等 2 个路径"
  );
  assert.equal(
    clipboardFormat.filePreview({
      id: 2,
      format: "file",
      category: "file",
      filePath: "/Users/demo/notes.md",
      createdAt: 0,
      copyCount: 1,
      isFavorite: false
    }),
    "/Users/demo/notes.md"
  );
});

// ── 2. sync.ts 测试 ────────────────────────────────────────────

// 提供最小 browser-like 全局对象以在 Node 中直接测试 sync.ts 纯逻辑与 WebCrypto
const memoryStorage = new Map();
globalThis.window = {
  localStorage: {
    getItem: (k) => (memoryStorage.has(k) ? memoryStorage.get(k) : null),
    setItem: (k, v) => memoryStorage.set(k, String(v)),
    removeItem: (k) => memoryStorage.delete(k)
  },
  addEventListener: () => {},
  removeEventListener: () => {},
  dispatchEvent: () => true,
  setTimeout,
  clearTimeout,
  setInterval,
  clearInterval,
  btoa: (str) => Buffer.from(str, "binary").toString("base64"),
  atob: (b64) => Buffer.from(b64, "base64").toString("binary")
};
globalThis.CustomEvent = class CustomEvent {
  constructor(type, init) {
    this.type = type;
    this.detail = init?.detail;
  }
};

const syncMod = await loadTsModule("src/services/sync.ts", {
  "@tauri-apps/api/core": { invoke: async () => [] },
  "@/services/platform": { isMacOS: false }
});

test("generateCode / normalizeCode: 生成 128-bit XP2 高熵码并兼容旧版 XP1 与 6 位数字码", () => {
  const code = syncMod.generateCode();
  assert.match(code, /^XP2-([A-Z2-7]{4}-){6}[A-Z2-7]{2}$/);
  assert.equal(syncMod.isWeakLegacyCode(code), false);
  // 大小写与空白不敏感
  assert.equal(syncMod.normalizeCode(`  ${code.toLowerCase().replace(/-/g, " ")}  `), code);

  // 旧版 6 位数字仍兼容且标为弱短码
  assert.equal(syncMod.normalizeCode("123 456"), "123456");
  assert.equal(syncMod.isWeakLegacyCode("123456"), true);
  assert.equal(syncMod.formatSyncCode("123456"), "123 456");

  // 旧版 32 字节 XP1 保留完整熵，不再被 FNV 降级为 6 位数字
  const xp1 = "XP1-" + "A".repeat(52);
  const normXp1 = syncMod.normalizeCode(xp1);
  assert.ok(normXp1 && normXp1.startsWith("XP1-"));
  assert.equal(syncMod.isWeakLegacyCode(normXp1), false);

  // 非法格式返回 null
  assert.equal(syncMod.normalizeCode("12345"), null);
  assert.equal(syncMod.normalizeCode("XP2-INVALID"), null);
});

test("buildRelayEndpoint: 保留反向代理子路径并强制 HTTPS（仅允许本机回环 HTTP）", () => {
  assert.equal(
    syncMod.buildRelayEndpoint("https://sync.example.com/xpaste/?sharecode=abc", "/api/pull?room=1&since=0"),
    "https://sync.example.com/xpaste/api/pull?room=1&since=0&sharecode=abc"
  );
  assert.equal(
    syncMod.buildRelayEndpoint("http://127.0.0.1:8787/sub", "/api/room"),
    "http://127.0.0.1:8787/sub/api/room"
  );
  assert.throws(
    () => syncMod.buildRelayEndpoint("http://relay.example.com", "/api/room"),
    /HTTPS/
  );
});

test("explainLanError: 正确区分「拒绝接收（同步码不一致）」与「端口拒绝连接」", () => {
  assert.match(syncMod.explainLanError("对端拒绝接收（房间或同步码不一致）"), /同步码可能不一致/);
  assert.match(syncMod.explainLanError("connection refused"), /端口拒绝连接/);
  assert.match(syncMod.explainLanError("timed out"), /超时/);
  assert.match(syncMod.explainLanError("No route to host"), /网段/);
});
