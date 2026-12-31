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
const search = ref("");
const revealMissing = ref(false);
const groups = computed(() => {
  const q = search.value.trim().toLowerCase();
  const rows = props.sources.filter(a => !q || (a.name + " " + a.kind).toLowerCase().includes(q))
    .map(a => ({ ...a, count: Object.keys(a.days).length }));
  return [
    { title: "本机来源", optional: false, rows: rows.filter(a => a.paused || a.detected || a.count || a.warning) },
    { title: "未检测到", optional: true, rows: rows.filter(a => !a.paused && !a.detected && !a.count && !a.warning) },
  ].filter(g => g.rows.length);
});
function clearSearch(event: KeyboardEvent) {
  if (!search.value) return;
  event.preventDefault();
  search.value = "";
}
function remaining(percent: number) {
  return Math.min(100, Math.max(0, Math.round((100 - percent) * 10) / 10));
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
  if (!enabled.value[kind]) {
    delete results.value[kind];
    delete errors.value[kind];
  }
}
async function query(kind: string) {
  const source = official.value.find(a => a.kind === kind);
  if (busy.value || !enabled.value[kind] || !source || source.paused) return;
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
      <button class="done" @click="$emit('close')" aria-label="返回用量"><Icon name="chevron-down" :size="14"/>返回</button>
      <div class="preference-tabs" role="group" aria-label="来源与额度">
        <button :aria-pressed="!quota" @click="switchPane(false)">本机来源</button>
        <button :aria-pressed="quota" @click="switchPane(true)">官方额度</button>
      </div>
    </div>
    <div v-if="!quota" class="pane">
      <div v-if="sources.length > 6" class="source-search">
        <Icon name="search" :size="14"/>
        <input type="search" placeholder="搜索来源" aria-label="搜索来源" v-model="search" @keydown.esc="clearSearch" />
      </div>
      <p class="explain">「自动」显示有记录或已检测到的来源。「隐藏」只移出统计，仍会扫描。要停止读取，请点「停止采集」。</p>
      <p v-if="!groups.length" class="no-match">没有匹配的来源。<button @click="search = ''">清空搜索</button></p>
      <section v-for="group in groups" :key="group.title">
        <button v-if="group.optional" class="missing-toggle" :aria-expanded="!!search || revealMissing"
          :disabled="!!search" @click="revealMissing = !revealMissing">
          {{ group.title }} <span>{{ group.rows.length }}</span><Icon name="chevron-down" :size="13"/>
        </button>
        <h3 v-else>本机来源 <span>{{ group.rows.length }}</span></h3>
        <div v-if="!group.optional || revealMissing || search" class="source-list">
        <article v-for="a in group.rows" :key="a.kind" :class="{paused:a.paused}">
          <div class="line">
            <AgentMark :kind="a.kind" :name="a.name" />
            <div class="identity">
              <b>{{ a.name }}</b>
              <small v-if="a.paused" class="warn">已停止 · {{ a.count ? a.count + ' 天记录' : '无索引' }}</small>
              <small v-else-if="a.stale" class="warn">读取失败 · {{ a.count ? '保留旧记录' : '暂无可信用量' }}</small>
              <small v-else-if="a.count" class="active">{{ a.count }} 天有记录</small>
              <small v-else-if="a.detected">暂无用量</small>
              <small v-else>未检测到</small>
            </div>
            <div class="seg" role="group" :aria-label="a.name + ' 显示方式'">
              <button v-for="[id, label] in modes" :key="id" :aria-pressed="visibility[a.kind] === id"
                :title="id === 'auto' ? '根据本机记录显示' : id === 'hide' ? '从统计中移除，继续采集' : '即使没有用量也显示'"
                :class="{ on: visibility[a.kind] === id }" @click="$emit('change', a.kind, id)">{{ label }}</button>
            </div>
          </div>
          <p v-if="a.warning" class="warn">{{ a.warning }}</p>
          <small v-else-if="a.kind === 'doubaowork'">仅读取 VibeBar 已保存的输入量</small>
          <div class="collect">
            <small>{{ a.paused ? '保留原始会话' : visibility[a.kind] === 'hide' ? '已隐藏 · 仍在采集' : '采集已开启' }}</small>
            <button v-if="a.paused" :disabled="disabled" class="clear" @click="requestClear(a)">清除索引</button>
            <button :disabled="disabled" @click="emit('collect', a.kind, a.paused ? 'resume' : 'pause')">{{ a.paused ? "恢复采集" : "停止采集" }}</button>
          </div>
        </article>
        </div>
      </section>
    </div>
    <div v-else class="pane quota-pane">
      <p class="explain">使用本机 CLI 当前登录的账号。开关只启用查询按钮，点击「查询」才会联网。</p>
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
            :disabled="a.paused || busy === a.kind" :checked="enabled[a.kind]" @change="toggle(a.kind)">
        </div>
        <div v-if="enabled[a.kind] && !a.paused" aria-live="polite">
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
.toolbar,.line,.done,.query,h3,.missing-toggle,.source-search { display:flex; align-items:center; gap:9px; }
.toolbar { position:sticky; top:-12px; z-index:2; justify-content:space-between; background:var(--ink-0); padding:8px 0; margin-top:-12px; }
.preference-tabs { display:flex; padding:3px; border-radius:9px; background:var(--ink-3); }
.preference-tabs button { padding:5px 14px; border-radius:6px; color:var(--txt-2); }
.preference-tabs [aria-pressed=true] { background:var(--ink-1); color:var(--acc); box-shadow:var(--sh-soft); font-weight:600; }
.done,.query,.no-match button { color:var(--acc); gap:4px; padding:6px 9px; border-radius:7px; font-weight:600; }
.done { padding-left:1px; font-size:12px; }
.done svg { transform:rotate(90deg); }
.done:hover,.query,.no-match button { background:var(--acc-2); }
.query:enabled:hover { box-shadow:inset 0 0 0 1px var(--acc); }
.query:disabled { opacity:.7; }
p,small { font-size:11px; line-height:1.6; color:var(--txt-3); overflow-wrap:anywhere; }
p { margin:6px 0 14px; }
.explain { padding:8px 10px; border-radius:8px; background:var(--acc-2); color:var(--txt-2); }
.source-search { padding:0 10px; height:32px; border:1px solid var(--line-2); background:var(--ink-1); border-radius:8px; margin-bottom:9px; }
.source-search:focus-within { border-color:var(--acc); }
.source-search input { padding:5px 0; outline:none; min-width:0; flex:1; font:inherit; color:var(--txt); background:none; border:0; }
h3,.missing-toggle { color:var(--txt-2); font-size:12px; font-weight:600; gap:6px; margin:12px 0 7px; }
h3 span,.missing-toggle span { color:var(--txt-2); background:var(--ink-3); font-size:var(--fs-fine); padding:1px 6px; border-radius:9px; }
.missing-toggle { padding:6px 0; width:100%; }
.missing-toggle svg { margin-left:auto; }
.missing-toggle[aria-expanded=true] svg { transform:rotate(180deg); }
.source-list { background:var(--ink-1); border:1px solid var(--line); border-radius:12px; padding:0 11px; }
article { padding:11px 0 8px; }
article + article { border-top:1px solid var(--line); }
.collect { display:flex; align-items:center; gap:5px; margin:3px 0 0 39px; }
.collect small { flex:1; min-width:0; font-size:10.5px; }
.collect button { padding:4px 7px; font-size:11px; font-weight:550; color:var(--txt-2); border-radius:6px; background:var(--ink-0); }
.paused .collect button:last-child { color:var(--acc); background:var(--acc-2); }
.collect button:hover { box-shadow:inset 0 0 0 1px var(--line-2); }
.collect .clear { color:var(--err); background:none; }
.identity { flex:1; min-width:0; overflow-wrap:anywhere; }
b { display:block; font-size:13px; color:var(--txt); }
small.active::before { content:""; display:inline-block; width:5px; height:5px; border-radius:50%; background:var(--ok); margin:0 5px 2px 0; }
.seg { flex:none; background:var(--ink-0); }
.seg button { padding:5px 9px; font-size:11px; }
.seg button.on { color:var(--acc); background:var(--acc-2); box-shadow:none; }
article > small { margin-left:39px; }
@media (min-width:670px) {
  .source-list,.quota-pane { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); column-gap:18px; }
  .quota-pane { align-items:start; }
  .quota-pane p { grid-column:1/-1; }
  article:nth-child(2) { border-top:0; }
}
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
  .seg button { padding:5px; }
  .source-list { padding:0 8px; }
  .collect { margin-left:0; }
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
