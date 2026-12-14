<template>
  <section class="max-w-xl mx-auto py-6 space-y-4">
    <Card class="p-6 space-y-5 bg-stone-900/90 border border-stone-800">
      <div class="flex items-start justify-between gap-3 border-b border-stone-800 pb-4">
        <div class="space-y-1">
          <h1 class="text-base font-semibold text-stone-100">Agent 设备授权确认</h1>
          <p class="text-xs text-stone-400">
            请核对终端显示的授权码，并确认授予该 Agent 的项目与权限范围。
          </p>
        </div>
        <Button variant="ghost" size="sm" @click="$emit('done')">返回控制台</Button>
      </div>

      <!-- 强制手动管理员登录提示 -->
      <div
        v-if="sessionOrigin !== 'manual'"
        class="bg-amber-950/50 border border-amber-800/70 rounded-lg p-3.5 space-y-2.5 text-xs text-amber-200"
      >
        <div class="font-semibold">需要手动管理员登录</div>
        <p class="text-amber-200/90 leading-relaxed">
          当前会话来源为 <span class="font-mono">{{ sessionOrigin || '未认证' }}</span>。出于安全策略，批准或拒绝 Agent 授权请求必须使用手动输入的
          <span class="font-mono">ADMIN_TOKEN</span> 会话。
        </p>
        <Button variant="accent" size="sm" @click="$emit('requireManualLogin')">
          使用 ADMIN_TOKEN 重新登录
        </Button>
      </div>

      <!-- 授权码查询栏 -->
      <form class="flex items-end gap-2" @submit.prevent="fetchRequest">
        <label class="flex-1 space-y-1">
          <span class="text-[11px] font-mono uppercase tracking-wider text-stone-400">授权码 (User Code)</span>
          <Input
            v-model="inputCode"
            placeholder="例如 ABCD-EFGH"
            class="font-mono uppercase tracking-widest"
            maxlength="16"
          />
        </label>
        <Button type="submit" variant="secondary" size="sm" :disabled="loading || !inputCode.trim()">
          {{ loading ? '查询中…' : '查询请求' }}
        </Button>
      </form>

      <div v-if="errorMsg" class="bg-red-950/40 border border-red-900/60 text-red-200 rounded-lg px-3.5 py-2.5 text-xs">
        {{ errorMsg }}
      </div>

      <!-- 已完成状态 -->
      <div
        v-if="actionResult"
        class="rounded-lg p-4 border text-xs space-y-2"
        :class="actionResult.status === 'approved'
          ? 'bg-emerald-950/40 border-emerald-800/70 text-emerald-200'
          : 'bg-stone-900 border-stone-700 text-stone-300'"
      >
        <div class="font-semibold text-sm">
          {{ actionResult.status === 'approved' ? '已批准授权' : '已拒绝授权' }}
        </div>
        <p v-if="actionResult.status === 'approved'">
          项目 <span class="font-mono">{{ actionResult.project_slug }}</span> 的令牌已签发（有效期至 {{ formatDate(actionResult.expires_at) }}）。
          终端 Agent 将自动完成接入。
        </p>
        <p v-else>
          授权请求 <span class="font-mono">{{ actionResult.user_code }}</span> 已被拒绝，未签发任何令牌。
        </p>
      </div>

      <!-- 请求详情与授权配置 -->
      <div v-else-if="requestData" class="space-y-4">
        <div class="bg-stone-950/70 border border-stone-800 rounded-lg p-4 space-y-3">
          <div class="flex items-center justify-between">
            <span class="text-[11px] font-mono text-stone-400">终端核对码</span>
            <Badge :variant="requestData.status === 'pending' ? 'warning' : 'neutral'">
              {{ requestData.status }}
            </Badge>
          </div>
          <div class="text-2xl font-mono font-bold tracking-[0.2em] text-stone-100 text-center py-2 bg-stone-900 rounded border border-stone-800">
            {{ requestData.user_code }}
          </div>
          <div class="grid grid-cols-2 gap-2.5 text-xs pt-1">
            <div>
              <span class="text-[10px] font-mono text-stone-500 block">目标项目</span>
              <span class="font-mono text-stone-200">{{ requestData.project_slug }}</span>
              <Badge v-if="!requestData.workspace_exists" variant="warning" class="ml-1.5">工作区不存在</Badge>
            </div>
            <div>
              <span class="text-[10px] font-mono text-stone-500 block">Agent 名称</span>
              <span class="font-mono text-stone-200">{{ requestData.agent_name || 'agent' }}</span>
            </div>
            <div class="col-span-2">
              <span class="text-[10px] font-mono text-stone-500 block">
                请求来源 IP（仅供参考，可能经过代理或被伪造）
              </span>
              <span class="font-mono text-stone-300">{{ requestData.requester_ip || '未知' }}</span>
            </div>
            <div>
              <span class="text-[10px] font-mono text-stone-500 block">请求时间</span>
              <span class="font-mono text-stone-300">{{ formatDate(requestData.created_at) }}</span>
            </div>
            <div>
              <span class="text-[10px] font-mono text-stone-500 block">过期时间</span>
              <span class="font-mono text-stone-300">{{ formatDate(requestData.expires_at) }}</span>
            </div>
          </div>
        </div>

        <template v-if="requestData.status === 'pending' && sessionOrigin === 'manual'">
          <!-- 工作区自动创建选项 -->
          <label
            v-if="!requestData.workspace_exists"
            class="flex items-start gap-2.5 bg-amber-950/30 border border-amber-800/60 rounded-lg p-3 text-xs text-amber-200 cursor-pointer"
          >
            <input
              v-model="createWorkspaceIfMissing"
              type="checkbox"
              class="mt-0.5 rounded border-stone-700 bg-stone-950"
            />
            <span>
              目标工作区 <span class="font-mono font-semibold">{{ requestData.project_slug }}</span> 尚未创建。
              勾选此项将在批准时自动创建该工作区。
            </span>
          </label>

          <!-- 权限勾选 -->
          <div class="space-y-2">
            <div class="text-[11px] font-mono text-stone-400">授予权限范围 (Scopes)</div>
            <div class="space-y-1.5">
              <label
                v-for="sc in allScopes"
                :key="sc.value"
                class="flex items-start gap-2.5 bg-stone-950/60 border border-stone-800 rounded px-3 py-2 text-xs cursor-pointer hover:border-stone-700"
              >
                <input
                  v-model="selectedScopes"
                  type="checkbox"
                  :value="sc.value"
                  class="mt-0.5 rounded border-stone-700 bg-stone-950"
                />
                <div class="flex-1 min-w-0">
                  <div class="flex items-center gap-2">
                    <span class="font-mono text-stone-200">{{ sc.value }}</span>
                    <Badge v-if="sc.write" variant="warning">写权限</Badge>
                    <Badge v-if="(requestData.requested_scopes || []).includes(sc.value)" variant="outline">
                      请求中
                    </Badge>
                  </div>
                  <div class="text-[11px] text-stone-400 mt-0.5">{{ sc.desc }}</div>
                </div>
              </label>
            </div>
          </div>

          <!-- 有效期 -->
          <label class="block space-y-1">
            <span class="text-[11px] font-mono text-stone-400">令牌有效期（天，1 - 365）</span>
            <Input v-model.number="ttlDays" type="number" min="1" max="365" class="w-36 font-mono" />
          </label>

          <div class="flex items-center justify-end gap-2.5 pt-2 border-t border-stone-800">
            <Button
              variant="destructive"
              size="sm"
              :disabled="actionPending"
              @click="denyRequest"
            >
              拒绝
            </Button>
            <Button
              variant="accent"
              size="sm"
              :disabled="actionPending || selectedScopes.length === 0 || (!requestData.workspace_exists && !createWorkspaceIfMissing)"
              @click="approveRequest"
            >
              {{ actionPending ? '处理中…' : '批准授权' }}
            </Button>
          </div>
        </template>
      </div>
    </Card>
  </section>
</template>

<script setup>
import { ref, watch } from 'vue'
import Button from '@/components/ui/Button.vue'
import Badge from '@/components/ui/Badge.vue'
import Card from '@/components/ui/Card.vue'
import Input from '@/components/ui/Input.vue'

const props = defineProps({
  apiFetchJson: { type: Function, required: true },
  userCode: { type: String, default: '' },
  sessionOrigin: { type: String, default: '' },
  formatDate: { type: Function, required: true },
})

defineEmits(['done', 'requireManualLogin'])

const allScopes = [
  { value: 'read', desc: '读取工作区需求、评论与统一工作队列', write: false },
  { value: 'write', desc: '提交新需求或完整管理需求字段', write: true },
  { value: 'triage', desc: '认领需求租约、更新状态与添加审计备注', write: true },
  { value: 'issues:read', desc: '读取项目运行时 Issue 与事件列表', write: false },
  { value: 'issues:write', desc: '读取 Issue/Event 并直接认领、修复与关闭 Issue', write: true },
]

const inputCode = ref((props.userCode || '').trim().toUpperCase())
const loading = ref(false)
const errorMsg = ref('')
const requestData = ref(null)
const selectedScopes = ref([])
const ttlDays = ref(30)
const createWorkspaceIfMissing = ref(false)
const actionPending = ref(false)
const actionResult = ref(null)

async function fetchRequest() {
  const code = inputCode.value.trim().toUpperCase()
  if (!code) return
  inputCode.value = code
  loading.value = true
  errorMsg.value = ''
  actionResult.value = null
  try {
    const data = await props.apiFetchJson(`/api/v1/auth/device-requests/${encodeURIComponent(code)}`)
    requestData.value = data
    selectedScopes.value = Array.isArray(data.requested_scopes) ? [...data.requested_scopes] : []
    ttlDays.value = data.ttl_days || 30
    createWorkspaceIfMissing.value = false
  } catch (e) {
    requestData.value = null
    errorMsg.value = `查询授权请求失败：${e.message || e}`
  } finally {
    loading.value = false
  }
}

async function approveRequest() {
  if (!requestData.value || actionPending.value) return
  actionPending.value = true
  errorMsg.value = ''
  try {
    const res = await props.apiFetchJson(
      `/api/v1/auth/device-requests/${encodeURIComponent(requestData.value.user_code)}/approve`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          approved_scopes: selectedScopes.value,
          ttl_days: Math.max(1, Math.min(365, Number(ttlDays.value) || 30)),
          create_workspace_if_missing: Boolean(createWorkspaceIfMissing.value),
        }),
      },
    )
    actionResult.value = res
  } catch (e) {
    errorMsg.value = `批准失败：${e.message || e}`
  } finally {
    actionPending.value = false
  }
}

async function denyRequest() {
  if (!requestData.value || actionPending.value) return
  actionPending.value = true
  errorMsg.value = ''
  try {
    const res = await props.apiFetchJson(
      `/api/v1/auth/device-requests/${encodeURIComponent(requestData.value.user_code)}/deny`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({}),
      },
    )
    actionResult.value = res
  } catch (e) {
    errorMsg.value = `拒绝失败：${e.message || e}`
  } finally {
    actionPending.value = false
  }
}

watch(
  () => props.userCode,
  (code) => {
    const clean = (code || '').trim().toUpperCase()
    if (clean) {
      inputCode.value = clean
      fetchRequest()
    }
  },
  { immediate: true },
)
</script>
