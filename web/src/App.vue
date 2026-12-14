<template>
  <div class="min-h-screen bg-[#0c0a09] text-stone-200 flex flex-col font-sans selection:bg-stone-700 selection:text-stone-100 antialiased">
    <!-- 服务端会话登录遮罩：静态 ADMIN_TOKEN 只在登录时交换短期 HttpOnly Cookie -->
    <div
      v-if="authRequired"
      class="fixed inset-0 z-50 flex items-center justify-center bg-stone-950/90 backdrop-blur-sm p-5"
      data-testid="login-dialog"
      role="dialog"
      aria-modal="true"
      aria-label="控制台登录"
    >
      <form class="w-full max-w-md bg-stone-900 border border-stone-800 rounded-xl shadow-2xl p-6 space-y-4" @submit.prevent="login">
        <div class="space-y-1">
          <div class="text-sm font-semibold text-stone-100">PonySentry 控制台登录</div>
          <p class="text-xs text-stone-400 leading-relaxed">
            输入服务端 <span class="font-mono text-stone-300">ADMIN_TOKEN</span> 创建短期会话。
            令牌不会写入前端产物；会话 Cookie 为 HttpOnly，过期后需重新登录。
          </p>
        </div>
        <label class="block space-y-1.5">
          <span class="text-[11px] font-mono uppercase tracking-wider text-stone-400">Admin Token</span>
          <Input
            v-model="loginToken"
            data-testid="login-token"
            type="password"
            autocomplete="current-password"
            spellcheck="false"
            placeholder="输入 ADMIN_TOKEN"
          />
        </label>
        <p v-if="loginError" data-testid="login-error" class="text-xs text-red-300">{{ loginError }}</p>
        <Button
          type="submit"
          variant="accent"
          class="w-full"
          data-testid="login-submit"
          :disabled="loginPending || !loginToken.trim()"
        >{{ loginPending ? '验证中…' : '登录' }}</Button>
      </form>
    </div>

    <!-- 顶部导航栏 -->
    <header class="border-b border-stone-800/70 bg-[#0c0a09]/90 backdrop-blur-md px-5 py-3 flex items-center justify-between sticky top-0 z-40">
      <div class="flex items-center gap-6">
        <div class="flex items-center gap-2.5">
          <div class="w-7 h-7 rounded-md bg-stone-100 text-stone-900 flex items-center justify-center font-bold text-xs tracking-tighter font-mono shadow-sm">
            PS
          </div>
          <div class="flex items-baseline gap-2">
            <span class="text-sm font-semibold tracking-tight text-stone-100">PonySentry</span>
            <span class="text-[10px] font-mono text-stone-500 uppercase tracking-wider">Console</span>
          </div>
        </div>

        <!-- 视图切换 -->
        <Tabs
          v-if="!authorizeRoute.active"
          v-model="currentView"
          :items="[
            { label: 'Issues', value: 'issues' },
            { label: '需求池', value: 'requirements' },
            { label: '工作区', value: 'workspaces' }
          ]"
        />
      </div>

      <div class="flex items-center gap-2.5">
        <!-- 网关状态 -->
        <span
          data-testid="gateway-status"
          :data-state="gatewayState"
          class="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-[11px] font-mono border transition-colors"
          :class="gatewayBadgeClass(gatewayState)"
        >
          <span
            class="w-1.5 h-1.5 rounded-full"
            :class="[gatewayDotClass(gatewayState), { 'animate-pulse': gatewayState === 'checking' }]"
          ></span>
          {{ gatewayStateText }}
        </span>

        <Button
          variant="secondary"
          size="sm"
          @click="refreshAll"
          title="快捷键: R"
          :disabled="authRequired || authChecking"
        >
          <RefreshCw class="w-3.5 h-3.5 text-stone-400" :class="{ 'animate-spin': isRefreshing }" />
          <span>刷新</span>
        </Button>
        <Button
          v-if="!authRequired && !authChecking"
          variant="ghost"
          size="sm"
          @click="logout"
          data-testid="logout-button"
          title="注销当前控制台会话"
        >退出</Button>
      </div>
    </header>

    <!-- 主视口 -->
    <main class="flex-1 max-w-7xl w-full mx-auto p-5 space-y-4">
      <!-- 错误横幅 -->
      <div
        v-show="showLoadError"
        data-testid="load-error"
        role="alert"
        class="flex items-center justify-between gap-3 bg-red-950/40 border border-red-900/60 text-red-200 rounded-lg px-3.5 py-2.5 text-xs shadow-sm"
      >
        <div class="flex items-center gap-2 min-w-0">
          <AlertTriangle class="w-4 h-4 text-red-400 shrink-0" />
          <span>数据加载失败</span>
          <span
            v-if="loadErrorDetail"
            data-testid="load-error-detail"
            class="text-red-300/80 truncate"
          >{{ loadErrorDetail }}</span>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <Button variant="destructive" size="sm" @click="refreshAll">重试</Button>
          <button @click="dismissLoadError" aria-label="关闭" class="text-stone-400 hover:text-stone-200 text-sm leading-none px-1">
            &times;
          </button>
        </div>
      </div>

      <!-- 视图 0：Agent 设备授权确认 (/authorize) -->
      <AuthorizeView
        v-if="authorizeRoute.active"
        :api-fetch-json="apiFetchJson"
        :user-code="authorizeRoute.code"
        :session-origin="sessionOrigin"
        :format-date="formatDate"
        @done="exitAuthorizeRoute"
        @require-manual-login="triggerManualLogin"
      />

      <!-- 视图 1：Issues -->
      <section v-else-if="currentView === 'issues'" class="space-y-4">
        <!-- KPI 卡片组 -->
        <div class="grid grid-cols-2 md:grid-cols-4 gap-3">
          <Card
            @click="filterStatus = 'attention'"
            @keydown.enter.prevent="filterStatus = 'attention'"
            @keydown.space.prevent="filterStatus = 'attention'"
            tabindex="0"
            role="button"
            class="p-3.5 cursor-pointer transition-all border-0 bg-stone-900/95 hover:bg-stone-850 shadow-sm"
            :class="{ 'ring-2 ring-stone-400 bg-stone-850': filterStatus === 'attention' }"
          >
            <div class="text-[11px] font-mono uppercase tracking-wider font-semibold text-stone-200">需关注</div>
            <div class="mt-2 flex items-baseline justify-between">
              <span class="text-2xl font-mono font-bold text-white tracking-tight">{{ attentionCount }}</span>
              <span class="text-[11px] font-mono text-stone-300">待处理/处理中/复现</span>
            </div>
          </Card>

          <Card
            @click="filterStatus = 'unresolved'"
            @keydown.enter.prevent="filterStatus = 'unresolved'"
            @keydown.space.prevent="filterStatus = 'unresolved'"
            tabindex="0"
            role="button"
            class="p-3.5 cursor-pointer transition-all border-0 bg-rose-950/90 hover:bg-rose-950 shadow-sm"
            :class="{ 'ring-2 ring-rose-400 bg-rose-950': filterStatus === 'unresolved' }"
          >
            <div class="text-[11px] font-mono uppercase tracking-wider font-semibold text-rose-200">待处理</div>
            <div class="mt-2 flex items-baseline justify-between">
              <span class="text-2xl font-mono font-bold text-white tracking-tight">{{ unresolvedCount }}</span>
              <span class="text-[11px] font-mono text-rose-300">Unresolved</span>
            </div>
          </Card>

          <Card
            @click="filterStatus = 'in_progress'"
            @keydown.enter.prevent="filterStatus = 'in_progress'"
            @keydown.space.prevent="filterStatus = 'in_progress'"
            tabindex="0"
            role="button"
            class="p-3.5 cursor-pointer transition-all border-0 bg-amber-950/90 hover:bg-amber-950 shadow-sm"
            :class="{ 'ring-2 ring-amber-400 bg-amber-950': filterStatus === 'in_progress' }"
          >
            <div class="text-[11px] font-mono uppercase tracking-wider font-semibold text-amber-200">处理中</div>
            <div class="mt-2 flex items-baseline justify-between">
              <span class="text-2xl font-mono font-bold text-white tracking-tight">{{ inProgressCount }}</span>
              <span class="text-[11px] font-mono text-amber-300">In Progress</span>
            </div>
          </Card>

          <Card
            @click="filterStatus = 'resolved'"
            @keydown.enter.prevent="filterStatus = 'resolved'"
            @keydown.space.prevent="filterStatus = 'resolved'"
            tabindex="0"
            role="button"
            class="p-3.5 cursor-pointer transition-all border-0 bg-emerald-950/90 hover:bg-emerald-950 shadow-sm"
            :class="{ 'ring-2 ring-emerald-400 bg-emerald-950': filterStatus === 'resolved' }"
          >
            <div class="text-[11px] font-mono uppercase tracking-wider font-semibold text-emerald-200">已解决</div>
            <div class="mt-2 flex items-baseline justify-between">
              <span class="text-2xl font-mono font-bold text-white tracking-tight">{{ resolvedCount }}</span>
              <span class="text-[11px] font-mono text-emerald-300">Resolved</span>
            </div>
          </Card>
        </div>

        <!-- 过滤栏 -->
        <Card class="p-2.5 flex flex-wrap items-center justify-between gap-3">
          <div class="flex flex-wrap items-center gap-2 flex-1 max-w-3xl">
            <div class="relative flex-1 min-w-[220px]">
              <Search class="absolute left-2.5 top-1/2 -translate-y-1/2 w-3.5 h-3.5 text-stone-500 pointer-events-none" />
              <Input
                v-model="searchKeyword"
                placeholder="搜索标题、路径、指纹..."
                class="pl-8 pr-7"
              />
              <button
                v-if="searchKeyword"
                @click="searchKeyword = ''"
                class="absolute right-2 top-1/2 -translate-y-1/2 text-stone-400 hover:text-stone-200 text-xs"
              >&times;</button>
            </div>

            <Select v-model="filterStatus" aria-label="Issue 状态筛选">
              <option value="attention">需关注 (默认)</option>
              <option value="unresolved">待处理</option>
              <option value="in_progress">处理中</option>
              <option value="regression">复现</option>
              <option value="resolved">已解决</option>
              <option value="ignored">已忽略</option>
              <option value="">全部状态</option>
            </Select>

            <Select v-model="filterPlatform" aria-label="Issue 平台筛选" @change="fetchIssues">
              <option value="">全部平台</option>
              <option value="rust">Rust</option>
              <option value="tauri">Tauri</option>
              <option value="vue">Vue</option>
              <option value="python">FastAPI</option>
            </Select>

            <Select v-model="filterProject" aria-label="Issue 项目筛选" @change="fetchIssues">
              <option value="">全部项目</option>
              <option v-for="p in projects" :key="p" :value="p">{{ p }}</option>
            </Select>

            <Select v-model="filterEnvironment" aria-label="Issue 环境筛选" @change="fetchIssues">
              <option value="">全部环境</option>
              <option value="dev">dev</option>
              <option value="development">development</option>
              <option value="preprod">preprod</option>
              <option value="production">production</option>
              <option value="unknown">unknown</option>
            </Select>

            <Select v-model="filterLevel" aria-label="Issue 等级筛选">
              <option value="">全部等级</option>
              <option value="fatal">fatal</option>
              <option value="error">error</option>
              <option value="warning">warning</option>
              <option value="info">info</option>
            </Select>
          </div>

          <div class="text-xs text-stone-400 font-mono">
            <span>匹配: </span>
            <span class="text-stone-200 font-semibold">{{ filteredIssues.length }}</span>
          </div>
        </Card>

        <!-- 数据表格 -->
        <Card class="overflow-hidden">
          <div class="overflow-x-auto">
            <table class="w-full text-left border-collapse table-fixed">
              <thead>
                <tr class="border-b border-stone-800 text-stone-400 text-[11px] font-mono uppercase bg-stone-900/60">
                  <th class="py-2.5 px-3.5 w-[32%]">Issue / Culprit</th>
                  <th class="py-2.5 px-3.5 w-[9%]">平台</th>
                  <th class="py-2.5 px-3.5 w-[9%]">环境</th>
                  <th class="py-2.5 px-3.5 w-[8%]">等级</th>
                  <th class="py-2.5 px-3.5 w-[11%]">项目</th>
                  <th class="py-2.5 px-3.5 w-[10%]">状态</th>
                  <th class="py-2.5 px-3.5 w-[7%] text-center">频次</th>
                  <th class="py-2.5 px-3.5 w-[11%]">指派</th>
                  <th class="py-2.5 px-3.5 w-[12%] text-right">时间</th>
                </tr>
              </thead>
              <tbody class="divide-y divide-stone-800/60 text-xs">
                <!-- 骨架屏 -->
                <template v-if="initialLoading && issues.length === 0">
                  <tr v-for="n in 5" :key="'issue-skel-' + n">
                    <td colspan="9" class="py-3 px-3.5">
                      <Skeleton class="h-3.5 w-3/5 mb-1.5" />
                      <Skeleton class="h-3 w-2/5" />
                    </td>
                  </tr>
                </template>
                <!-- 空态 -->
                <tr v-else-if="filteredIssues.length === 0">
                  <td colspan="9" class="py-12 text-center text-stone-500 font-mono">
                    {{ showLoadError ? '数据加载失败' : '无匹配记录' }}
                  </td>
                </tr>
                <!-- 数据行 -->
                <tr
                  v-for="issue in filteredIssues"
                  :key="issue.id"
                  class="hover:bg-stone-800/30 transition cursor-pointer select-none"
                  tabindex="0"
                  role="button"
                  @click="selectIssue(issue, $event)"
                  @keydown.enter.prevent="selectIssue(issue, $event)"
                  @keydown.space.prevent="selectIssue(issue, $event)"
                >
                  <td class="py-2.5 px-3.5 overflow-hidden max-w-0">
                    <div class="font-medium text-stone-200 truncate hover:text-stone-100" :title="issue.title">
                      {{ issue.title }}
                    </div>
                    <div class="text-[11px] text-stone-500 truncate mt-0.5 font-mono">
                      {{ issue.culprit || '未指定代码栈' }}
                    </div>
                  </td>
                  <td class="py-2.5 px-3.5 truncate">
                    <Badge variant="outline">{{ issue.platform }}</Badge>
                  </td>
                  <td class="py-2.5 px-3.5 truncate">
                    <Badge :variant="environmentBadgeVariant(issue.environment)" data-testid="issue-environment">
                      {{ issue.environment || 'unknown' }}
                    </Badge>
                  </td>
                  <td class="py-2.5 px-3.5 truncate">
                    <Badge :variant="levelBadgeVariant(issue.level)" data-testid="issue-level">
                      {{ issue.level || 'error' }}
                    </Badge>
                  </td>
                  <td class="py-2.5 px-3.5 truncate font-mono text-stone-300">
                    {{ issue.project || '-' }}
                  </td>
                  <td class="py-2.5 px-3.5 truncate">
                    <Badge :variant="statusBadgeVariant(issue.status)">
                      {{ formatStatusText(issue.status) }}
                    </Badge>
                  </td>
                  <td class="py-2.5 px-3.5 text-center font-mono font-medium text-stone-200">
                    {{ issue.count }}
                  </td>
                  <td class="py-2.5 px-3.5 font-mono text-[11px] truncate">
                    <span v-if="issue.assigned_to" class="text-stone-300 bg-stone-800/80 px-1.5 py-0.5 rounded border border-stone-700/60">
                      {{ issue.assigned_to }}
                    </span>
                    <span v-else class="text-stone-600">-</span>
                  </td>
                  <td class="py-2.5 px-3.5 text-right font-mono text-stone-500">
                    <span data-testid="rel-time" :title="absTimeISO(issue.last_seen_at)">{{ relTime(issue.last_seen_at) }}</span>
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </Card>

        <!-- Issue 详情抽屉 -->
        <AnimatePresence>
          <div
            v-if="selected"
            class="fixed inset-0 bg-black/70 backdrop-blur-xs flex justify-end z-50"
            @click.self="closeIssueDrawer"
          >
            <motion.div
              :initial="{ x: '100%', opacity: 0.8 }"
              :animate="{ x: 0, opacity: 1 }"
              :exit="{ x: '100%', opacity: 0.8 }"
              :transition="{ duration: 0.18, ease: 'easeOut' }"
              role="dialog"
              aria-modal="true"
              aria-label="Issue 详情"
              tabindex="-1"
              class="w-full max-w-2xl bg-[#110f0e] border-l border-stone-800 h-full p-5 flex flex-col shadow-2xl overflow-hidden"
            >
              <!-- 头部 -->
              <div class="flex items-start justify-between border-b border-stone-800/80 pb-3.5 shrink-0">
                <div class="space-y-1.5">
                  <div class="flex items-center gap-2">
                    <Badge :variant="statusBadgeVariant(selected.status)">
                      {{ formatStatusText(selected.status) }}
                    </Badge>
                    <Badge variant="outline">{{ selected.platform }}</Badge>
                    <Badge :variant="environmentBadgeVariant(selected.environment)" data-testid="drawer-environment">
                      {{ selected.environment || 'unknown' }}
                    </Badge>
                    <Badge :variant="levelBadgeVariant(selected.level)" data-testid="drawer-level">
                      {{ selected.level || 'error' }}
                    </Badge>
                    <Badge v-if="selected.project" variant="neutral">{{ selected.project }}</Badge>
                  </div>
                  <h2 class="text-sm font-semibold text-stone-100 break-all leading-snug">{{ selected.title }}</h2>
                  <div class="flex items-center gap-2 text-[11px] font-mono text-stone-400">
                    <span>指纹: <code class="text-stone-300">{{ selected.fingerprint }}</code></span>
                    <Button variant="ghost" size="sm" class="h-5 px-1.5 text-[10px]" @click="copyText(selected.fingerprint, '指纹')">
                      <Copy class="w-2.5 h-2.5" />
                      <span>{{ copySuccess === '指纹' ? '已复制' : '复制' }}</span>
                    </Button>
                  </div>
                </div>
                <Button variant="ghost" size="icon" @click="closeIssueDrawer" title="Esc">
                  <X class="w-4 h-4" />
                </Button>
              </div>

              <!-- 状态流转操作 -->
              <div class="flex items-center justify-between bg-stone-900/40 px-3 py-2 border-b border-stone-800/80 shrink-0 text-xs">
                <span class="text-stone-400 font-mono text-[11px]">标记状态:</span>
                <div class="flex items-center gap-1.5">
                  <Button
                    variant="outline"
                    size="sm"
                    :disabled="selected.status === 'unresolved'"
                    @click="updateStatus(selected.id, 'unresolved')"
                    :class="{ 'bg-rose-950/50 border-rose-800 text-rose-300': selected.status === 'unresolved' }"
                  >待处理</Button>
                  <Button
                    variant="outline"
                    size="sm"
                    :disabled="selected.status === 'in_progress'"
                    @click="updateStatus(selected.id, 'in_progress')"
                    :class="{ 'bg-amber-950/50 border-amber-800 text-amber-300': selected.status === 'in_progress' }"
                  >处理中</Button>
                  <Button
                    variant="outline"
                    size="sm"
                    :disabled="selected.status === 'resolved'"
                    @click="updateStatus(selected.id, 'resolved')"
                    :class="{ 'bg-emerald-950/50 border-emerald-800 text-emerald-300': selected.status === 'resolved' }"
                  >已解决</Button>
                  <Button
                    variant="outline"
                    size="sm"
                    :disabled="selected.status === 'ignored'"
                    @click="updateStatus(selected.id, 'ignored')"
                    :class="{ 'bg-stone-800 border-stone-700 text-stone-300': selected.status === 'ignored' }"
                  >忽略</Button>
                </div>
              </div>

              <!-- 主内容 -->
              <div class="space-y-4 flex-1 flex flex-col min-h-0 pt-3.5">
                <!-- Culprit -->
                <div class="shrink-0 space-y-1.5">
                  <div class="flex items-center justify-between text-[11px] font-mono text-stone-400">
                    <span>出错栈 Culprit</span>
                    <button
                      v-if="selected.culprit"
                      @click="copyText(selected.culprit, 'Culprit')"
                      class="text-stone-400 hover:text-stone-200 text-[10px]"
                    >
                      {{ copySuccess === 'Culprit' ? '已复制' : '复制栈' }}
                    </button>
                  </div>
                  <pre class="font-mono text-xs leading-relaxed text-stone-300 break-all select-all bg-stone-900/60 p-2.5 rounded border border-stone-800/80 whitespace-pre-wrap">{{ selected.culprit || '未获取到栈位置' }}</pre>
                </div>

                <!-- 元数据 -->
                <div class="grid grid-cols-4 gap-2 bg-stone-900/40 p-2.5 rounded border border-stone-800/80 shrink-0 text-xs font-mono">
                  <div>
                    <span class="text-stone-500 text-[10px] block">首次发生</span>
                    <span class="text-stone-300 text-[11px]">{{ formatDate(selected.first_seen_at) }}</span>
                  </div>
                  <div>
                    <span class="text-stone-500 text-[10px] block">累计频次</span>
                    <span class="text-stone-100 font-semibold text-sm">{{ selected.count }}</span>
                  </div>
                  <div>
                    <span class="text-stone-500 text-[10px] block">版本</span>
                    <span class="text-stone-300 text-[11px] truncate block">{{ selected.last_release || '-' }}</span>
                  </div>
                  <div>
                    <span class="text-stone-500 text-[10px] block">指派 / 认领</span>
                    <span class="text-stone-300 text-[11px] truncate block">{{ selected.claimed_by || selected.assigned_to || '-' }}</span>
                  </div>
                </div>

                <!-- Agent 修复与租约信息 -->
                <div
                  v-if="selected.claimed_by || selected.resolution_note || selected.resolution_pr_url"
                  class="bg-stone-900/50 border border-stone-800/80 rounded p-2.5 shrink-0 text-xs space-y-1.5"
                >
                  <div v-if="selected.claimed_by" class="flex flex-wrap items-center gap-3 font-mono text-[11px] text-amber-300">
                    <span>租约持有者: {{ selected.claimed_by }}</span>
                    <span v-if="selected.lease_expires_at" class="text-stone-400">
                      过期时间: {{ formatDate(selected.lease_expires_at) }}
                    </span>
                  </div>
                  <div v-if="selected.resolution_note" class="text-stone-200 whitespace-pre-wrap break-words">
                    <span class="text-[10px] font-mono text-stone-400 block">修复说明</span>
                    {{ selected.resolution_note }}
                  </div>
                  <div v-if="isSafeHttpUrl(selected.resolution_pr_url)" class="flex items-center gap-2 font-mono text-[11px]">
                    <span class="text-stone-400">修复 PR:</span>
                    <a
                      :href="selected.resolution_pr_url"
                      target="_blank"
                      rel="noopener noreferrer"
                      class="text-sky-400 hover:underline truncate"
                    >{{ selected.resolution_pr_url }}</a>
                  </div>
                </div>

                <!-- 事件列表 -->
                <div class="flex-1 flex flex-col min-h-0">
                  <div class="flex items-baseline justify-between mb-1.5 shrink-0 text-[11px] font-mono text-stone-400">
                    <span>事件记录 ({{ selectedEvents.length }})</span>
                    <span class="text-stone-500">已脱敏</span>
                  </div>
                  <div class="flex-1 overflow-y-auto no-scrollbar space-y-3 pr-0.5">
                    <p v-if="selectedEvents.length === 0" class="py-6 text-center text-xs font-mono text-stone-500">
                      {{ selectedEventsError ? '事件加载失败' : '暂无事件明细' }}
                    </p>
                    <article
                      v-for="ev in selectedEvents"
                      :key="ev.id"
                      class="bg-stone-900/50 p-3 rounded border border-stone-800/80 space-y-2 text-xs"
                    >
                      <div class="flex justify-between items-baseline font-mono text-stone-400 text-[11px] border-b border-stone-800/60 pb-1">
                        <span class="text-stone-300 font-semibold">#{{ ev.id }}</span>
                        <span>{{ formatDate(ev.created_at) }}</span>
                      </div>

                      <div v-if="ev.payload && ev.payload.breadcrumbs && ev.payload.breadcrumbs.length" class="space-y-1">
                        <span class="text-[10px] font-mono uppercase text-stone-500">Breadcrumbs:</span>
                        <div class="bg-stone-950/70 p-2 rounded border border-stone-800/60 space-y-0.5 font-mono text-[11px] max-h-28 overflow-y-auto no-scrollbar">
                          <div
                            v-for="(b, idx) in ev.payload.breadcrumbs"
                            :key="idx"
                            class="flex items-baseline gap-1.5 text-stone-300"
                          >
                            <span class="text-stone-600">{{ idx + 1 }}.</span>
                            <span class="text-stone-400">[{{ b.category || 'log' }}]</span>
                            <span class="truncate">{{ breadcrumbSummary(b) }}</span>
                          </div>
                        </div>
                      </div>

                      <div>
                        <span class="text-[10px] font-mono uppercase text-stone-500">Payload:</span>
                        <pre class="bg-stone-950/70 p-2 rounded border border-stone-800/60 font-mono text-[11px] text-stone-300 whitespace-pre-wrap break-all max-h-44 overflow-y-auto no-scrollbar">{{ getPayloadPreview(ev.payload).text }}</pre>
                        <div v-if="getPayloadPreview(ev.payload).truncated" class="mt-1 font-mono text-[10px] text-amber-400">
                          已截断：仅渲染前 {{ PAYLOAD_PREVIEW_LIMIT / 1024 }}KB（原始 {{ getPayloadPreview(ev.payload).total }} 字符）
                        </div>
                      </div>
                    </article>
                  </div>
                </div>
              </div>

              <div class="pt-3 border-t border-stone-800/80 flex items-center justify-between gap-2 shrink-0">
                <div class="flex items-center gap-2">
                  <Button
                    variant="accent"
                    size="sm"
                    :disabled="promotePending"
                    @click="promoteSelectedIssue"
                  >{{ promotePending ? '转化中…' : '转为需求' }}</Button>
                  <span v-if="promoteError" class="text-xs text-red-300">{{ promoteError }}</span>
                </div>
                <Button variant="secondary" size="sm" @click="closeIssueDrawer">关闭</Button>
              </div>
            </motion.div>
          </div>
        </AnimatePresence>
      </section>

      <!-- 视图 2：需求池 -->
      <RequirementsView
        v-if="!authRequired && currentView === 'requirements'"
        ref="requirementsViewRef"
        :api-fetch-json="apiFetchJson"
        :workspaces="workspaces"
        v-model:active-workspace="activeWorkspace"
        :format-date="formatDate"
        :focus-requirement-id="focusRequirementId"
        @clear-focus-requirement="focusRequirementId = ''"
      />

      <!-- 视图 3：项目工作区与 Token 管理 -->
      <WorkspacesView
        v-if="!authRequired && currentView === 'workspaces'"
        :api-fetch-json="apiFetchJson"
        :workspaces="workspaces"
        :format-date="formatDate"
        @refresh-workspaces="fetchWorkspaces"
        @open-requirements="openWorkspaceRequirements"
      />
    </main>
  </div>
</template>

<script setup>
import { ref, computed, onMounted, onUnmounted, nextTick } from 'vue'
import { motion, AnimatePresence } from 'motion-v'
import { RefreshCw, Search, X, Copy, AlertTriangle } from '@lucide/vue'

import Button from '@/components/ui/Button.vue'
import Badge from '@/components/ui/Badge.vue'
import Card from '@/components/ui/Card.vue'
import Input from '@/components/ui/Input.vue'
import Select from '@/components/ui/Select.vue'
import Tabs from '@/components/ui/Tabs.vue'
import Skeleton from '@/components/ui/Skeleton.vue'
import RequirementsView from '@/components/RequirementsView.vue'
import WorkspacesView from '@/components/WorkspacesView.vue'
import AuthorizeView from '@/components/AuthorizeView.vue'
import { classifyLoadFailure, loadFailureDetail } from '@/lib/loadError'
import { isSafeHttpUrl, normalizeListPayload } from '@/lib/safeUrl'
import { API_TIMEOUT_MS } from '@/lib/apiTimeout'

const currentView = ref('issues')

function parseAuthorizeHash() {
  const hash = window.location.hash || ''
  if (!hash.startsWith('#/authorize')) {
    return { active: false, code: '' }
  }
  const qIdx = hash.indexOf('?')
  const params = new URLSearchParams(qIdx >= 0 ? hash.slice(qIdx + 1) : '')
  return { active: true, code: (params.get('code') || '').trim().toUpperCase() }
}

const authorizeRoute = ref(parseAuthorizeHash())
const syncHashRoute = () => {
  authorizeRoute.value = parseAuthorizeHash()
}
const exitAuthorizeRoute = () => {
  if (window.location.hash) {
    window.location.hash = ''
  }
  authorizeRoute.value = { active: false, code: '' }
}
const triggerManualLogin = () => {
  logout()
}

const issues = ref([])
const projects = ref([])
const workspaces = ref([])
const activeWorkspace = ref('')
const focusRequirementId = ref('')
const requirementsViewRef = ref(null)
const promotePending = ref(false)
const promoteError = ref('')
const selected = ref(null)
const selectedEvents = ref([])
const selectedEventsError = ref(false)
let currentIssueEventsController = null
let currentIssueEventsReqId = 0
const filterStatus = ref('attention')
const filterPlatform = ref('')
const filterProject = ref('')
// 多环境维度筛选（服务端支持 ?environment=，等级为客户端过滤）
const filterEnvironment = ref('')
const filterLevel = ref('')
const searchKeyword = ref('')
const isRefreshing = ref(false)
const copySuccess = ref(null)

const initialLoading = ref(true)
const authChecking = ref(true)
const authRequired = ref(false)
const sessionCsrf = ref('')
const sessionExpiresAt = ref('')
const sessionOrigin = ref('')
const loginToken = ref('')
const loginError = ref('')
const loginPending = ref(false)
const loadFailures = ref({})
const showLoadError = computed(() => !authRequired.value && Object.keys(loadFailures.value).length > 0)
const loadErrorDetail = computed(() => loadFailureDetail(loadFailures.value))
const recordLoadFailure = (source, error) => {
  loadFailures.value = { ...loadFailures.value, [source]: classifyLoadFailure(error) }
}
const clearLoadFailure = (source) => {
  if (!(source in loadFailures.value)) return
  const next = { ...loadFailures.value }
  delete next[source]
  loadFailures.value = next
}
const dismissLoadError = () => {
  loadFailures.value = {}
}

const gatewayState = ref('checking')
const gatewayStateText = computed(() => {
  if (gatewayState.value === 'ready') return '就绪'
  if (gatewayState.value === 'degraded') return '异常'
  return '探测中'
})
// 控制台只持有服务端签发的短期会话：Cookie 由浏览器自动携带（HttpOnly），
// CSRF token 仅保存在当前页面内存中，不写 localStorage，也不进入构建产物。
const sessionHeaders = (method = 'GET') => {
  const upper = String(method || 'GET').toUpperCase()
  if (!['GET', 'HEAD', 'OPTIONS'].includes(upper) && sessionCsrf.value) {
    return { 'x-csrf-token': sessionCsrf.value }
  }
  return {}
}

const environmentBadgeVariant = (environment) => {
  switch (environment) {
    case 'production': return 'danger'
    case 'preprod': return 'warning'
    case 'dev':
    case 'development': return 'info'
    default: return 'neutral'
  }
}

const levelBadgeVariant = (level) => {
  switch (level) {
    case 'fatal':
    case 'error': return 'danger'
    case 'warning': return 'warning'
    case 'info': return 'info'
    default: return 'outline'
  }
}

const gatewayBadgeClass = (state) => {
  switch (state) {
    case 'ready':
      return 'bg-emerald-950/40 text-emerald-400 border-emerald-900/50'
    case 'degraded':
      return 'bg-rose-950/40 text-rose-400 border-rose-900/50'
    default:
      return 'bg-stone-900/60 text-stone-400 border-stone-800'
  }
}
const gatewayDotClass = (state) => {
  switch (state) {
    case 'ready': return 'bg-emerald-400'
    case 'degraded': return 'bg-rose-400'
    default: return 'bg-stone-400'
  }
}

const nowRef = ref(Date.now())
let relTimeTimer = null

const relTime = (isoStr) => {
  if (!isoStr) return '-'
  const d = new Date(isoStr)
  if (Number.isNaN(d.getTime())) return '-'
  const diffSec = Math.max(0, Math.floor((nowRef.value - d.getTime()) / 1000))
  if (diffSec < 60) return '0分钟前'
  const min = Math.floor(diffSec / 60)
  if (min < 1440) return `${min}分钟前`
  return `${Math.floor(min / 1440)}天前`
}

const absTimeISO = (isoStr) => {
  if (!isoStr) return ''
  const d = new Date(isoStr)
  return Number.isNaN(d.getTime()) ? isoStr : d.toISOString()
}

const allControllers = new Set()
const refreshControllers = new Set()

async function apiFetchJson(url, options = {}) {
  const { timeoutMs = API_TIMEOUT_MS, refreshScope = false, signal: externalSignal, ...fetchOptions } = options
  const controller = new AbortController()
  let timedOut = false
  allControllers.add(controller)
  if (refreshScope) refreshControllers.add(controller)

  let onExternalAbort = null
  if (externalSignal) {
    if (externalSignal.aborted) {
      controller.abort()
    } else {
      onExternalAbort = () => controller.abort()
      externalSignal.addEventListener('abort', onExternalAbort, { once: true })
    }
  }

  const timeoutId = setTimeout(() => {
    timedOut = true
    controller.abort()
  }, timeoutMs)
  try {
    const response = await fetch(url, {
      ...fetchOptions,
      credentials: 'same-origin',
      headers: { ...sessionHeaders(fetchOptions.method), ...(fetchOptions.headers || {}) },
      signal: controller.signal,
    })
    if (response.status === 401) {
      markAuthRequired()
    }
    if (!response.ok) {
      const err = new Error(`HTTP ${response.status}`)
      err.name = response.status === 401 || response.status === 403 ? 'AuthError' : 'HttpError'
      err.status = response.status
      throw err
    }
    return await response.json()
  } catch (e) {
    if (e && e.name === 'AbortError') {
      if (timedOut) {
        const err = new Error('请求超时')
        err.name = 'TimeoutError'
        throw err
      }
      const err = new Error('请求已取消')
      err.name = 'AbortError'
      throw err
    }
    throw e
  } finally {
    clearTimeout(timeoutId)
    if (externalSignal && onExternalAbort) {
      externalSignal.removeEventListener('abort', onExternalAbort)
    }
    allControllers.delete(controller)
    refreshControllers.delete(controller)
  }
}

function abortRefreshFetches() {
  refreshControllers.forEach((c) => c.abort())
  refreshControllers.clear()
}

function abortAllControllers() {
  allControllers.forEach((c) => c.abort())
  allControllers.clear()
  refreshControllers.clear()
}

function focusLoginInput() {
  nextTick(() => {
    const input = document.querySelector('[data-testid="login-token"]')
    if (input) input.focus()
  })
}

function markAuthRequired() {
  authRequired.value = true
  sessionCsrf.value = ''
  sessionExpiresAt.value = ''
  sessionOrigin.value = ''
  loadFailures.value = {}
  focusLoginInput()
}

function applySession(payload) {
  sessionCsrf.value = payload?.csrf_token || ''
  sessionExpiresAt.value = payload?.expires_at || ''
  sessionOrigin.value = payload?.session_origin || ''
  authRequired.value = false
}

async function loadSession() {
  authChecking.value = true
  try {
    const response = await fetch('/api/v1/auth/session', {
      credentials: 'same-origin',
      headers: { Accept: 'application/json' },
    })
    if (response.ok) {
      applySession(await response.json())
      loginError.value = ''
      return true
    }
    markAuthRequired()
    if (response.status === 503) {
      loginError.value = '服务端未配置 ADMIN_TOKEN，无法创建控制台会话'
    } else if (response.status !== 401) {
      loginError.value = `会话检查失败（HTTP ${response.status}）`
    }
    return false
  } catch (e) {
    markAuthRequired()
    loginError.value = '无法连接服务端，请检查网络后重试'
    console.error('控制台会话检查失败', e)
    return false
  } finally {
    authChecking.value = false
  }
}

async function login() {
  const token = loginToken.value.trim()
  if (!token || loginPending.value) return
  loginPending.value = true
  loginError.value = ''
  try {
    const response = await fetch('/api/v1/auth/session', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ token }),
    })
    if (!response.ok) {
      if (response.status === 401) {
        loginError.value = '令牌无效，请检查 ADMIN_TOKEN'
      } else if (response.status === 429) {
        loginError.value = '登录尝试过于频繁，请稍后再试'
      } else if (response.status === 503) {
        loginError.value = '服务端未配置 ADMIN_TOKEN'
      } else {
        loginError.value = `登录失败（HTTP ${response.status}）`
      }
      return
    }
    applySession(await response.json())
    loginToken.value = ''
    loadFailures.value = {}
    initialLoading.value = true
    await refreshAll()
  } catch (e) {
    loginError.value = '登录请求失败，请检查网络后重试'
    console.error('控制台登录失败', e)
  } finally {
    loginPending.value = false
    if (authRequired.value) focusLoginInput()
  }
}

async function logout() {
  try {
    await fetch('/api/v1/auth/session', {
      method: 'DELETE',
      credentials: 'same-origin',
    })
  } catch (e) {
    console.error('控制台注销请求失败', e)
  }
  if (selected.value) closeIssueDrawer()
  issues.value = []
  projects.value = []
  workspaces.value = []
  activeWorkspace.value = ''
  focusRequirementId.value = ''
  initialLoading.value = true
  loginToken.value = ''
  loginError.value = ''
  markAuthRequired()
}

let healthTimer = null
let healthController = null
let checkingDebounceTimer = null

async function checkHealth() {
  if (checkingDebounceTimer) {
    clearTimeout(checkingDebounceTimer)
    checkingDebounceTimer = null
  }
  checkingDebounceTimer = setTimeout(() => {
    gatewayState.value = 'checking'
  }, 250)

  if (healthController) healthController.abort()
  healthController = new AbortController()
  const timeoutId = setTimeout(() => healthController.abort(), API_TIMEOUT_MS)
  try {
    const res = await fetch('/healthz', { signal: healthController.signal })
    // /healthz 返回 JSON {status, db}；DB 不通时服务端给 503 + db=down
    const health = res.ok ? await res.json().catch(() => ({})) : {}
    gatewayState.value = res.ok && health.db !== 'down' ? 'ready' : 'degraded'
  } catch {
    gatewayState.value = 'degraded'
  } finally {
    clearTimeout(timeoutId)
    if (checkingDebounceTimer) {
      clearTimeout(checkingDebounceTimer)
      checkingDebounceTimer = null
    }
    healthController = null
  }
}

// 结构化字段渲染为文本：字符串原样返回，对象/数组走 JSON，绝不产出 "undefined"（事件 payload 兜底）
const stringifySpanValue = (value) => {
  if (value === null || value === undefined) return ''
  if (typeof value === 'string') return value
  try {
    const serialized = JSON.stringify(value, null, 2)
    return typeof serialized === 'string' ? serialized : String(value)
  } catch {
    return String(value)
  }
}

// ---- F8 payload 预览上限：大会话 payload 只渲染前 20KB，避免拆解数 MB 对象 ----
const PAYLOAD_PREVIEW_LIMIT = 20 * 1024
// 按 payload 对象身份缓存结果：30s relTime 定时器触发的重渲染不会重复 stringify
const payloadPreviewCache = new WeakMap()

const getPayloadPreview = (payload) => {
  if (payload === null || payload === undefined) return { text: '', truncated: false, total: 0 }
  const isObject = typeof payload === 'object'
  if (isObject) {
    const cached = payloadPreviewCache.get(payload)
    if (cached) return cached
  }
  let text = ''
  try {
    const serialized = JSON.stringify(payload, null, 2)
    text = typeof serialized === 'string' ? serialized : String(payload)
  } catch {
    text = stringifySpanValue(payload)
  }
  const preview = text.length > PAYLOAD_PREVIEW_LIMIT
    ? { text: text.slice(0, PAYLOAD_PREVIEW_LIMIT), truncated: true, total: text.length }
    : { text, truncated: false, total: text.length }
  if (isObject) payloadPreviewCache.set(payload, preview)
  return preview
}

// F8 同类收口：事件面板面包屑的 data 兜底文案同样受 20KB 上限约束，单行展示再压到 512 字符
const BREADCRUMB_SUMMARY_LIMIT = 512
const breadcrumbSummary = (breadcrumb) => {
  if (!breadcrumb || typeof breadcrumb !== 'object') return ''
  if (breadcrumb.message) return String(breadcrumb.message)
  const preview = getPayloadPreview(breadcrumb.data ?? {})
  const flatText = preview.text.replace(/\s+/g, ' ').trim()
  if (preview.truncated || flatText.length > BREADCRUMB_SUMMARY_LIMIT) {
    return `${flatText.slice(0, BREADCRUMB_SUMMARY_LIMIT)}…（已截断）`
  }
  return flatText
}

const unresolvedCount = computed(() => issues.value.filter(i => i.status === 'unresolved').length)
const inProgressCount = computed(() => issues.value.filter(i => i.status === 'in_progress').length)
const resolvedCount = computed(() => issues.value.filter(i => i.status === 'resolved').length)
const attentionCount = computed(() => issues.value.filter(i => i.status === 'unresolved' || i.status === 'in_progress' || i.status === 'regression').length)

const filteredIssues = computed(() => {
  let list = issues.value

  if (filterStatus.value === 'attention') {
    list = list.filter(i => i.status === 'unresolved' || i.status === 'in_progress' || i.status === 'regression')
  } else if (filterStatus.value) {
    list = list.filter(i => i.status === filterStatus.value)
  }

  if (filterPlatform.value) {
    list = list.filter(i => i.platform === filterPlatform.value)
  }
  if (filterProject.value) {
    list = list.filter(i => i.project === filterProject.value)
  }
  if (filterEnvironment.value) {
    list = list.filter(i => (i.environment || 'unknown') === filterEnvironment.value)
  }
  if (filterLevel.value) {
    list = list.filter(i => (i.level || 'error') === filterLevel.value)
  }

  if (!searchKeyword.value.trim()) return list
  const kw = searchKeyword.value.trim().toLowerCase()
  return list.filter(i => {
    return (i.title && i.title.toLowerCase().includes(kw)) ||
      (i.culprit && i.culprit.toLowerCase().includes(kw)) ||
      (i.fingerprint && i.fingerprint.toLowerCase().includes(kw)) ||
      (i.project && i.project.toLowerCase().includes(kw))
  })
})

const fetchIssues = async () => {
  let url = '/api/v1/issues?'
  if (filterPlatform.value) url += `platform=${filterPlatform.value}&`
  if (filterProject.value) url += `project=${encodeURIComponent(filterProject.value)}&`
  if (filterEnvironment.value) url += `environment=${encodeURIComponent(filterEnvironment.value)}&`
  try {
    issues.value = await apiFetchJson(url, { refreshScope: true })
    clearLoadFailure('issues')
  } catch (e) {
    if (e.name === 'AbortError') return
    console.error('加载缺陷列表失败', e)
    recordLoadFailure('issues', e)
  }
}

const fetchProjects = async () => {
  try {
    projects.value = await apiFetchJson('/api/v1/projects', { refreshScope: true })
    clearLoadFailure('projects')
  } catch (e) {
    if (e.name === 'AbortError') return
    console.error('加载项目列表失败', e)
    recordLoadFailure('projects', e)
  }
}

const fetchWorkspaces = async () => {
  try {
    const data = await apiFetchJson('/api/v1/workspaces', { refreshScope: true })
    workspaces.value = normalizeListPayload(data)
    if (!activeWorkspace.value && workspaces.value.length > 0) {
      activeWorkspace.value = workspaces.value[0].slug
    }
  } catch (e) {
    if (e.name === 'AbortError') return
    console.error('加载工作区失败', e)
  }
}

const openWorkspaceRequirements = (slug) => {
  activeWorkspace.value = slug
  currentView.value = 'requirements'
}

const promoteSelectedIssue = async () => {
  if (!selected.value || promotePending.value) return
  promotePending.value = true
  promoteError.value = ''
  try {
    const req = await apiFetchJson(`/api/v1/issues/${encodeURIComponent(selected.value.id)}/promote`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({}),
    })
    closeIssueDrawer()
    await fetchWorkspaces()
    activeWorkspace.value = req.project_slug
    focusRequirementId.value = req.id
    currentView.value = 'requirements'
  } catch (e) {
    promoteError.value = `转化失败：${e.message || e}`
  } finally {
    promotePending.value = false
  }
}

const refreshAll = async () => {
  isRefreshing.value = true
  abortRefreshFetches()
  try {
    await Promise.all([fetchProjects(), fetchIssues(), fetchWorkspaces()])
    if (currentView.value === 'requirements' && requirementsViewRef.value) {
      await requirementsViewRef.value.fetchRequirements()
    }
  } catch (e) {
    console.error('刷新失败', e)
  } finally {
    isRefreshing.value = false
    initialLoading.value = false
  }
}

const updateStatus = async (id, status) => {
  try {
    const updated = await apiFetchJson(`/api/v1/issues/${id}`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ status })
    })
    if (selected.value && selected.value.id === id) {
      selected.value.status = updated.status
    }
    fetchIssues()
  } catch (e) {
    if (e.name === 'AbortError') return
    console.error('更新缺陷状态失败', e)
  }
}

const selectIssue = async (issue, event) => {
  issueTriggerEl = event?.currentTarget || null
  selected.value = issue
  selectedEvents.value = []
  selectedEventsError.value = false
  focusDialogPanel()

  if (currentIssueEventsController) {
    currentIssueEventsController.abort()
  }
  const controller = new AbortController()
  currentIssueEventsController = controller
  const reqId = ++currentIssueEventsReqId

  try {
    const data = await apiFetchJson(`/api/v1/issues/${issue.id}/events`, {
      signal: controller.signal
    })
    if (currentIssueEventsReqId === reqId && selected.value?.id === issue.id) {
      selectedEvents.value = data
    }
  } catch (e) {
    if (e.name === 'AbortError') return
    if (currentIssueEventsReqId === reqId && selected.value?.id === issue.id) {
      console.error('获取缺陷事件详情失败', e)
      selectedEventsError.value = true
    }
  } finally {
    if (currentIssueEventsController === controller) {
      currentIssueEventsController = null
    }
  }
}

let issueTriggerEl = null

function focusDialogPanel() {
  nextTick(() => {
    const panel = document.querySelector('[role="dialog"][aria-modal="true"]')
    if (panel && !panel.contains(document.activeElement)) panel.focus()
  })
}

function restoreFocus() {
  nextTick(() => {
    if (issueTriggerEl && document.contains(issueTriggerEl)) {
      issueTriggerEl.focus()
    }
    issueTriggerEl = null
  })
}

const closeIssueDrawer = () => {
  if (currentIssueEventsController) {
    currentIssueEventsController.abort()
    currentIssueEventsController = null
  }
  currentIssueEventsReqId++
  selected.value = null
  selectedEvents.value = []
  selectedEventsError.value = false
  restoreFocus()
}

const copyText = async (text, label) => {
  if (!text) return
  try {
    await navigator.clipboard.writeText(text)
    copySuccess.value = label
    setTimeout(() => {
      if (copySuccess.value === label) copySuccess.value = null
    }, 1500)
  } catch (e) {
    console.error('复制失败', e)
  }
}

const formatDate = (isoStr) => {
  if (!isoStr) return '-'
  try {
    return new Date(isoStr).toLocaleString('zh-CN', {
      hour12: false,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit'
    })
  } catch {
    return isoStr
  }
}

const formatStatusText = (status) => {
  switch (status) {
    case 'unresolved': return '待处理'
    case 'in_progress': return '处理中'
    case 'resolved': return '已解决'
    case 'regression': return '复现'
    case 'ignored': return '已忽略'
    default: return status
  }
}

const statusBadgeVariant = (status) => {
  switch (status) {
    case 'unresolved': return 'danger'
    case 'in_progress': return 'warning'
    case 'resolved': return 'success'
    case 'regression': return 'neutral'
    case 'ignored': return 'outline'
    default: return 'outline'
  }
}

const handleKeydown = (e) => {
  if (authRequired.value || authChecking.value) return
  if (e.key === 'Escape') {
    if (selected.value) {
      closeIssueDrawer()
    }
    return
  }
  if (e.key === 'Tab') {
    const panel = document.querySelector('[role="dialog"][aria-modal="true"]')
    if (!panel) return
    const focusables = Array.from(
      panel.querySelectorAll('button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])')
    )
    if (!focusables.length) return
    const first = focusables[0]
    const last = focusables[focusables.length - 1]
    const outside = !panel.contains(document.activeElement)
    if (e.shiftKey && (document.activeElement === first || outside)) {
      e.preventDefault()
      last.focus()
    } else if (!e.shiftKey && (document.activeElement === last || outside)) {
      e.preventDefault()
      first.focus()
    }
    return
  }
  if (e.key === 'r' && !['INPUT', 'SELECT', 'TEXTAREA'].includes(e.target.tagName)) {
    refreshAll()
  }
}

onMounted(async () => {
  checkHealth()
  healthTimer = setInterval(checkHealth, 15000)
  relTimeTimer = setInterval(() => { nowRef.value = Date.now() }, 30000)
  const authenticated = await loadSession()
  if (authenticated) {
    await refreshAll()
  } else {
    initialLoading.value = false
  }
  window.addEventListener('keydown', handleKeydown)
  window.addEventListener('hashchange', syncHashRoute)
})

onUnmounted(() => {
  window.removeEventListener('keydown', handleKeydown)
  window.removeEventListener('hashchange', syncHashRoute)
  if (healthTimer) clearInterval(healthTimer)
  if (relTimeTimer) clearInterval(relTimeTimer)
  if (checkingDebounceTimer) {
    clearTimeout(checkingDebounceTimer)
    checkingDebounceTimer = null
  }
  if (healthController) healthController.abort()
  if (currentIssueEventsController) {
    currentIssueEventsController.abort()
    currentIssueEventsController = null
  }
  abortAllControllers()
})
</script>
