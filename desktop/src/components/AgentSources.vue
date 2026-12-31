<script setup lang="ts">
import { computed, ref } from "vue";
import AgentMark from "./AgentMark.vue";
import Icon from "./Icon.vue";
import { call } from "../transport";
import { askConfirm } from "../stores/ui";
import type { LocalAgent } from "../stores/agentTimeline";

interface Limit {
  label: string;
  usedPercent: number | null;
  remaining?: number;
  unit?: string;
  resetAt: number;
  updatedAt: number;
}
const props = defineProps<{ sources: LocalAgent[]; disabled: boolean; visibility: Record<string, string> }>();
const emit = defineEmits<{ collect: [kind: string, action: "pause" | "resume" | "clear"]; change: [kind: string, mode: string]; close: [] }>();
function requestClear(source: LocalAgent) {
  askConfirm("清除 " + source.name + " 的本地索引？",
    "将移除此来源在本应用中的历史用量。原始会话与代理统计不受影响。恢复采集后仅能重建仍存在的会话。",
    () => emit("collect", source.kind, "clear"), "清除索引");
}
const toolbar = ref<HTMLElement>();
const quota = ref(false);
function switchPane(showQuota: boolean) {
  quota.value = showQuota;
  toolbar.value?.closest("main")?.scrollTo({ top: 0 });
}
const modes = [["auto", "自动"], ["show", "常显"], ["hide", "隐藏"]];
const official = computed(() => props.sources.filter(a => a.official));
const groups = computed(() => {
  const rows = props.sources.map(a => ({ ...a, count: Object.keys(a.days).length }));
  return [
    { title: "本机来源", rows: rows.filter(a => a.paused || a.detected || a.count || a.warning) },
    { title: "未检测到", rows: rows.filter(a => !a.paused && !a.detected && !a.count && !a.warning) },
  ].filter(g => g.rows.length);
});
function remaining(percent: number) {
  return Math.max(0, Math.round((100 - percent) * 10) / 10);
}
function resetTime(epoch: number) {
  return new Date(epoch * 1000).toLocaleString("zh-CN", {
    month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false,
  });
}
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
  if (busy.value || !enabled.value[kind] || props.sources.find(a => a.kind === kind)?.paused) return;
  busy.value = kind;
  errors.value[kind] = "";
  try {
    const next = await call<Limit[]>("local_agent_quota", { kind });
    if (next.length) results.value[kind] = next;
    else errors.value[kind] = (results.value[kind]?.length ? "保留上次额度；" : "") + "当前登录未返回额度";
  } catch {
    errors.value[kind] = (results.value[kind]?.length ? "保留上次额度；" : "") + "查询失败，请检查 CLI 登录和网络";
  } finally {
    busy.value = "";
  }
}
</script>

<template>
  <div class="preferences">
    <div ref="toolbar" class="toolbar">
      <div class="preference-tabs">
        <button :aria-pressed="!quota" @click="switchPane(false)">来源显示</button>
        <button :aria-pressed="quota" @click="switchPane(true)">官方额度</button>
      </div>
      <button class="done" @click="$emit('close')"><Icon name="check" :size="14"/>完成</button>
    </div>
    <div v-if="!quota" class="pane">
      <p>自动显示已检测到、有历史用量或暂时读取失败的来源。隐藏后仍会扫描，用量不计入汇总。停止采集会保留历史索引，可单独清除。</p>
      <section v-for="group in groups" :key="group.title">
        <h3>{{ group.title }} <span>{{ group.rows.length }}</span></h3>
        <article v-for="a in group.rows" :key="a.kind">
          <div class="line">
            <AgentMark :kind="a.kind" :name="a.name" />
            <div class="identity">
              <b>{{ a.name }}</b>
              <small v-if="a.paused" class="warn">已停止 · {{ a.count ? a.count + ' 天记录' : '无索引' }}</small>
              <small v-else-if="a.stale" class="warn">读取失败 · {{ a.count ? '保留旧记录' : '暂无可信用量' }}</small>
              <small v-else-if="a.count" class="active">{{ a.count }} 天有记录</small>
              <small v-else-if="a.detected">暂无用量</small>
            </div>
            <div class="seg" role="group" :aria-label="a.name + ' 显示方式'">
              <button v-for="[id, label] in modes" :key="id" :aria-pressed="visibility[a.kind] === id"
                :class="{ on: visibility[a.kind] === id }" @click="$emit('change', a.kind, id)">{{ label }}</button>
            </div>
          </div>
          <p v-if="a.warning" class="warn">{{ a.warning }}</p>
          <small v-else-if="a.kind === 'doubaowork'">仅读取 VibeBar 已保存的输入量</small>
          <div class="collect">
            <button v-if="a.paused" :disabled="disabled" class="clear" @click="requestClear(a)">清除索引</button>
            <button :disabled="disabled" @click="emit('collect', a.kind, a.paused ? 'resume' : 'pause')">{{ a.paused ? "恢复采集" : "停止采集" }}</button>
          </div>
        </article>
      </section>
    </div>
    <div v-else class="pane">
      <p>使用官方 CLI 当前登录的账号。开启后，点击「查询」才会联网。</p>
      <section v-for="a in official" :key="a.kind" class="provider" :class="{ enabled: enabled[a.kind] }">
        <div class="line">
          <AgentMark :kind="a.kind" :name="a.name" />
          <div class="identity">
            <b>{{ a.name }}</b>
            <small v-if="a.paused">已停止采集，无法查询</small>
            <small v-else-if="enabled[a.kind] && results[a.kind]?.length">
              {{ new Date(results[a.kind][0].updatedAt * 1000).toLocaleTimeString("zh-CN", { hour12:false }) }} 更新
            </small>
            <small v-else>{{ a.kind === 'dsh' ? '账户余额' : '订阅用量' }}</small>
          </div>
          <button v-if="enabled[a.kind]" class="query" :disabled="!!busy || a.paused" @click="query(a.kind)">
            <Icon name="refresh" :size="12" :class="{ spinning: busy === a.kind }"/>
            {{ busy === a.kind ? '查询中' : results[a.kind]?.length ? '刷新' : '查询' }}
          </button>
          <input class="cbx tgl" type="checkbox" role="switch" :aria-label="'启用 ' + a.name + ' 额度查询'"
            :disabled="a.paused" :checked="enabled[a.kind]" @change="toggle(a.kind)">
        </div>
        <div v-if="enabled[a.kind]" aria-live="polite">
          <p v-if="errors[a.kind]" class="warn">{{ errors[a.kind] }}</p>
          <div v-for="(limit,i) in results[a.kind]" :key="i" class="limit">
            <div class="line">
              <span>{{ limit.label }}</span>
              <strong v-if="limit.usedPercent == null">{{ limit.remaining }} {{ limit.unit }}</strong>
              <strong v-else :class="{ low: limit.usedPercent >= 80 }">剩余 {{ remaining(limit.usedPercent) }}%</strong>
            </div>
            <div v-if="limit.usedPercent != null" class="track" :class="{ low: limit.usedPercent >= 80 }">
              <i :style="{ width: remaining(limit.usedPercent) + '%' }"></i>
            </div>
            <small v-if="limit.resetAt">{{ resetTime(limit.resetAt) }} 重置</small>
          </div>
        </div>
      </section>
      <p class="note">账号标注不会切换 CLI 登录。查询成功后缓存 2 分钟，失败后缓存 30 秒。</p>
    </div>
  </div>
</template>

<style scoped>
.preferences { --mark-size:30px; font-size:var(--fs-body); }
.toolbar,.line,.done,.query,h3 { display:flex; align-items:center; gap:10px; }
.toolbar { position:sticky; top:-12px; z-index:2; justify-content:space-between; background:var(--ink-0); padding:12px 0 6px; margin-top:-12px; }
.preference-tabs { display:flex; padding:3px; border-radius:10px; background:var(--ink-2); }
.preference-tabs button { padding:6px 15px; border-radius:7px; transition:background .18s,color .18s; }
.preference-tabs [aria-pressed=true] { background:var(--ink-0); color:var(--txt); box-shadow:var(--sh-soft); font-weight:600; }
.done,.query { color:var(--acc); gap:4px; padding:6px 9px; border-radius:7px; font-weight:600; }
.done:hover,.query { background:var(--acc-2); }
.query:enabled:hover { box-shadow:inset 0 0 0 1px var(--acc); }
.query:disabled { opacity:.7; }
p,small { font-size:var(--fs-label); line-height:1.5; color:var(--txt-3); overflow-wrap:anywhere; }
p { margin:6px 0 14px; }
h3 { color:var(--txt-2); font-size:var(--fs-body); gap:6px; margin:16px 0 5px; }
h3 span { color:var(--txt-2); background:var(--ink-2); font-size:var(--fs-fine); padding:1px 6px; border-radius:9px; }
h3::after { content:""; height:1px; flex:1; background:var(--line); margin-left:4px; }
article { padding:8px 0 4px; }
.collect { display:flex; justify-content:flex-end; gap:8px; }
.collect button { padding:4px 6px; color:var(--txt-2); font-size:var(--fs-label); border-radius:5px; }
.collect button:hover { background:var(--ink-2); }
.collect .clear { color:var(--err); }
.collect button:disabled { opacity:.55; }
article + article { border-top:1px solid var(--line); }
.identity { flex:1; min-width:0; }
b { display:block; font-size:var(--fs-title); color:var(--txt); }
small.active::before { content:""; display:inline-block; width:5px; height:5px; border-radius:50%; background:var(--ok); margin:0 5px 2px 0; }
.seg { background:var(--ink-1); }
.seg button { padding:4px 9px; }
.seg button.on { background:var(--acc-2); color:var(--acc); box-shadow:none; }
article > small { margin-left:40px; }
.provider { margin:9px 0; padding:12px; background:var(--ink-1); border-radius:12px; border:1px solid var(--line); transition:border-color .2s; }
.provider.enabled { border-color:color-mix(in srgb,var(--acc) 32%,transparent); }
.limit { padding-top:10px; margin-top:10px; border-top:1px solid var(--line); }
.limit span { overflow-wrap:anywhere; }
strong { margin-left:auto; color:var(--txt); white-space:nowrap; font-size:var(--fs-title); }
.track { height:6px; background:var(--line); border-radius:6px; margin:7px 0 3px; overflow:hidden; color:var(--ok); }
.track i { display:block; background:currentColor; height:100%; border-radius:inherit; transform-origin:left; }
.low,.warn { color:var(--warn); }
.warn { margin:6px 0 0; }
.note { margin-top:14px; }
@media (max-width:380px) {
  .line { gap:6px; }
  .seg button { padding:4px 6px; }
  .provider { padding:9px; }
}
@media (prefers-reduced-motion:no-preference) {
  .pane,.limit { animation:enter .2s ease-out; }
  .track i { animation:fill .35s var(--ease-sw); }
  .spinning { animation:spin 1s linear infinite; }
}
@keyframes enter { from { opacity:0; transform:translateY(4px); } }
@keyframes fill { from { transform:scaleX(0); } }
@keyframes spin { to { transform:rotate(360deg); } }
</style>
