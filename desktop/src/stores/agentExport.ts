import { call } from "../transport";
import type { LocalAgent } from "./agentTimeline";
import { usageCsv, type Range } from "./usageDetails";
export { usageDetails } from "./usageDetails";

async function saveReport(kind: "usage" | "diagnostics", content: string) {
  if ("__TAURI_INTERNALS__" in window) {
    return call<boolean>("export_report", { kind, content });
  }
  const csv = kind === "usage";
  const url = URL.createObjectURL(new Blob([content], { type: csv ? "text/csv;charset=utf-8" : "text/plain;charset=utf-8" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = csv ? "agent-usage.csv" : "o2a-diagnostics.txt";
  try { link.click(); } finally { setTimeout(() => URL.revokeObjectURL(url), 1000); }
  return true;
}

export async function exportUsageCsv(sources: readonly LocalAgent[], range: Range, filter: string) {
  return saveReport("usage", usageCsv(sources, range, filter));
}

export function exportDiagnostics(text: string) {
  return saveReport("diagnostics", text);
}
