<script lang="ts">
export const colors: Record<string, string> = {
  antigravity: "#6296ed", zcode: "#a580e9", workbuddy: "#19b5bc", doubaowork: "#628be9",
  omp: "#eb846b", opencode: "#87a5bc", openclaw: "#e56778", kimi: "#8293ec", qwen: "#9e83ed", gemini: "#458ee4",
  codex: "#27bba4", claude: "#ee885a", dsh: "#608eff", pi: "#ae86f7", hermes: "#d6aa44",
};
</script>

<script setup lang="ts">
defineProps<{ kind: string; name: string }>();
</script>

<template>
  <svg class="mark" aria-hidden="true" :style="{ '--agent': colors[kind] }" viewBox="0 0 32 32" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
    <path v-if="kind === 'codex'" d="M8 10L14 16L8 22M16 22H24"/>
    <g v-else-if="kind === 'claude'"><path v-for="i in 12" :key="i" :transform="'rotate('+i*30+' 16 16)'" d="M16 12L15 6"/></g>
    <path v-else-if="kind === 'pi'" d="M7 12Q8 9 12 10H25M13 10L11 23M20 10V20Q20 25 24 21"/>
    <path v-else-if="kind === 'hermes'" d="M6 9L12 23L16 14L20 23L26 9M9 16H23"/>
    <text v-else-if="kind !== 'dsh'" x="16" y="21" text-anchor="middle" fill="currentColor" stroke="none" font-size="15" font-weight="600">{{ name[0] }}</text>
    <path v-else d="M6 14Q14 8 18 15T26 12M6 19Q14 13 18 20T26 17"/>
  </svg>
</template>

<style scoped>
.mark { flex:none; width:var(--mark-size,32px); height:var(--mark-size,32px); border-radius:10px; color:var(--agent); background:color-mix(in srgb,var(--agent) 13%,transparent); transition:transform .2s; }
[data-theme="light"] .mark { color:color-mix(in srgb,var(--agent) 60%,#172034); }
</style>
