<template>
  <nav ref="nav" class="section-nav" aria-label="配置分组">
    <button v-for="(label,i) in labels" :key="label" type="button"
      :aria-current="active === i ? 'location' : undefined" @click="jump(i)">{{ label }}</button>
  </nav>
</template>

<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from "vue";

const props = defineProps<{ labels: string[] }>();
const nav = ref<HTMLElement>();
const active = ref(0);
let main: HTMLElement | null = null;
let destination: number | null = null;
const sections = () => Array.from(nav.value?.parentElement?.querySelectorAll<HTMLElement>("section.sec") || []);
function update() {
  if (!nav.value?.offsetHeight || !main) return;
  // Keep the chosen section highlighted through intermediate smooth-scroll frames.
  if (destination !== null) {
    if (Math.abs(main.scrollTop - destination) < 2) destination = null;
    return;
  }
  const edge = nav.value.getBoundingClientRect().bottom + 18;
  const blocks = sections();
  if (main.scrollTop > 0 && main.scrollHeight - main.clientHeight - main.scrollTop < 2) {
    active.value = blocks.length - 1;
    return;
  }
  active.value = Math.max(0, blocks.filter(el => el.getBoundingClientRect().top <= edge).length - 1);
}
function jump(i: number) {
  const target = sections()[i];
  if (!target || !main || !nav.value) return;
  active.value = i;
  const top = i === 0 ? -main.scrollTop :
    target.getBoundingClientRect().top - main.getBoundingClientRect().top - nav.value.offsetHeight;
  destination = Math.max(0, Math.min(main.scrollTop + top, main.scrollHeight - main.clientHeight));
  if (Math.abs(main.scrollTop - destination) < 2) destination = null;
  main.scrollBy({top, behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "instant" : "smooth"});
  target.focus({ preventScroll:true });
}
function release() { destination = null; }
watch(() => props.labels.join(), () => {
  release();
  active.value = 0;
}, {flush:"post"});
onMounted(() => {
  main = nav.value?.closest("main") || null;
  for (const event of ["wheel", "pointerdown", "keydown"]) main?.addEventListener(event, release, {passive:true});
  main?.addEventListener("scroll", update, {passive:true});
  update();
});
onUnmounted(() => {
  main?.removeEventListener("scroll", update);
  for (const event of ["wheel", "pointerdown", "keydown"]) main?.removeEventListener(event, release);
});
</script>

<style scoped>
.section-nav {
  display:flex; position:sticky; top:-12px; z-index:4; gap:2px;
  padding:8px 0; margin:-6px 0 8px; background:var(--ink-0);
  border-bottom:1px solid var(--line);
}
button {
  flex:1; padding:6px 1px; border-radius:7px; color:var(--txt-2);
  font-size:var(--fs-label); transition:color .18s, background .18s;
}
button:hover { background:var(--hover-strong); color:var(--txt); }
button[aria-current] { color:var(--acc); font-weight:650; background:var(--acc-2); }
</style>
