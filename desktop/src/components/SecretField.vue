<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from "vue";
import { page, selected } from "../stores/config";
import Icon from "./Icon.vue";

defineOptions({ inheritAttrs: false });
const value = defineModel<string>();
const visible = ref(false);
let timer: ReturnType<typeof setTimeout>;
function hide() {
  clearTimeout(timer);
  visible.value = false;
}
function toggle() {
  if (visible.value) return hide();
  visible.value = true;
  timer = setTimeout(hide, 20_000);
}
function protect(event: ClipboardEvent) {
  if (!visible.value) event.preventDefault();
}
watch([page, selected], hide);
onMounted(() => {
  window.addEventListener("blur", hide);
  document.addEventListener("visibilitychange", hide);
});
onUnmounted(() => {
  hide();
  window.removeEventListener("blur", hide);
  document.removeEventListener("visibilitychange", hide);
});
</script>

<template>
  <span class="secret-field" @keydown.esc="hide">
    <input v-model="value" v-bind="$attrs" :type="visible ? 'text' : 'password'"
      autocomplete="off" spellcheck="false" autocapitalize="off" @copy="protect" @cut="protect" />
    <button type="button" class="icon-btn" :aria-pressed="visible" @click="toggle"
      :title="visible ? '隐藏凭据' : '显示凭据（20 秒后自动隐藏）'">
      <Icon :name="visible ? 'eye-off' : 'eye'" :size="14" />
    </button>
  </span>
</template>

<style scoped>
.secret-field { display:flex; align-items:center; gap:4px; }
.secret-field input { flex:1; min-width:0; }
</style>
