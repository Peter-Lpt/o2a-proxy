import { diagnosticText, isEndpointValid, maskedEndpoint, redactLog } from "./diagnostics.ts";

function check(ok: boolean, label: string) {
  if (!ok) throw new Error(label);
  console.log(" ✔ " + label);
}

const sample = {
  version: "0.5.0", platform: "MacIntel", configReady: true, saveFailed: false,
  statusReady: true, statsFailed: false, hasProxyFailure: false,
  accounts: 2, services: 3, running: 1,
  apiKey: "sk-fixture-secret", config: "/Users/fixture/config.json", logs: "sensitive",
  endpoint: "https://private.invalid", error: new Error("fixture-account"),
};
const plain = diagnosticText(sample);
check(plain.includes("0.5.0") && plain.includes("macOS") && plain.includes("1 / 3") &&
  !/fixture|sensitive|https:|Users|config\.json/.test(plain), "诊断仅包含非识别性计数、版本和状态");
const failed = diagnosticText({
  ...sample, version: sample.apiKey, platform: "Windows/" + sample.config,
  configReady: false, statusReady: false, saveFailed: true, statsFailed: true,
  hasProxyFailure: true,
});
check(failed.includes("Windows") && failed.includes("未就绪") && failed.includes("失败") &&
  !/fixture|Users|1 \/ 3|sk-|账号数量 +2/.test(failed), "失败时不暴露版本、平台原文或过期计数");
check(diagnosticText({ ...sample, accounts: -5, running: NaN }).includes("未知"),
  "非法计数不能伪装为有效数据");
check(["https://api.example.org/v1", "http://127.0.0.1:8080", "http://[::1]:1234/path"]
  .every(isEndpointValid), "允许 HTTPS 及本地 IPv4 / IPv6 端点");
check(["", "https:/bad", "//example.org", "ftp://example.org", "https://host:0", "https://user:pw@example.org",
  "http://localhost:65536/v1", "https://host/path with space", "http://host\\path"]
  .every(url => !isEndpointValid(url)), "拒绝无效协议、地址、端口及空格");
const endpoint = "https://test-user:test-private@example.org/v1?token=test-query#test-fragment";
check(!/test-/.test(maskedEndpoint(endpoint)) && maskedEndpoint(endpoint).includes("example.org/v1"),
  "端点摘要隐藏账号、密码、查询和片段");
const sanitized = redactLog([
  "Authorization: Bearer test-bearer", '{"api_key":"test-key"}', "Cookie: test-cookie",
  "proxy " + endpoint, "sk-test-value", "normal line",
].join("\n"));
check(!/test-|sk-/.test(sanitized) && sanitized.endsWith("normal line"),
  "历史日志展示与复制隐藏凭据并保留普通行");
const privatePaths = [
  "https://example.org/v1/messages/private-path",
  "https://example.org/private-path/v1",
  "https://example.org/v1%2Fprivate-path",
  "https://example.org/opaque-key?private-query",
];
check(privatePaths.every(url => maskedEndpoint(url).startsWith("https://example.org/…")) &&
  !/private-|opaque-key/.test(redactLog(privatePaths.join("\n"))),
  "仅保留完整的标准端点，账号摘要和日志均隐藏未知路径");
check(["/v1/chat/completions", "/v1/messages", "/v1/audio/speech"].every(path =>
  maskedEndpoint("https://example.org" + path) === "https://example.org" + path) &&
  maskedEndpoint("malformed/private-path") === "已隐藏",
  "常用标准端点仍可识别，非法地址不回显原文");
