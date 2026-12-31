export interface DiagnosticInput {
  version: string;
  platform: string;
  configReady: boolean;
  saveFailed: boolean;
  statusReady: boolean;
  statsFailed: boolean;
  hasProxyFailure: boolean;
  accounts: number;
  services: number;
  running: number;
}

// Build the entire report from non-identifying counters and enums. Never
// serialize cfg, status, paths, user-agent strings or backend error objects.
export function diagnosticText(input: DiagnosticInput) {
  const version = /^\d+\.\d+\.\d+$/.test(input.version) ? input.version : "未知";
  const platform = /Mac/i.test(input.platform) ? "macOS" : /Win/i.test(input.platform)
    ? "Windows" : /Linux/i.test(input.platform) ? "Linux" : "其他";
  const count = (n: number) => Number.isSafeInteger(n) && n >= 0 ? n : "未知";
  return [
    `o2a-proxy v${version} · ${platform}`,
    `配置读取  ${input.configReady ? "正常" : "未就绪"}`,
    `配置保存  ${input.saveFailed ? "失败" : "暂无报错"}`,
    `账号数量  ${input.configReady ? count(input.accounts) : "未知"}`,
    `服务状态  ${input.statusReady ? count(input.running) + " / " + count(input.services) + " 运行中" : "未就绪"}`,
    `代理进程  ${input.hasProxyFailure ? "启动失败或意外退出" : "暂无报错"}`,
    `统计读取  ${input.statsFailed ? "失败" : "暂无报错"}`,
  ].join("\n");
}

export function isEndpointValid(value: string) {
  if (!/^https?:\/\/[^/\s]/i.test(value) || /[\s\\]/.test(value)) return false;
  try {
    const endpoint = new URL(value);
    return !!endpoint.hostname && !endpoint.username && !endpoint.password && endpoint.port !== "0";
  } catch {
    return false;
  }
}

// Legacy log files may predate redaction. Copy exactly what the viewer shows.
export function redactLog(text: string) {
  return text
    .replace(/\b(?:https?|socks5h?):\/\/[^\s"'<>]+/gi, url => maskedEndpoint(url))
    .replace(/((?:authorization|proxy-authorization|cookie|x-api-key|api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|password|secret)["']?\s*[:=]\s*)[^\r\n]*/gi, "$1[已隐藏]")
    .replace(/\bBearer\s+[^\s"']+/gi, "Bearer [已隐藏]")
    .replace(/\bsk-[\w-]+/g, "[已隐藏]");
}

// Reverse proxies may put credentials in the path itself. Only disclose
// complete, recognized API paths, never an arbitrary prefix or suffix.
const publicPaths = new Set([
  "", "/v1", "/v1/chat/completions", "/v1/responses", "/v1/messages", "/v1/models",
  "/v1/images/generations", "/v1/videos", "/v1/audio/speech", "/v1/audio/transcriptions",
  "/compatible-mode/v1", "/compatible-mode/v1/chat/completions",
]);
export function maskedEndpoint(value?: string) {
  if (!value) return "";
  try {
    const url = new URL(value);
    if (!url.host || !["http:", "https:", "socks5:", "socks5h:"].includes(url.protocol)) return "已隐藏";
    const path = url.pathname.replace(/\/$/, "");
    const suffix = publicPaths.has(path) ? path : "/…";
    return url.protocol + "//" + url.host + suffix + (url.search || url.hash ? "?…" : "");
  } catch {
    return "已隐藏";
  }
}
