<script lang="ts">
export const colors: Record<string, string> = {
  antigravity: "#6296ed", zcode: "#a580e9", workbuddy: "#19b5bc", doubaowork: "#628be9",
  omp: "#eb846b", opencode: "#87a5bc", openclaw: "#e56778", kimi: "#8293ec", qwen: "#9e83ed", gemini: "#458ee4",
  codex: "#27bba4", claude: "#ee885a", dsh: "#608eff", pi: "#ae86f7", hermes: "#d6aa44",
};
export function agentColor(kind: string): string {
  if (colors[kind]) return colors[kind];
  let hash = 0;
  for (const c of kind) hash = ((hash * 31) + c.charCodeAt(0)) >>> 0;
  return `hsl(${hash % 360} 57% 56%)`;
}
</script>

<script setup lang="ts">
defineProps<{ kind: string; name: string }>();
// Locally drawn visual identifiers, not official logo assets.
const glyphs: Record<string, string> = {
  codex: "M7 9.5H25V22.5H7ZM10 13L13 16L10 19M16 19H21M18 6L21 8M23 5V8",
  claude: "M16 5V27M5 16H27M8.2 8.2L23.8 23.8M8.2 23.8L23.8 8.2M11.8 5.8L20.2 26.2M5.8 20.2L26.2 11.8",
  dsh: "M5 13Q10 7 16 13T27 12M5 18Q10 12 16 18T27 17M7 23Q11 20 16 23",
  pi: "M6 11Q8 8 12 9H26M12 9L10 24M21 9V20Q21 25 25 22",
  hermes: "M8 11L12 24L16 15L20 24L24 11M12 17L5 12L8 7M20 17L27 12L24 7",
  antigravity: "M5 24L16 6L27 24M9 19H23M16 6V13",
  zcode: "M8 8H24L8 24H24M6 13L4 16L6 19",
  workbuddy: "M10 10H22L26 15V25H6V15ZM12 10V7H20V10M13 17H19",
  doubaowork: "M7 20V12Q7 7 12 7H20Q25 7 25 12V20Q25 25 20 25H12ZM11 15H13M19 15H21M13 20Q16 22 19 20",
  omp: "M6 16Q6 8 13 8Q16 8 16 16Q16 24 23 24Q26 24 26 16Q26 8 20 8M12 24H7",
  opencode: "M11 8H7V24H11M21 8H25V24H21M18 10L14 22",
  openclaw: "M16 24L10 18Q4 15 7 8L12 13L16 8L20 13L25 8Q28 15 22 18ZM16 24V27",
  kimi: "M9 6V26M23 7L10 17M14 14L24 26",
  qwen: "M16 6L25 11V21L16 26L7 21V11ZM16 11L20 14V18L16 21L12 18V14ZM20 20L24 24",
  gemini: "M16 4Q16 13 28 16Q16 19 16 28Q16 19 4 16Q16 13 16 4Z",
};
</script>

<template>
  <svg class="mark" aria-hidden="true" :style="{ '--agent': agentColor(kind) }" viewBox="0 0 32 32" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
    <path v-if="glyphs[kind]" :d="glyphs[kind]" />
    <g v-else>
      <path d="M9 8H23L27 16L23 24H9L5 16Z" opacity=".45"/>
      <text x="16" y="20.4" text-anchor="middle" fill="currentColor" stroke="none" font-size="12" font-weight="650">{{ Array.from(name.trim())[0]?.toUpperCase() || '?' }}</text>
    </g>
  </svg>
</template>

<style scoped>
.mark { flex:none; width:var(--mark-size,32px); height:var(--mark-size,32px); border-radius:9px; color:var(--agent); background:color-mix(in srgb,var(--agent) 13%,transparent); box-shadow:inset 0 0 0 1px color-mix(in srgb,var(--agent) 13%,transparent); }
[data-theme="light"] .mark { color:color-mix(in srgb,var(--agent) 62%,#172034); }
</style>
