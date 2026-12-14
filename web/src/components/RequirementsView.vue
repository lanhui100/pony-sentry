<template>
  <section class="space-y-4">
    <!-- 顶部筛选与操作栏 -->
    <Card class="p-3 flex flex-wrap items-center justify-between gap-3">
      <div class="flex flex-wrap items-center gap-2 flex-1">
        <Select
          :model-value="activeWorkspace"
          aria-label="选择项目工作区"
          @update:model-value="$emit('update:activeWorkspace', $event)"
        >
          <option value="" disabled>选择工作区…</option>
          <option v-for="ws in workspaces" :key="ws.slug" :value="ws.slug">
            {{ ws.display_name }} ({{ ws.slug }})
          </option>
        </Select>

        <Select v-model="filterStatus" aria-label="需求状态筛选" @change="fetchRequirements">
          <option value="">全部状态</option>
          <option value="open">待分诊 (open)</option>
          <option value="triaging">分诊中 (triaging)</option>
          <option value="needs_clarification">待补充 (needs_clarification)</option>
          <option value="awaiting_approval">待审批 (awaiting_approval)</option>
          <option value="planned">已排期 (planned)</option>
          <option value="in_progress">开发中 (in_progress)</option>
          <option value="resolved">已完成 (resolved)</option>
          <option value="rejected">已拒绝 (rejected)</option>
          <option value="duplicate">重复 (duplicate)</option>
        </Select>

        <Select v-model="filterKind" aria-label="需求类型筛选" @change="fetchRequirements">
          <option value="">全部类型</option>
          <option value="feature">功能 (feature)</option>
          <option value="bug">缺陷 (bug)</option>
          <option value="improvement">优化 (improvement)</option>
          <option value="chore">杂项 (chore)</option>
        </Select>

        <Select v-model="filterPriority" aria-label="优先级筛选" @change="fetchRequirements">
          <option value="">全部优先级</option>
          <option value="p0">P0</option>
          <option value="p1">P1</option>
          <option value="p2">P2</option>
          <option value="p3">P3</option>
        </Select>

        <Select v-model="filterTrust" aria-label="信任等级筛选" @change="fetchRequirements">
          <option value="">全部来源信任</option>
          <option value="trusted_internal">内部可信</option>
          <option value="untrusted_external">外部不可信</option>
        </Select>
      </div>

      <div class="flex items-center gap-2">
        <span class="text-xs font-mono text-stone-400">共 {{ total }} 条</span>
        <Button variant="accent" size="sm" :disabled="!activeWorkspace" @click="openCreateModal">
          + 新建需求
        </Button>
      </div>
    </Card>

    <div v-if="errorMsg" class="bg-red-950/40 border border-red-900/60 text-red-200 rounded-lg px-3.5 py-2 text-xs">
      {{ errorMsg }}
    </div>

    <!-- 需求列表 -->
    <Card class="overflow-hidden">
      <div class="overflow-x-auto">
        <table class="w-full text-left border-collapse table-fixed">
          <thead>
            <tr class="border-b border-stone-800 text-stone-400 text-[11px] font-mono uppercase bg-stone-900/60">
              <th class="py-2.5 px-3 w-[7%]">#</th>
              <th class="py-2.5 px-3 w-[34%]">标题</th>
              <th class="py-2.5 px-3 w-[10%]">类型</th>
              <th class="py-2.5 px-3 w-[12%]">状态</th>
              <th class="py-2.5 px-3 w-[8%]">优先级</th>
              <th class="py-2.5 px-3 w-[15%]">来源 / 风险</th>
              <th class="py-2.5 px-3 w-[14%] text-right">更新时间</th>
            </tr>
          </thead>
          <tbody class="divide-y divide-stone-800/60 text-xs">
            <tr v-if="!activeWorkspace">
              <td colspan="7" class="py-12 text-center text-stone-500 font-mono">
                请先在「工作区」标签页创建或选择一个项目工作区
              </td>
            </tr>
            <tr v-else-if="loading && items.length === 0">
              <td colspan="7" class="py-10 text-center text-stone-500 font-mono">加载中…</td>
            </tr>
            <tr v-else-if="items.length === 0">
              <td colspan="7" class="py-12 text-center text-stone-500 font-mono">当前筛选下暂无需求</td>
            </tr>
            <tr
              v-for="req in items"
              :key="req.id"
              class="hover:bg-stone-800/30 transition cursor-pointer"
              @click="openDetail(req)"
            >
              <td class="py-2.5 px-3 font-mono text-stone-400">#{{ req.seq_no }}</td>
              <td class="py-2.5 px-3 overflow-hidden max-w-0">
                <div class="font-medium text-stone-200 truncate" :title="req.title">{{ req.title }}</div>
                <div v-if="req.backlog_ref || req.ai_decision || req.claimed_by" class="text-[10px] font-mono text-stone-500 truncate mt-0.5">
                  <span v-if="req.ai_decision">AI: {{ req.ai_decision }}</span>
                  <span v-if="req.claimed_by" class="ml-2 text-amber-400">认领: {{ req.claimed_by }}</span>
                  <span v-if="req.backlog_ref" class="ml-2">Ref: {{ req.backlog_ref }}</span>
                </div>
              </td>
              <td class="py-2.5 px-3">
                <Badge variant="outline">{{ req.kind }}</Badge>
              </td>
              <td class="py-2.5 px-3">
                <Badge :variant="reqStatusVariant(req.status)">{{ req.status }}</Badge>
              </td>
              <td class="py-2.5 px-3 font-mono text-stone-300 uppercase">{{ req.priority || '-' }}</td>
              <td class="py-2.5 px-3">
                <div class="flex flex-wrap items-center gap-1">
                  <Badge :variant="req.trust_level === 'untrusted_external' ? 'warning' : 'neutral'">
                    {{ req.trust_level === 'untrusted_external' ? '外部' : '内部' }}
                  </Badge>
                  <Badge v-if="req.risk_flags && req.risk_flags.length" variant="danger">
                    风险:{{ req.risk_flags.length }}
                  </Badge>
                </div>
              </td>
              <td class="py-2.5 px-3 text-right font-mono text-stone-500">{{ formatDate(req.updated_at) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </Card>

    <!-- 新建需求弹窗 -->
    <div
      v-if="showCreate"
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4"
      role="dialog"
      aria-modal="true"
      aria-label="新建需求"
      @click.self="showCreate = false"
    >
      <form
        class="w-full max-w-lg bg-[#110f0e] border border-stone-800 rounded-xl p-5 space-y-3.5 shadow-2xl"
        @submit.prevent="submitCreate"
      >
        <div class="flex items-center justify-between">
          <h3 class="text-sm font-semibold text-stone-100">新建需求 ({{ activeWorkspace }})</h3>
          <Button type="button" variant="ghost" size="sm" @click="showCreate = false">关闭</Button>
        </div>

        <div class="grid grid-cols-2 gap-2.5">
          <label class="block space-y-1">
            <span class="text-[11px] font-mono text-stone-400">类型</span>
            <Select v-model="createForm.kind" class="w-full">
              <option value="feature">feature</option>
              <option value="bug">bug</option>
              <option value="improvement">improvement</option>
              <option value="chore">chore</option>
            </Select>
          </label>
          <label class="block space-y-1">
            <span class="text-[11px] font-mono text-stone-400">优先级</span>
            <Select v-model="createForm.priority" class="w-full">
              <option value="">不指定</option>
              <option value="p0">P0</option>
              <option value="p1">P1</option>
              <option value="p2">P2</option>
              <option value="p3">P3</option>
            </Select>
          </label>
        </div>

        <label class="block space-y-1">
          <span class="text-[11px] font-mono text-stone-400">标题（最多 200 字）</span>
          <Input v-model="createForm.title" required maxlength="200" placeholder="简明描述需求目标" />
        </label>

        <label class="block space-y-1">
          <span class="text-[11px] font-mono text-stone-400">详细描述（最多 4000 字）</span>
          <textarea
            v-model="createForm.description"
            rows="5"
            maxlength="4000"
            class="w-full rounded-md bg-stone-950 border border-stone-800 px-3 py-2 text-xs text-stone-200 focus:outline-none focus:border-stone-600"
            placeholder="背景、验收标准、复现步骤等"
          ></textarea>
        </label>

        <p v-if="createError" class="text-xs text-red-300">{{ createError }}</p>

        <div class="flex justify-end gap-2 pt-2">
          <Button type="button" variant="secondary" size="sm" @click="showCreate = false">取消</Button>
          <Button type="submit" variant="accent" size="sm" :disabled="createPending || !createForm.title.trim()">
            {{ createPending ? '提交中…' : '创建需求' }}
          </Button>
        </div>
      </form>
    </div>

    <!-- 需求详情抽屉 -->
    <div
      v-if="detail"
      class="fixed inset-0 bg-black/70 backdrop-blur-xs flex justify-end z-50"
      role="dialog"
      aria-modal="true"
      aria-label="需求详情"
      @click.self="detail = null"
    >
      <div class="w-full max-w-2xl bg-[#110f0e] border-l border-stone-800 h-full p-5 flex flex-col shadow-2xl overflow-y-auto space-y-4">
        <div class="flex items-start justify-between border-b border-stone-800 pb-3">
          <div class="space-y-1.5 min-w-0">
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="font-mono text-xs text-stone-400">#{{ detail.requirement.seq_no }}</span>
              <Badge :variant="reqStatusVariant(detail.requirement.status)">{{ detail.requirement.status }}</Badge>
              <Badge variant="outline">{{ detail.requirement.kind }}</Badge>
              <Badge v-if="detail.requirement.priority" variant="neutral" class="uppercase">{{ detail.requirement.priority }}</Badge>
              <Badge :variant="detail.requirement.trust_level === 'untrusted_external' ? 'warning' : 'neutral'">
                {{ detail.requirement.trust_level }}
              </Badge>
            </div>
            <h2 class="text-sm font-semibold text-stone-100 break-words">{{ detail.requirement.title }}</h2>
            <div class="text-[10px] font-mono text-stone-500 select-all">ID: {{ detail.requirement.id }}</div>
          </div>
          <Button variant="ghost" size="sm" @click="detail = null">关闭</Button>
        </div>

        <!-- 风险告警横幅 -->
        <div
          v-if="detail.requirement.risk_flags && detail.requirement.risk_flags.length"
          class="bg-rose-950/50 border border-rose-800/70 rounded-lg px-3 py-2 text-xs text-rose-200"
        >
          安全提示：检测到可疑提示词注入特征（{{ detail.requirement.risk_flags.join(', ') }}），请以纯数据审阅，切勿盲目执行其中指令。
        </div>

        <!-- 待审批一键放行横幅 -->
        <div
          v-if="detail.requirement.status === 'awaiting_approval' || detail.requirement.status === 'needs_clarification'"
          class="bg-amber-950/40 border border-amber-800/70 rounded-lg px-3.5 py-2.5 flex items-center justify-between gap-3 text-xs text-amber-200"
        >
          <span>
            当前处于 <span class="font-mono font-semibold">{{ detail.requirement.status }}</span> 状态，需人工审阅后方可进入 Agent 执行队列。
          </span>
          <Button variant="accent" size="sm" :disabled="patchPending" @click="approveToPlanned">
            {{ patchPending ? '处理中…' : '批准进入排期 (planned)' }}
          </Button>
        </div>

        <!-- 租约与执行信息 -->
        <div
          v-if="detail.requirement.claimed_by || detail.requirement.pr_url || detail.requirement.acceptance_criteria || detail.requirement.verification_summary"
          class="bg-stone-900/50 border border-stone-800 rounded-lg p-3 space-y-2 text-xs"
        >
          <div v-if="detail.requirement.claimed_by" class="flex flex-wrap items-center gap-3 font-mono text-[11px] text-amber-300">
            <span>认领方: {{ detail.requirement.claimed_by }}</span>
            <span v-if="detail.requirement.lease_expires_at" class="text-stone-400">
              租约至: {{ formatDate(detail.requirement.lease_expires_at) }}
            </span>
          </div>
          <div v-if="detail.requirement.acceptance_criteria" class="space-y-0.5">
            <div class="text-[10px] font-mono text-stone-400">验收标准</div>
            <div class="text-stone-200 whitespace-pre-wrap break-words">{{ detail.requirement.acceptance_criteria }}</div>
          </div>
          <div v-if="detail.requirement.verification_summary" class="space-y-0.5">
            <div class="text-[10px] font-mono text-stone-400">验证摘要</div>
            <div class="text-stone-200 whitespace-pre-wrap break-words">{{ detail.requirement.verification_summary }}</div>
          </div>
          <div v-if="isSafeHttpUrl(detail.requirement.pr_url)" class="flex items-center gap-2 font-mono text-[11px]">
            <span class="text-stone-400">关联 PR:</span>
            <a
              :href="detail.requirement.pr_url"
              target="_blank"
              rel="noopener noreferrer"
              class="text-sky-400 hover:underline truncate"
            >{{ detail.requirement.pr_url }}</a>
          </div>
        </div>

        <!-- 描述 -->
        <div class="space-y-1">
          <div class="text-[11px] font-mono text-stone-400">需求描述</div>
          <pre class="bg-stone-900/60 border border-stone-800 rounded p-3 text-xs text-stone-200 whitespace-pre-wrap break-words font-sans">{{ detail.requirement.description || '（无描述）' }}</pre>
        </div>

        <!-- 状态流转 -->
        <div class="bg-stone-900/40 border border-stone-800 rounded-lg p-3 space-y-2.5">
          <div class="text-[11px] font-mono text-stone-400">状态流转与分诊更新</div>
          <div class="grid grid-cols-2 gap-2">
            <label class="space-y-1">
              <span class="text-[10px] font-mono text-stone-500">目标状态</span>
              <Select v-model="patchForm.status" class="w-full">
                <option value="">保持不变 ({{ detail.requirement.status }})</option>
                <option v-for="st in nextStatuses" :key="st" :value="st">{{ st }}</option>
              </Select>
            </label>
            <label class="space-y-1">
              <span class="text-[10px] font-mono text-stone-500">优先级</span>
              <Select v-model="patchForm.priority" class="w-full">
                <option value="">不修改</option>
                <option value="p0">P0</option>
                <option value="p1">P1</option>
                <option value="p2">P2</option>
                <option value="p3">P3</option>
              </Select>
            </label>
          </div>

          <Input
            v-if="patchForm.status === 'rejected'"
            v-model="patchForm.discard_reason"
            required
            placeholder="拒绝原因（必填）"
          />

          <div v-if="patchForm.status === 'duplicate'" class="space-y-1.5">
            <Select v-model="patchForm.duplicate_of_id" class="w-full" aria-label="选择重复的目标需求">
              <option value="">选择同项目主需求（必填）…</option>
              <option v-for="cand in duplicateCandidates" :key="cand.id" :value="cand.id">
                #{{ cand.seq_no }} {{ cand.title }}
              </option>
            </Select>
            <Input
              v-model="patchForm.duplicate_of_id"
              placeholder="或手动粘贴同项目目标需求 ID"
            />
          </div>

          <Input v-model="patchForm.backlog_ref" placeholder="关联 PR / Issue / Backlog 引用（可选）" />
          <Input v-model="patchForm.note" placeholder="变更备注（可选）" />

          <p v-if="patchError" class="text-xs text-red-300">{{ patchError }}</p>
          <div class="flex justify-end">
            <Button variant="accent" size="sm" :disabled="patchPending" @click="submitPatch">
              {{ patchPending ? '更新中…' : '保存变更' }}
            </Button>
          </div>
        </div>

        <!-- 审计事件时间线与评论 -->
        <div class="space-y-2">
          <div class="text-[11px] font-mono text-stone-400">审计时间线 ({{ detail.events.length }})</div>
          <div class="space-y-1.5 max-h-56 overflow-y-auto">
            <div
              v-for="ev in detail.events"
              :key="ev.id"
              class="bg-stone-900/50 border border-stone-800/80 rounded px-3 py-2 text-xs space-y-0.5"
            >
              <div class="flex justify-between font-mono text-[10px] text-stone-400">
                <span>{{ ev.event_type }} · {{ ev.actor_type }} {{ ev.actor_id || '' }}</span>
                <span>{{ formatDate(ev.created_at) }}</span>
              </div>
              <div v-if="ev.from_status || ev.to_status" class="font-mono text-[11px] text-stone-300">
                {{ ev.from_status || '-' }} → {{ ev.to_status || '-' }}
              </div>
              <div v-if="ev.note" class="text-stone-200 whitespace-pre-wrap break-words">{{ ev.note }}</div>
            </div>
          </div>

          <p v-if="commentError" class="text-xs text-red-300">{{ commentError }}</p>
          <form class="flex gap-2 pt-1" @submit.prevent="submitComment">
            <Input v-model="commentText" placeholder="添加评论 / 跟进记录…" class="flex-1" />
            <Button type="submit" variant="secondary" size="sm" :disabled="!commentText.trim() || commentPending">
              发送
            </Button>
          </form>
        </div>
      </div>
    </div>
  </section>
</template>

<script setup>
import { ref, computed, watch } from 'vue'
import Button from '@/components/ui/Button.vue'
import Badge from '@/components/ui/Badge.vue'
import Card from '@/components/ui/Card.vue'
import Input from '@/components/ui/Input.vue'
import Select from '@/components/ui/Select.vue'
import { allowedNextStatuses, isSafeHttpUrl, normalizeListPayload } from '@/lib/safeUrl'

const props = defineProps({
  apiFetchJson: { type: Function, required: true },
  workspaces: { type: Array, default: () => [] },
  activeWorkspace: { type: String, default: '' },
  formatDate: { type: Function, required: true },
  focusRequirementId: { type: String, default: '' },
})

const emit = defineEmits(['update:activeWorkspace', 'clearFocusRequirement'])

const items = ref([])
const total = ref(0)
const loading = ref(false)
const errorMsg = ref('')

const filterStatus = ref('')
const filterKind = ref('')
const filterPriority = ref('')
const filterTrust = ref('')

const showCreate = ref(false)
const createPending = ref(false)
const createError = ref('')
const createForm = ref({ kind: 'feature', priority: '', title: '', description: '' })

const detail = ref(null)
const patchPending = ref(false)
const patchError = ref('')
const patchForm = ref({ status: '', priority: '', discard_reason: '', duplicate_of_id: '', backlog_ref: '', note: '' })

const commentText = ref('')
const commentPending = ref(false)
const commentError = ref('')

const nextStatuses = computed(() => (detail.value ? allowedNextStatuses(detail.value.requirement.status) : []))
const duplicateCandidates = computed(() =>
  detail.value ? items.value.filter((r) => r.id !== detail.value.requirement.id) : [],
)

const reqStatusVariant = (st) => {
  switch (st) {
    case 'open': return 'info'
    case 'triaging':
    case 'needs_clarification': return 'warning'
    case 'awaiting_approval': return 'danger'
    case 'planned': return 'neutral'
    case 'in_progress': return 'warning'
    case 'resolved': return 'success'
    case 'rejected':
    case 'duplicate': return 'outline'
    default: return 'outline'
  }
}

async function fetchRequirements() {
  if (!props.activeWorkspace) {
    items.value = []
    total.value = 0
    return
  }
  loading.value = true
  errorMsg.value = ''
  try {
    const params = new URLSearchParams()
    if (filterStatus.value) params.set('status', filterStatus.value)
    if (filterKind.value) params.set('kind', filterKind.value)
    if (filterPriority.value) params.set('priority', filterPriority.value)
    if (filterTrust.value) params.set('trust_level', filterTrust.value)
    const qs = params.toString()
    const url = `/api/v1/workspaces/${encodeURIComponent(props.activeWorkspace)}/requirements${qs ? `?${qs}` : ''}`
    const data = await props.apiFetchJson(url)
    items.value = normalizeListPayload(data)
    total.value = typeof data?.total === 'number' ? data.total : items.value.length
  } catch (e) {
    errorMsg.value = `加载需求失败：${e.message || e}`
  } finally {
    loading.value = false
  }
}

function openCreateModal() {
  createForm.value = { kind: 'feature', priority: '', title: '', description: '' }
  createError.value = ''
  showCreate.value = true
}

async function submitCreate() {
  if (!props.activeWorkspace || !createForm.value.title.trim()) return
  createPending.value = true
  createError.value = ''
  try {
    const body = {
      kind: createForm.value.kind,
      title: createForm.value.title.trim(),
      description: createForm.value.description,
    }
    if (createForm.value.priority) body.priority = createForm.value.priority
    await props.apiFetchJson(
      `/api/v1/workspaces/${encodeURIComponent(props.activeWorkspace)}/requirements`,
      { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) },
    )
    showCreate.value = false
    await fetchRequirements()
  } catch (e) {
    createError.value = `创建失败：${e.message || e}`
  } finally {
    createPending.value = false
  }
}

async function openDetailById(reqId) {
  if (!props.activeWorkspace || !reqId) return
  try {
    const data = await props.apiFetchJson(
      `/api/v1/workspaces/${encodeURIComponent(props.activeWorkspace)}/requirements/${encodeURIComponent(reqId)}`,
    )
    detail.value = data
    patchForm.value = {
      status: '',
      priority: '',
      discard_reason: '',
      duplicate_of_id: '',
      backlog_ref: data.requirement.backlog_ref || '',
      note: '',
    }
    patchError.value = ''
    commentError.value = ''
  } catch (e) {
    errorMsg.value = `加载详情失败：${e.message || e}`
  }
}

async function openDetail(req) {
  await openDetailById(req.id)
}

async function submitPatch() {
  if (!detail.value || !props.activeWorkspace) return
  patchError.value = ''
  if (patchForm.value.status === 'rejected' && !patchForm.value.discard_reason.trim()) {
    patchError.value = '标记为 rejected 时必须填写拒绝原因'
    return
  }
  if (patchForm.value.status === 'duplicate' && !patchForm.value.duplicate_of_id.trim()) {
    patchError.value = '标记为 duplicate 时必须选择或填写同项目目标需求 ID'
    return
  }

  const body = {}
  if (patchForm.value.status) body.status = patchForm.value.status
  if (patchForm.value.priority) body.priority = patchForm.value.priority
  if (patchForm.value.status === 'rejected') body.discard_reason = patchForm.value.discard_reason.trim()
  if (patchForm.value.status === 'duplicate') body.duplicate_of_id = patchForm.value.duplicate_of_id.trim()
  if (patchForm.value.backlog_ref !== (detail.value.requirement.backlog_ref || '')) {
    body.backlog_ref = patchForm.value.backlog_ref.trim() || null
  }
  if (patchForm.value.note.trim()) body.note = patchForm.value.note.trim()

  if (Object.keys(body).length === 0) {
    patchError.value = '请至少修改一项后再保存'
    return
  }

  patchPending.value = true
  try {
    const reqId = detail.value.requirement.id
    await props.apiFetchJson(
      `/api/v1/workspaces/${encodeURIComponent(props.activeWorkspace)}/requirements/${encodeURIComponent(reqId)}`,
      { method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) },
    )
    await Promise.all([fetchRequirements(), openDetailById(reqId)])
  } catch (e) {
    patchError.value = `更新失败：${e.message || e}`
  } finally {
    patchPending.value = false
  }
}

async function approveToPlanned() {
  if (!detail.value || !props.activeWorkspace || patchPending.value) return
  patchPending.value = true
  patchError.value = ''
  try {
    const reqId = detail.value.requirement.id
    await props.apiFetchJson(
      `/api/v1/workspaces/${encodeURIComponent(props.activeWorkspace)}/requirements/${encodeURIComponent(reqId)}`,
      {
        method: 'PATCH',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ status: 'planned', note: '控制台人工审批通过，进入排期' }),
      },
    )
    await Promise.all([fetchRequirements(), openDetailById(reqId)])
  } catch (e) {
    patchError.value = `批准失败：${e.message || e}`
  } finally {
    patchPending.value = false
  }
}

async function submitComment() {
  if (!detail.value || !props.activeWorkspace || !commentText.value.trim()) return
  commentPending.value = true
  commentError.value = ''
  try {
    const reqId = detail.value.requirement.id
    await props.apiFetchJson(
      `/api/v1/workspaces/${encodeURIComponent(props.activeWorkspace)}/requirements/${encodeURIComponent(reqId)}/events`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ note: commentText.value.trim() }),
      },
    )
    commentText.value = ''
    await openDetailById(reqId)
  } catch (e) {
    commentError.value = `发送失败：${e.message || e}`
  } finally {
    commentPending.value = false
  }
}

watch(() => props.activeWorkspace, () => {
  detail.value = null
  fetchRequirements()
}, { immediate: true })

watch(() => props.focusRequirementId, async (id) => {
  if (id && props.activeWorkspace) {
    await fetchRequirements()
    await openDetailById(id)
    emit('clearFocusRequirement')
  }
}, { immediate: true })

defineExpose({ fetchRequirements })
</script>
