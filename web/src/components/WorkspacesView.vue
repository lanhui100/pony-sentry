<template>
  <section class="space-y-4">
    <!-- 顶部新建工作区 -->
    <Card class="p-4 space-y-3">
      <div class="flex items-center justify-between">
        <div>
          <h2 class="text-sm font-semibold text-stone-100">项目工作区 (Workspaces)</h2>
          <p class="text-xs text-stone-400">每个项目拥有独立的需求池与最小权限作用域 Token（需静态 ADMIN_TOKEN 或手动登录会话管理）。</p>
        </div>
        <Button variant="accent" size="sm" @click="showCreateWs = !showCreateWs">
          {{ showCreateWs ? '收起表单' : '+ 新建工作区' }}
        </Button>
      </div>

      <form v-if="showCreateWs" class="grid grid-cols-1 md:grid-cols-2 gap-2.5 pt-2 border-t border-stone-800" @submit.prevent="createWorkspace">
        <Input v-model="wsForm.slug" required placeholder="项目标识 slug（如 job_copilot）" pattern="^[a-z0-9][a-z0-9_-]{0,63}$" />
        <Input v-model="wsForm.display_name" required placeholder="展示名称（如 Job Copilot）" />
        <Input v-model="wsForm.repo_url" placeholder="仓库地址（仅允许 https:// 或 http://，可选）" />
        <Input v-model="wsForm.description" placeholder="项目简介（可选）" />
        <div class="md:col-span-2 flex items-center justify-between">
          <span v-if="wsError" class="text-xs text-red-300">{{ wsError }}</span>
          <span v-else class="text-[11px] font-mono text-stone-500">slug 仅支持小写字母、数字、下划线与短横线</span>
          <Button type="submit" variant="accent" size="sm" :disabled="wsPending">
            {{ wsPending ? '创建中…' : '确认创建' }}
          </Button>
        </div>
      </form>
    </Card>

    <!-- 工作区列表 -->
    <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
      <Card v-for="ws in workspaces" :key="ws.slug" class="p-4 space-y-2.5">
        <div class="flex items-start justify-between gap-2">
          <div class="min-w-0">
            <div class="flex items-center gap-2">
              <span class="text-sm font-semibold text-stone-100 truncate">{{ ws.display_name }}</span>
              <Badge variant="outline" class="font-mono">{{ ws.slug }}</Badge>
            </div>
            <p v-if="ws.description" class="text-xs text-stone-400 mt-1">{{ ws.description }}</p>
            <a
              v-if="ws.repo_url && isSafeHttpUrl(ws.repo_url)"
              :href="ws.repo_url.trim()"
              target="_blank"
              rel="noopener noreferrer"
              class="text-[11px] font-mono text-sky-400 hover:underline mt-1 inline-block truncate max-w-full"
            >{{ ws.repo_url.trim() }}</a>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <Button variant="secondary" size="sm" @click="$emit('openRequirements', ws.slug)">需求池</Button>
            <Button variant="outline" size="sm" @click="selectTokenWorkspace(ws.slug)">Token 管理</Button>
          </div>
        </div>
      </Card>
    </div>

    <!-- Token 管理面板 -->
    <Card v-if="tokenWorkspace" class="p-4 space-y-3.5">
      <div class="flex items-center justify-between border-b border-stone-800 pb-2.5">
        <div>
          <h3 class="text-sm font-semibold text-stone-100">项目 Token 管理 · <span class="font-mono">{{ tokenWorkspace }}</span></h3>
          <p class="text-xs text-stone-400">明文 Token 仅在签发瞬间展示一次，服务端仅保存 SHA-256 哈希。</p>
        </div>
        <Button variant="ghost" size="sm" @click="closeTokenPanel">关闭</Button>
      </div>

      <!-- 签发新 Token -->
      <form class="flex flex-wrap items-center gap-2.5 bg-stone-900/50 p-3 rounded-lg border border-stone-800" @submit.prevent="mintToken">
        <Input v-model="tokenForm.name" required placeholder="Token 名称（如 agent-triage 或 web-feedback）" class="w-56" />
        <div class="flex flex-wrap items-center gap-3 text-xs text-stone-300 font-mono">
          <label v-for="sc in ALL_SCOPES" :key="sc" class="inline-flex items-center gap-1 cursor-pointer">
            <input type="checkbox" :value="sc" v-model="tokenForm.scopes" class="accent-stone-200" />
            <span>{{ sc }}</span>
          </label>
        </div>
        <Button type="submit" variant="accent" size="sm" :disabled="mintPending || !tokenForm.name.trim() || tokenForm.scopes.length === 0">
          {{ mintPending ? '签发中…' : '签发 Token' }}
        </Button>
      </form>

      <p v-if="tokenError" class="text-xs text-red-300">{{ tokenError }}</p>

      <!-- Token 列表 -->
      <table class="w-full text-left border-collapse text-xs">
        <thead>
          <tr class="border-b border-stone-800 text-stone-400 text-[11px] font-mono uppercase">
            <th class="py-2 px-2">名称</th>
            <th class="py-2 px-2">前缀</th>
            <th class="py-2 px-2">作用域</th>
            <th class="py-2 px-2">状态</th>
            <th class="py-2 px-2">最后使用</th>
            <th class="py-2 px-2 text-right">操作</th>
          </tr>
        </thead>
        <tbody class="divide-y divide-stone-800/60">
          <tr v-if="tokens.length === 0">
            <td colspan="6" class="py-6 text-center text-stone-500 font-mono">暂无项目 Token</td>
          </tr>
          <tr v-for="tok in tokens" :key="tok.id">
            <td class="py-2 px-2 text-stone-200">{{ tok.name }}</td>
            <td class="py-2 px-2 font-mono text-stone-400">{{ tok.token_prefix }}…</td>
            <td class="py-2 px-2 font-mono text-stone-300">{{ (tok.scopes || []).join(', ') }}</td>
            <td class="py-2 px-2">
              <Badge :variant="tok.revoked_at ? 'outline' : 'success'">{{ tok.revoked_at ? '已吊销' : '有效' }}</Badge>
            </td>
            <td class="py-2 px-2 font-mono text-stone-500">{{ tok.last_used_at ? formatDate(tok.last_used_at) : '-' }}</td>
            <td class="py-2 px-2 text-right">
              <Button
                v-if="!tok.revoked_at"
                variant="destructive"
                size="sm"
                @click="revokeToken(tok.id)"
              >吊销</Button>
            </td>
          </tr>
        </tbody>
      </table>
    </Card>

    <!-- 一次性明文 Token 展示弹窗 -->
    <div
      v-if="mintedSecret"
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-4"
      role="dialog"
      aria-modal="true"
      aria-label="保存新签发 Token"
    >
      <div class="w-full max-w-lg bg-[#110f0e] border border-amber-700/70 rounded-xl p-5 space-y-3.5 shadow-2xl">
        <h3 class="text-sm font-semibold text-amber-200">请立即复制并妥善保存此 Token</h3>
        <p class="text-xs text-stone-400">关闭此弹窗后将无法再次查看明文。建议写入 <code class="text-stone-200">~/.config/ponysentry/{{ tokenWorkspace }}.env</code>（权限 600），切勿提交到代码仓库。</p>
        <pre class="bg-stone-950 border border-stone-800 rounded p-3 font-mono text-xs text-emerald-300 break-all select-all">{{ mintedSecret }}</pre>
        <div class="flex justify-end gap-2">
          <Button variant="secondary" size="sm" @click="copyMinted">{{ copied ? '已复制' : '复制 Token' }}</Button>
          <Button variant="accent" size="sm" @click="closeMintedModal">我已保存，关闭</Button>
        </div>
      </div>
    </div>
  </section>
</template>

<script setup>
import { ref, onUnmounted } from 'vue'
import Button from '@/components/ui/Button.vue'
import Badge from '@/components/ui/Badge.vue'
import Card from '@/components/ui/Card.vue'
import Input from '@/components/ui/Input.vue'
import { isSafeHttpUrl, normalizeListPayload } from '@/lib/safeUrl'

const ALL_SCOPES = ['read', 'write', 'triage', 'issues:read']

const props = defineProps({
  apiFetchJson: { type: Function, required: true },
  workspaces: { type: Array, default: () => [] },
  formatDate: { type: Function, required: true },
})

const emit = defineEmits(['refreshWorkspaces', 'openRequirements'])

const showCreateWs = ref(false)
const wsPending = ref(false)
const wsError = ref('')
const wsForm = ref({ slug: '', display_name: '', repo_url: '', description: '' })

const tokenWorkspace = ref('')
const tokens = ref([])
const tokenError = ref('')
const mintPending = ref(false)
const tokenForm = ref({ name: '', scopes: ['read', 'triage'] })

const mintedSecret = ref('')
const copied = ref(false)

async function createWorkspace() {
  wsError.value = ''
  if (wsForm.value.repo_url.trim() && !isSafeHttpUrl(wsForm.value.repo_url)) {
    wsError.value = '仓库地址仅支持 https:// 或 http://'
    return
  }
  wsPending.value = true
  try {
    await props.apiFetchJson('/api/v1/workspaces', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        slug: wsForm.value.slug.trim(),
        display_name: wsForm.value.display_name.trim(),
        repo_url: wsForm.value.repo_url.trim() || null,
        description: wsForm.value.description.trim() || null,
      }),
    })
    wsForm.value = { slug: '', display_name: '', repo_url: '', description: '' }
    showCreateWs.value = false
    emit('refreshWorkspaces')
  } catch (e) {
    wsError.value = `创建失败：${e.message || e}`
  } finally {
    wsPending.value = false
  }
}

async function selectTokenWorkspace(slug) {
  closeMintedModal()
  tokenWorkspace.value = slug
  tokenError.value = ''
  await loadTokens()
}

function closeTokenPanel() {
  closeMintedModal()
  tokenWorkspace.value = ''
  tokens.value = []
}

async function loadTokens() {
  if (!tokenWorkspace.value) return
  try {
    const data = await props.apiFetchJson(`/api/v1/workspaces/${encodeURIComponent(tokenWorkspace.value)}/tokens`)
    tokens.value = normalizeListPayload(data)
  } catch (e) {
    tokenError.value = `加载 Token 失败（需要静态 ADMIN_TOKEN 或手动登录会话）：${e.message || e}`
    tokens.value = []
  }
}

async function mintToken() {
  if (!tokenWorkspace.value || !tokenForm.value.name.trim() || tokenForm.value.scopes.length === 0) return
  mintPending.value = true
  tokenError.value = ''
  try {
    const res = await props.apiFetchJson(
      `/api/v1/workspaces/${encodeURIComponent(tokenWorkspace.value)}/tokens`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          name: tokenForm.value.name.trim(),
          scopes: tokenForm.value.scopes,
        }),
      },
    )
    mintedSecret.value = res.token || ''
    copied.value = false
    tokenForm.value.name = ''
    await loadTokens()
  } catch (e) {
    tokenError.value = `签发失败：${e.message || e}`
  } finally {
    mintPending.value = false
  }
}

async function revokeToken(tokenId) {
  if (!tokenWorkspace.value) return
  tokenError.value = ''
  try {
    await props.apiFetchJson(
      `/api/v1/workspaces/${encodeURIComponent(tokenWorkspace.value)}/tokens/${encodeURIComponent(tokenId)}`,
      { method: 'DELETE' },
    )
    await loadTokens()
  } catch (e) {
    tokenError.value = `吊销失败：${e.message || e}`
  }
}

async function copyMinted() {
  if (!mintedSecret.value) return
  try {
    await navigator.clipboard.writeText(mintedSecret.value)
    copied.value = true
  } catch {
    copied.value = false
  }
}

function closeMintedModal() {
  mintedSecret.value = ''
  copied.value = false
}

onUnmounted(() => {
  closeMintedModal()
})
</script>
