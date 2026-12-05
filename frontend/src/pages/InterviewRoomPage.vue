<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'

import { ApiError } from '@/api/error'
import { interviewsApi } from '@/api/endpoints/interviews'
import CompanyMark from '@/components/CompanyMark.vue'
import StageRail from '@/components/StageRail.vue'
import { STAGE_LABELS, stageRequiresDialogue } from '@/domain/types'
import type { InterviewRoom } from '@/domain/types'
import { useApplicationsStore } from '@/stores/applications'
import { useCompanyCatalogStore } from '@/stores/companyCatalog'
import { useOffersStore } from '@/stores/offers'

const ROLE_LABELS: Record<string, { name: string; title: string }> = {
  hr_screener: { name: '简历初筛官', title: '招聘团队 · 书面简历评审' },
  exam_author: { name: '笔试命题官', title: '技术评测 · 在线笔试' },
  tech_interviewer: { name: '技术面试官', title: '研发团队 · 技术评估' },
  hiring_manager: { name: '用人经理', title: '业务负责人 · 主管面' },
  hrbp: { name: 'HRBP', title: '组织与人才 · HRBP 面' },
  offer_negotiator: { name: 'Offer 沟通负责人', title: '薪酬与录用 · Offer 沟通' },
}

const route = useRoute()
const router = useRouter()
const applications = useApplicationsStore()
const catalog = useCompanyCatalogStore()
const offers = useOffersStore()

const applicationId = computed(() => String(route.params.applicationId ?? ''))
const requestedPosition = computed<number | undefined>(() => {
  const raw = route.query.position
  if (typeof raw !== 'string' || !raw.trim()) {
    return undefined
  }
  const parsed = Number(raw)
  return Number.isInteger(parsed) && parsed >= 0 ? parsed : undefined
})
const reviewRequested = computed(() => route.query.review === '1')

const room = ref<InterviewRoom | null>(null)
const loadingRoom = ref(false)
const startingStage = ref(false)
const submittingTurn = ref(false)
const deciding = ref(false)
const confirmingDecline = ref(false)
const loadError = ref<string | null>(null)
const actionError = ref<string | null>(null)
const draftAnswer = ref('')
let loadToken = 0

const application = computed(() => room.value?.application ?? applications.byId(applicationId.value))
const company = computed(() =>
  application.value ? catalog.findCompany(application.value.companyId) : undefined,
)
const stageInfo = computed(() => room.value?.stage)
const evaluation = computed(() => room.value?.evaluation)
const pendingTransition = computed(() => room.value?.pendingTransition)
const messages = computed(() => room.value?.messages ?? [])
const isReview = computed(() => Boolean(reviewRequested.value || room.value?.isReview))
const isResumeScreen = computed(() =>
  Boolean(stageInfo.value && !stageRequiresDialogue(stageInfo.value.kind)),
)
const roleMeta = computed(() => {
  const role = stageInfo.value?.role ?? ''
  return ROLE_LABELS[role] ?? { name: '面试官', title: stageInfo.value?.title ?? '招聘流程' }
})

const canInput = computed(
  () =>
    Boolean(room.value) &&
    !isResumeScreen.value &&
    !isReview.value &&
    !evaluation.value &&
    !startingStage.value &&
    room.value?.application.status === 'active',
)
const canSubmit = computed(
  () => canInput.value && !submittingTurn.value && draftAnswer.value.trim().length > 0,
)
const progressPercent = computed(() => {
  const stage = stageInfo.value
  if (!stage || stage.maxRounds <= 0) {
    return 0
  }
  if (evaluation.value) {
    return 100
  }
  return Math.min(100, Math.round((stage.userRounds / stage.maxRounds) * 100))
})

function applyRoom(next: InterviewRoom): void {
  room.value = next
  applications.syncApplication(next.application)
  if (next.application.status === 'offer') {
    void offers.refresh().catch(() => {})
  }
}

async function loadRoom(): Promise<void> {
  const token = ++loadToken
  const id = applicationId.value
  if (!id) {
    room.value = null
    return
  }
  loadingRoom.value = true
  startingStage.value = false
  submittingTurn.value = false
  deciding.value = false
  loadError.value = null
  actionError.value = null
  confirmingDecline.value = false

  try {
    const loaded = await interviewsApi.load(id, requestedPosition.value)
    if (token !== loadToken) return
    applyRoom(loaded)

    if (
      loaded.needsOpening &&
      stageRequiresDialogue(loaded.stage.kind) &&
      !reviewRequested.value
    ) {
      loadingRoom.value = false
      startingStage.value = true
      try {
        const started = await interviewsApi.start(id)
        if (token !== loadToken) return
        applyRoom(started)
      } catch (error) {
        if (token !== loadToken) return
        actionError.value =
          error instanceof ApiError ? error.message : '生成首轮问题失败，请点击重试。'
      } finally {
        if (token === loadToken) {
          startingStage.value = false
        }
      }
      return
    }
  } catch (error) {
    if (token !== loadToken) return
    room.value = null
    loadError.value = error instanceof ApiError ? error.message : '加载面试会话失败，请稍后重试。'
  } finally {
    if (token === loadToken) {
      loadingRoom.value = false
    }
  }
}

watch([applicationId, requestedPosition, reviewRequested], () => {
  void loadRoom()
}, { immediate: true })

async function retryStart(): Promise<void> {
  if (!applicationId.value || startingStage.value) return
  const token = loadToken
  startingStage.value = true
  actionError.value = null
  try {
    const started = await interviewsApi.start(applicationId.value)
    if (token !== loadToken) {
      applications.syncApplication(started.application)
      return
    }
    applyRoom(started)
  } catch (error) {
    if (token !== loadToken) return
    actionError.value =
      error instanceof ApiError
        ? error.message
        : isResumeScreen.value
          ? '简历初筛评估失败，请点击重试。'
          : '生成首轮问题失败，请重试。'
  } finally {
    if (token === loadToken) {
      startingStage.value = false
    }
  }
}

async function submitAnswer(): Promise<void> {
  if (!canSubmit.value || !applicationId.value) return
  const token = loadToken
  const content = draftAnswer.value.trim()
  submittingTurn.value = true
  actionError.value = null
  try {
    const updated = await interviewsApi.sendTurn(applicationId.value, content)
    if (token !== loadToken) {
      applications.syncApplication(updated.application)
      if (updated.application.status === 'offer') {
        void offers.refresh().catch(() => {})
      }
      return
    }
    draftAnswer.value = ''
    applyRoom(updated)
  } catch (error) {
    if (token !== loadToken) return
    actionError.value =
      error instanceof ApiError ? error.message : '提交回答失败，请重试。'
  } finally {
    if (token === loadToken) {
      submittingTurn.value = false
    }
  }
}

async function acceptNextStage(): Promise<void> {
  if (!applicationId.value || deciding.value) return
  const token = loadToken
  deciding.value = true
  actionError.value = null
  confirmingDecline.value = false
  try {
    await applications.advanceStage(applicationId.value)
    if (token !== loadToken) return
    draftAnswer.value = ''
    if (route.query.position || route.query.review) {
      await router.replace({ name: 'interview', params: { applicationId: applicationId.value } })
      if (token === loadToken) {
        await loadRoom()
      }
    } else {
      await loadRoom()
    }
  } catch (error) {
    if (token !== loadToken) return
    actionError.value =
      error instanceof ApiError ? error.message : '进入下一流程失败，请稍后重试。'
  } finally {
    if (token === loadToken) {
      deciding.value = false
    }
  }
}

async function declineNextStage(): Promise<void> {
  if (!applicationId.value || deciding.value) return
  const token = loadToken
  deciding.value = true
  actionError.value = null
  try {
    await applications.declineStage(applicationId.value)
    if (token !== loadToken) return
    confirmingDecline.value = false
    await loadRoom()
  } catch (error) {
    if (token !== loadToken) return
    actionError.value =
      error instanceof ApiError ? error.message : '拒绝下一流程失败，请稍后重试。'
  } finally {
    if (token === loadToken) {
      deciding.value = false
    }
  }
}
</script>

<template>
  <div>
    <div class="text-[0.88rem]">
      <RouterLink
        :to="{ name: 'applications' }"
        class="inline-flex items-center gap-1.5 font-medium text-ink-soft transition hover:text-vermilion"
      >
        <span class="text-[1.05rem] leading-none" aria-hidden="true">←</span>
        返回面试进度
      </RouterLink>
    </div>

    <div
      v-if="loadingRoom"
      class="mt-8 border border-line bg-paper-light px-6 py-12 text-center"
    >
      <p class="font-display text-2xl">正在加载当前阶段</p>
      <p class="mt-2 text-sm text-ink-soft">正在读取会话记录与阶段评估规则。</p>
    </div>

    <div
      v-else-if="loadError || !room || !application || !stageInfo"
      class="mt-8 border border-line bg-paper-light px-6 py-12 text-center"
    >
      <p class="font-display text-2xl">无法打开这场流程</p>
      <p class="mt-2 text-sm text-ink-soft">
        {{ loadError ?? '该投递记录不存在，或当前阶段尚未开启。' }}
      </p>
      <div class="mt-6 flex justify-center gap-2">
        <button type="button" class="btn-solid" @click="loadRoom">重新加载</button>
        <RouterLink :to="{ name: 'applications' }" class="btn-line">返回面试进度</RouterLink>
      </div>
    </div>

    <template v-else>
      <header class="mt-4 border-b border-line pb-6">
        <div class="grid gap-5 sm:grid-cols-[auto_minmax(0,1fr)_auto] sm:items-start">
          <CompanyMark
            v-if="company"
            :text="company.logoText"
            :accent="company.accent"
            size="lg"
          />
          <div class="min-w-0">
            <p v-if="company" class="text-[0.66rem] text-ink-faint">
              {{ company.name }} · {{ company.englishName }}
            </p>
            <h1 class="mt-1 font-display text-3xl leading-tight tracking-tight sm:text-4xl">
              {{ application.jobTitle }}
            </h1>
            <p class="mt-2 text-[0.72rem] text-ink-faint">
              {{ roleMeta.name }} · {{ roleMeta.title }}
            </p>
          </div>
          <span
            class="stamp hidden sm:inline-flex"
            :class="
              isReview
                ? 'text-ink-faint'
                : pendingTransition
                  ? 'text-moss'
                  : evaluation && !evaluation.passed
                    ? 'text-ink-faint'
                    : 'text-vermilion'
            "
            aria-hidden="true"
          >
            {{
              isReview
                ? '复盘'
                : pendingTransition
                  ? '待决定'
                  : evaluation
                    ? '已评估'
                    : '进行中'
            }}
          </span>
        </div>

        <dl class="mt-5 grid grid-cols-2 gap-y-3 border-t border-line pt-4 sm:grid-cols-4">
          <div>
            <dt class="text-[0.62rem] text-ink-faint">
              {{ reviewRequested ? '复盘阶段' : '当前阶段' }}
            </dt>
            <dd class="mt-1 text-[0.76rem]">
              {{ stageInfo.title || STAGE_LABELS[stageInfo.kind] }}
            </dd>
          </div>
          <div>
            <dt class="text-[0.62rem] text-ink-faint">考核维度</dt>
            <dd class="mt-1 text-[0.76rem]">
              {{ stageInfo.focus.join(' / ') || '综合评估' }}
            </dd>
          </div>
          <div v-if="isResumeScreen">
            <dt class="text-[0.62rem] text-ink-faint">评估方式</dt>
            <dd class="mt-1 text-[0.76rem]">
              {{ evaluation ? `已完成（${evaluation.total} / 100）` : '模型书面初筛（无需作答）' }}
            </dd>
          </div>
          <div v-else>
            <dt class="text-[0.62rem] text-ink-faint">对话轮次</dt>
            <dd class="mt-1 font-mono text-[0.76rem]">
              {{ stageInfo.userRounds }} / {{ stageInfo.maxRounds }} 轮（至少 {{ stageInfo.minRounds }} 轮）
            </dd>
          </div>
          <div>
            <dt class="text-[0.62rem] text-ink-faint">通过分数线</dt>
            <dd class="mt-1 font-mono text-[0.76rem] text-vermilion">
              {{ stageInfo.passScore }} / 100
            </dd>
          </div>
        </dl>
      </header>

      <div class="mt-7 grid gap-9 lg:grid-cols-[minmax(0,1fr)_18rem]">
        <div class="space-y-5">
          <div v-if="isReview" class="border border-line bg-paper-deep/60 px-4 py-3">
            <p class="text-[0.64rem] text-ink-faint">
              {{ reviewRequested ? '阶段复盘 / STAGE REVIEW' : '流程已结束 / REVIEW' }}
            </p>
            <p class="mt-1 text-[0.7rem] leading-5 text-ink-soft">
              {{
                isResumeScreen
                  ? evaluation && !evaluation.passed
                    ? '本阶段简历初筛未达通过线，此处保留模型评分与评估依据供复盘。'
                    : '这是该投递的简历初筛模型评估记录，包含各维度评分与总评，仅供回顾。'
                  : application.status === 'withdrawn'
                    ? '你已拒绝后续流程，此处保留该阶段的真实对话与模型评分供回顾。'
                    : application.status === 'rejected'
                      ? '本流程未通过评估，此处保留该阶段的真实对话与模型评分供复盘。'
                      : '这是已完成阶段的真实对话与模型评分记录，仅供回顾。'
              }}
            </p>
          </div>

          <div
            v-if="actionError"
            class="flex flex-wrap items-center justify-between gap-3 border border-vermilion/60 bg-paper-light px-4 py-3 text-[0.74rem] text-vermilion"
            role="alert"
          >
            <span>{{ actionError }}</span>
            <button
              v-if="
                (room.needsOpening || (isResumeScreen && !evaluation && !isReview)) &&
                !startingStage
              "
              type="button"
              class="btn-line py-1 text-[0.68rem]"
              @click="retryStart"
            >
              {{ isResumeScreen ? '重新发起评估' : '重新生成首问' }}
            </button>
          </div>

          <!-- 简历初筛待评估面板（纯模型书面评审，无候选人问答） -->
          <section
            v-if="isResumeScreen && !evaluation"
            class="border border-line bg-paper-light"
          >
            <div
              class="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-3 text-[0.66rem] text-ink-faint sm:px-6"
            >
              <span>简历初筛 / RESUME SCREENING</span>
              <span>书面评估 · 无需作答</span>
            </div>

            <div v-if="startingStage" class="px-6 py-12 text-center">
              <p class="font-display text-xl">{{ roleMeta.name }}正在评估简历匹配度…</p>
              <p class="mt-2 mx-auto max-w-lg text-[0.74rem] leading-6 text-ink-soft">
                系统正在结合你投递的简历「{{ application.resumeTitle }}」、候选人基本资料与岗位要求进行各维度评分，请稍候。
              </p>
            </div>

            <div
              v-else-if="!isReview && application.status === 'active'"
              class="px-6 py-10 sm:px-8 sm:py-12"
            >
              <p class="font-display text-2xl text-ink">待发起简历初筛评估</p>
              <p class="mt-3 max-w-xl text-sm leading-7 text-ink-soft">
                本阶段仅由模型对所投简历「{{ application.resumeTitle }}」与「{{
                  application.jobTitle
                }}」岗位要求进行书面匹配度评估，无需候选人参与对话或回答问题。
              </p>
              <div class="mt-6 flex flex-wrap items-center gap-3">
                <button type="button" class="btn-solid" @click="retryStart">
                  开始初筛评估
                </button>
                <span class="text-[0.68rem] text-ink-faint">
                  评估完成后将展示各维度分数与评语，届时可选择接受或拒绝进入下一流程。
                </span>
              </div>
            </div>

            <div v-else class="px-6 py-10 text-center text-sm text-ink-soft">
              <p>该阶段尚未生成简历初筛评估记录。</p>
            </div>
          </section>

          <!-- 对话记录面板（仅交互式笔试/面试/Offer 沟通阶段显示） -->
          <div v-else-if="!isResumeScreen" class="border border-line bg-paper-light">
            <div
              class="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-3 text-[0.66rem] text-ink-faint sm:px-6"
            >
              <span>对话记录 / TRANSCRIPT</span>
              <span>已答 {{ stageInfo.userRounds }} / {{ stageInfo.maxRounds }} 轮</span>
            </div>
            <div class="h-0.5 bg-paper-deep">
              <div class="h-0.5 bg-vermilion transition-all" :style="{ width: `${progressPercent}%` }" />
            </div>

            <div
              v-if="startingStage && !messages.length"
              class="px-6 py-10 text-center"
            >
              <p class="font-display text-xl">{{ roleMeta.name }}正在准备第一个问题…</p>
              <p class="mt-2 text-[0.72rem] text-ink-soft">
                系统正在结合你的简历与岗位要求生成开场提问，请稍候。
              </p>
            </div>

            <div
              v-else-if="!messages.length"
              class="px-6 py-10 text-center text-sm text-ink-soft"
            >
              <p>本阶段暂无对话记录。</p>
              <button
                v-if="room.needsOpening && !isReview"
                type="button"
                class="btn-solid mt-4"
                @click="retryStart"
              >
                生成第一个问题
              </button>
            </div>

            <ol v-else class="divide-y divide-line">
              <li
                v-for="message in messages"
                :key="message.seq"
                class="px-4 py-5 sm:px-6 sm:py-5"
              >
                <div class="flex gap-3 sm:gap-5">
                  <span
                    class="w-12 shrink-0 text-[0.66rem]"
                    :class="message.role === 'assistant' ? 'text-vermilion' : 'text-ink-faint'"
                  >
                    {{ message.role === 'assistant' ? roleMeta.name.slice(0, 4) : '你的回答' }}
                  </span>
                  <div class="min-w-0 flex-1">
                    <p
                      class="whitespace-pre-line text-sm leading-7"
                      :class="message.role === 'assistant' ? 'text-ink' : 'text-ink-soft'"
                    >
                      {{ message.content }}
                    </p>
                  </div>
                </div>
              </li>
            </ol>

            <div
              v-if="submittingTurn"
              class="border-t border-line bg-paper-deep/40 px-4 py-4 text-[0.74rem] text-ink-soft sm:px-6"
            >
              {{ roleMeta.name }}正在阅读你的回答并评估中，请稍候…
            </div>

            <!-- 候选人输入框（进行中且未完成评估时显示；不提供手动结束按钮） -->
            <div
              v-if="canInput"
              class="border-t border-dashed border-line px-4 py-5 sm:px-6"
            >
              <label
                for="candidate-answer"
                class="flex items-baseline justify-between gap-2 text-[0.64rem] text-ink-faint"
              >
                <span>写下你的回答</span>
                <span>{{ draftAnswer.trim().length }} / 4000 字</span>
              </label>
              <textarea
                id="candidate-answer"
                v-model="draftAnswer"
                class="field mt-2 text-sm leading-6"
                rows="5"
                maxlength="4000"
                :disabled="submittingTurn"
                placeholder="先给结论，再讲过程、取舍和量化结果。"
              />
              <div class="mt-3 flex flex-wrap items-center justify-between gap-3">
                <p class="max-w-sm text-[0.62rem] leading-4 text-ink-faint">
                  模型将在信息充分（满 {{ stageInfo.minRounds }} 轮后）或达到 {{ stageInfo.maxRounds }} 轮上限时自动给出各维度评分与系统评估结论。
                </p>
                <button
                  type="button"
                  class="btn-solid"
                  :disabled="!canSubmit"
                  @click="submitAnswer"
                >
                  {{ submittingTurn ? '提交中…' : '提交回答' }}
                </button>
              </div>
            </div>
          </div>

          <!-- 系统评估报告卡片 -->
          <section v-if="evaluation" class="border border-line bg-paper-light">
            <div
              class="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-3 text-[0.66rem] text-ink-faint sm:px-6"
            >
              <span>{{
                isResumeScreen
                  ? '简历初筛评估报告 / RESUME SCREENING'
                  : '阶段评估报告 / STAGE EVALUATION'
              }}</span>
              <span
                class="border px-2 py-0.5 text-[0.62rem]"
                :class="
                  evaluation.passed
                    ? 'border-moss/60 text-moss'
                    : 'border-vermilion/60 text-vermilion'
                "
              >
                {{ evaluation.passed ? '系统评估通过' : '未达通过线' }}
              </span>
            </div>

            <div class="px-4 py-5 sm:px-6 sm:py-6">
              <div class="flex flex-wrap items-baseline justify-between gap-4 border-b border-line pb-4">
                <div>
                  <p class="text-[0.64rem] text-ink-faint">系统加权总分</p>
                  <p class="mt-1 font-mono text-3xl leading-none text-ink">
                    {{ evaluation.total }}
                    <span class="text-sm text-ink-faint">/ 100</span>
                  </p>
                </div>
                <p class="text-[0.72rem] text-ink-soft">
                  本阶段通过线：<span class="font-mono text-ink">{{ evaluation.passScore }}</span> 分
                </p>
              </div>

              <p class="mt-4 whitespace-pre-line text-[0.8rem] leading-7 text-ink-soft">
                {{ evaluation.summary }}
              </p>

              <dl class="mt-6 grid gap-x-6 gap-y-4 sm:grid-cols-2">
                <div
                  v-for="dimension in evaluation.dimensions"
                  :key="dimension.key"
                  class="border-t border-line pt-2.5"
                >
                  <div class="flex items-baseline justify-between gap-2">
                    <dt class="text-[0.72rem] text-ink">
                      {{ dimension.label }}
                      <span v-if="dimension.weight > 0" class="text-[0.6rem] text-ink-faint">
                        （权重 {{ dimension.weight }}%）
                      </span>
                    </dt>
                    <dd class="font-mono text-[0.66rem] text-vermilion">{{ dimension.score }}</dd>
                  </div>
                  <div class="mt-1.5 h-0.5 bg-paper-deep">
                    <div class="h-0.5 bg-ink" :style="{ width: `${dimension.score}%` }" />
                  </div>
                  <dd class="mt-1.5 text-[0.66rem] leading-5 text-ink-faint">
                    {{ dimension.note }}
                  </dd>
                </div>
              </dl>

              <!-- 评估通过且存在待决下一流程：允许用户接受或拒绝 -->
              <div
                v-if="pendingTransition && !isReview"
                class="mt-6 border border-ink bg-ink px-5 py-5 text-paper-light"
              >
                <p class="text-[0.62rem] text-paper-light/60">
                  下一流程确认 / NEXT STAGE DECISION
                </p>
                <p class="mt-2 font-display text-2xl leading-tight">
                  本阶段已通过，是否进入「{{ pendingTransition.nextStageTitle }}」？
                </p>
                <p class="mt-2 text-[0.72rem] leading-5 text-paper-light/70">
                  {{
                    stageRequiresDialogue(pendingTransition.nextStageKind)
                      ? '接受后将立即推进至下一流程并准备对应阶段提问；若选择拒绝，本次投递将标记为已撤回并结束后续流程。'
                      : '接受后将立即推进至下一流程；若选择拒绝，本次投递将标记为已撤回并结束后续流程。'
                  }}
                </p>

                <div class="mt-4 flex flex-wrap items-center gap-2.5">
                  <button
                    type="button"
                    class="btn-paper"
                    :disabled="deciding"
                    @click="acceptNextStage"
                  >
                    {{
                      deciding
                        ? '处理中…'
                        : `接受，进入${pendingTransition.nextStageTitle} →`
                    }}
                  </button>

                  <button
                    v-if="!confirmingDecline"
                    type="button"
                    class="border border-paper-light/40 px-4 py-2 text-[0.74rem] text-paper-light transition hover:border-paper-light hover:bg-paper-light/10"
                    :disabled="deciding"
                    @click="confirmingDecline = true"
                  >
                    拒绝下一流程
                  </button>
                  <template v-else>
                    <button
                      type="button"
                      class="border border-vermilion bg-vermilion px-4 py-2 text-[0.74rem] text-paper-light transition hover:opacity-90"
                      :disabled="deciding"
                      @click="declineNextStage"
                    >
                      {{ deciding ? '处理中…' : '确认拒绝并结束投递' }}
                    </button>
                    <button
                      type="button"
                      class="border border-paper-light/40 px-3 py-2 text-[0.74rem] text-paper-light/80 transition hover:text-paper-light"
                      :disabled="deciding"
                      @click="confirmingDecline = false"
                    >
                      取消
                    </button>
                  </template>
                </div>
              </div>

              <!-- 末阶段 Offer 已生成 -->
              <div
                v-else-if="evaluation.offer"
                class="mt-6 border border-ink bg-ink px-5 py-5 text-paper-light"
              >
                <p class="text-[0.62rem] text-paper-light/60">OFFER 已签发 / OFFER ISSUED</p>
                <p class="mt-2 font-display text-2xl leading-tight">
                  ¥{{ evaluation.offer.baseSalary.toLocaleString() }} / 月 ·
                  {{ evaluation.offer.months }} 薪<template v-if="evaluation.offer.city"> · {{ evaluation.offer.city }}</template>
                </p>
                <p v-if="evaluation.offer.bonus" class="mt-1.5 text-[0.72rem] text-paper-light/70">
                  奖金条款：{{ evaluation.offer.bonus }}
                </p>
                <p class="mt-1 text-[0.68rem] text-paper-light/60">
                  答复截止日期：{{ evaluation.offer.deadline }}
                </p>
                <RouterLink :to="{ name: 'offers' }" class="btn-paper mt-4">
                  前往 Offer 清单接受或拒绝 →
                </RouterLink>
              </div>

              <!-- 历史已做决策提示 -->
              <div
                v-else-if="room.decision"
                class="mt-6 border border-line bg-paper-deep/50 px-4 py-3 text-[0.74rem] text-ink-soft"
              >
                {{
                  room.decision === 'accepted'
                    ? '你已接受评估结果并进入下一流程。'
                    : '你已拒绝进入下一流程，本次投递已结束。'
                }}
              </div>

              <!-- 未通过提示 -->
              <div
                v-else-if="!evaluation.passed"
                class="mt-6 border border-line bg-paper-deep/50 px-4 py-4"
              >
                <p class="text-[0.76rem] font-medium text-ink">
                  本阶段得分 {{ evaluation.total }} 分，未达到 {{ evaluation.passScore }} 分通过线，本次投递已结束。
                </p>
                <RouterLink :to="{ name: 'applications' }" class="btn-line mt-3">
                  返回面试进度
                </RouterLink>
              </div>
            </div>
          </section>
        </div>

        <aside class="space-y-6">
          <section class="border border-line bg-paper-light p-4">
            <div class="flex items-baseline justify-between border-b border-line pb-2">
              <h2 class="font-display text-lg">流程位置</h2>
              <span class="text-[0.64rem] text-ink-faint">
                {{ stageInfo.title || STAGE_LABELS[stageInfo.kind] }}
              </span>
            </div>
            <div class="mt-3">
              <StageRail
                :stages="application.stages"
                :application-id="application.id"
                :active-stage="isReview || pendingTransition ? undefined : application.currentStage"
                :active-position="
                  isReview || pendingTransition ? undefined : application.currentStagePosition
                "
                dense
              />
            </div>
            <p class="mt-3 text-[0.66rem] leading-5 text-ink-soft">{{ application.nextAction }}</p>
          </section>

          <section class="border border-line p-4">
            <p class="text-[0.64rem] text-ink-faint">当前角色</p>
            <p class="mt-2 font-display text-lg">{{ roleMeta.name }}</p>
            <p class="text-[0.64rem] text-ink-faint">{{ roleMeta.title }}</p>
            <div class="mt-3 flex flex-wrap gap-1.5">
              <span v-for="focus in stageInfo.focus" :key="focus" class="chip">
                {{ focus }}
              </span>
            </div>
          </section>

          <section class="border border-line p-4">
            <p class="text-[0.64rem] text-ink-faint">评估说明</p>
            <ul v-if="isResumeScreen" class="mt-3 space-y-2 text-[0.66rem] leading-5 text-ink-soft">
              <li>· 本阶段仅由模型对所投简历与岗位要求做书面评估，无需候选人作答。</li>
              <li>· 各考核维度独立打分，加权总分与是否通过由系统计算。</li>
              <li>· 初筛通过后，可自主决定接受进入下一流程或拒绝结束投递。</li>
            </ul>
            <ul v-else class="mt-3 space-y-2 text-[0.66rem] leading-5 text-ink-soft">
              <li>· 模型按各考核维度独立打分，总分与是否通过由系统计算。</li>
              <li>· 评估通过后，可自主决定接受进入下一流程或拒绝结束投递。</li>
              <li>· 评估未达通过线时，流程自动结束并保留完整复盘记录。</li>
            </ul>
          </section>

          <RouterLink
            v-if="isReview"
            :to="{ name: 'applications' }"
            class="btn-line w-full"
          >
            返回面试进度
          </RouterLink>
        </aside>
      </div>
    </template>
  </div>
</template>
