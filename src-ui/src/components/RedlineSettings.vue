<script setup lang="ts">
import { computed, onMounted, reactive, ref } from "vue";
import { getRedlineSettings, listRedlineCandidates, saveRedlineSettings, testRedline } from "../services/tauri";
import type { RedlineCandidate, RedlineSettings } from "../types";
const form = reactive<RedlineSettings>({ enabled:false, port:6736, selectedAccountIds:[] });
const candidates = ref<RedlineCandidate[]>([]); const saved = ref<RedlineSettings | null>(null); const message=ref(""); const busy=ref(false); const loaded=ref(false);
const dirty=computed(()=>!saved.value || form.enabled!==saved.value.enabled || form.port!==saved.value.port || form.selectedAccountIds.join(",")!==saved.value.selectedAccountIds.join(","));
const card=(id:string)=>candidates.value.find(x=>x.id===id)?.cardId || "";
async function load(){try{const [settings,rows]=await Promise.all([getRedlineSettings(),listRedlineCandidates()]);Object.assign(form,settings);saved.value={...settings,selectedAccountIds:[...settings.selectedAccountIds]};candidates.value=rows;loaded.value=true;}catch(e){message.value=String(e)}}
async function save(){busy.value=true;message.value="";try{const result=await saveRedlineSettings({...form,selectedAccountIds:[...form.selectedAccountIds]});Object.assign(form,result);saved.value={...result,selectedAccountIds:[...result.selectedAccountIds]};message.value=result.enabled?"已启用本机 Redline 额度服务。":"已停用本机 Redline 额度服务。";}catch(e){message.value=String(e)}finally{busy.value=false}}
async function test(){busy.value=true;message.value="";try{await testRedline();message.value="接口返回成功。请在 Redline 中执行 account discover codex。"}catch(e){message.value=String(e)}finally{busy.value=false}}
onMounted(load);
</script>
<template>
  <div class="setting-block redline-settings">
    <div class="setting-block-title">Redline 本机额度服务</div>
    <p class="setting-hint">将 TokenBall 已采集的 Codex 额度以 OpenUsage 兼容格式提供给同机 Redline，不会额外请求 CPA。</p>
    <label class="check-row"><input v-model="form.enabled" type="checkbox" :disabled="busy || !loaded" /><span><b>启用 Redline 服务</b><small>仅监听 127.0.0.1，默认端口 6736</small></span></label>
    <label class="phonebox-address"><span>监听端口</span><input v-model.number="form.port" type="number" min="1" max="65535" :disabled="busy || !loaded" /></label>
    <div class="redline-candidates"><span class="field-label">共享账号</span><label v-for="candidate in candidates" :key="candidate.id" class="check-row"><input v-model="form.selectedAccountIds" type="checkbox" :value="candidate.id" :disabled="busy || !loaded" /><span><b>{{ candidate.displayName || '未命名账号' }}</b><small>{{ candidate.planName }} · {{ card(candidate.id) }}</small></span></label><p v-if="!candidates.length" class="setting-hint">暂无已采集账号，请先刷新 CLIProxyAPI 额度。</p></div>
    <div class="phonebox-actions"><button type="button" :disabled="busy || !loaded || !dirty" @click="save">{{ busy ? '处理中…' : '保存 Redline 设置' }}</button><button type="button" :disabled="busy || !loaded || dirty || !form.enabled" @click="test">测试接口</button></div>
    <p v-if="message" class="setting-hint" role="status">{{ message }}</p>
    <p class="setting-hint">Redline 0.1.14 可以读取具名卡片，但对非默认 Codex 登录可能显示 login_unknown 并暂停自动派单。额度展示和派单身份绑定需要分别核对。</p>
  </div>
</template>
<style scoped>.redline-candidates{display:grid;gap:8px;margin-top:16px}.field-label{font-size:13px}.redline-settings small{display:block;opacity:.65;margin-top:3px}.redline-settings .phonebox-address{display:grid;gap:8px;margin:16px 0 8px}</style>
