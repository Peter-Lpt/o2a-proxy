<script setup lang="ts">
import { ref } from "vue";
import { call } from "../transport";
import type { LocalAgent } from "../stores/agentTimeline";

interface Limit {
  label: string;
  usedPercent: number | null;
  remaining?: number;
  unit?: string;
  resetAt: number;
  updatedAt: number;
}
const props = defineProps<{ sources: LocalAgent[]; visibility: Record<string, string> }>();
defineEmits<{ change: [kind: string, mode: string]; close: [] }>();
const quota = ref(false);
const busy = ref("");
const results = ref<Record<string, Limit[]>>({});
const errors = ref<Record<string, string>>({});
const key = (kind: string) => "o2a.agent.quota." + kind;
const enabled = ref(Object.fromEntries(props.sources.map(a => [a.kind, localStorage.getItem(key(a.kind)) === "1"])));
function toggle(kind: string) {
  enabled.value[kind] = !enabled.value[kind];
  localStorage.setItem(key(kind), enabled.value[kind] ? "1" : "0");
}
async function query(kind: string) {
  if (busy.value || !enabled.value[kind]) return;
  busy.value = kind;
  errors.value[kind] = "";
  delete results.value[kind];
  try {
    results.value[kind] = await call<Limit[]>("local_agent_quota", { kind });
    if (!results.value[kind].length) errors.value[kind] = "当前登录未返回额度";
  } catch (e) {
    errors.value[kind] = String(e);
  } finally {
    busy.value = "";
  }
}
</script>

<template>
  <header>
    <button :aria-pressed="!quota" @click="quota = false">来源显示</button>
    <button :aria-pressed="quota" @click="quota = true">官方额度</button>
    <button class="done" @click="$emit('close')">完成</button>
  </header>
  <template v-if="!quota">
    <p>自动显示有历史用量的来源。隐藏后不计入汇总，仍会在本机扫描。</p>
    <article v-for="a in sources" :key="a.kind">
      <div class="line">
        <b>{{ a.name }}</b>
        <span>{{ Object.keys(a.days).length ? '有用量' : a.detected ? '暂无用量' : '未检测到' }}</span>
        <select :aria-label="a.name + ' 显示方式'" :value="visibility[a.kind]"
          @change="$emit('change', a.kind, ($event.target as HTMLSelectElement).value)">
          <option value="auto">自动</option><option value="show">常显</option><option value="hide">隐藏</option>
        </select>
      </div>
      <p v-if="a.warning" class="warn">{{ a.warning }}</p>
      <p v-else-if="a.kind === 'doubaowork'">仅读取 VibeBar 已保存的输入量。</p>
    </article>
  </template>
  <template v-else>
    <p>开启后可手动查询。使用官方 CLI 当前登录，账号标注不会切换登录。成功缓存 2 分钟，失败缓存 30 秒。</p>
    <article v-for="a in sources.filter(s => s.official)" :key="a.kind">
      <div class="line">
        <b>{{ a.name }}</b>
        <label><input type="checkbox" :checked="enabled[a.kind]" @change="toggle(a.kind)"> 启用</label>
        <button :disabled="!enabled[a.kind] || !!busy" @click="query(a.kind)">{{ busy === a.kind ? '查询中…' : '查询' }}</button>
      </div>
      <template v-if="enabled[a.kind]">
        <p v-if="errors[a.kind]" class="warn">{{ errors[a.kind] }}</p>
        <div v-for="(limit,i) in results[a.kind]" :key="i" class="limit">
          <div class="line">
            <span>{{ limit.label }}</span>
            <b>{{ limit.usedPercent == null ? limit.remaining + ' ' + limit.unit : '已用 ' + limit.usedPercent + '%' }}</b>
          </div>
          <progress v-if="limit.usedPercent != null" :value="limit.usedPercent" max="100"/>
          <small>{{ new Date(limit.updatedAt * 1000).toLocaleTimeString() }} 更新
            <template v-if="limit.resetAt"> · {{ new Date(limit.resetAt * 1000).toLocaleString() }} 重置</template>
          </small>
        </div>
      </template>
    </article>
  </template>
</template>

<style scoped>
header,.line { display:flex; gap:10px; align-items:center; }
header { position:sticky; top:-12px; background:var(--ink-0); padding:10px 0; z-index:2; }
button,select { border-radius:7px; padding:6px 10px; color:var(--txt); background:var(--ink-2); cursor:pointer; }
button[aria-pressed=true],button:hover:enabled { color:var(--acc); background:color-mix(in srgb,var(--acc) 12%,transparent); }
button:disabled { opacity:.5; cursor:default; }
.done,.line > :nth-child(2) { margin-left:auto; }
.done { color:var(--acc); }
p { line-height:1.6; margin:6px 0 10px; overflow-wrap:anywhere; }
article { padding:9px 2px; border-top:1px solid var(--line); }
b { color:var(--txt); }
select { appearance:auto; }
input,progress { accent-color:var(--acc); }
input { appearance:auto; vertical-align:middle; }
.limit { padding-top:10px; }
progress { display:block; width:100%; height:7px; margin:5px 0; }
.warn { color:var(--warn); }
</style>
