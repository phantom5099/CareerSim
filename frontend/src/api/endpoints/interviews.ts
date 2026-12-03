import { apiFetch } from '@/api/http'
import {
  toApplication,
  toPendingTransition,
  type ApplicationDto,
  type PendingStageTransitionDto,
} from '@/api/endpoints/applications'

import type { InterviewRoom, StageKey } from '@/domain/types'

export interface InterviewsApi {
  load(applicationId: string, position?: number): Promise<InterviewRoom>
  start(applicationId: string): Promise<InterviewRoom>
  sendTurn(applicationId: string, content: string): Promise<InterviewRoom>
}

interface InterviewStageDto {
  position: number
  kind: string
  title: string
  role: string
  minRounds: number
  maxRounds: number
  passScore: number
  focus: string[]
  userRounds: number
}

interface InterviewMessageDto {
  seq: number
  turnId: number
  role: 'assistant' | 'user'
  content: string
  at: string
}

interface DimensionEvaluationDto {
  key: string
  label: string
  weight: number
  score: number
  note: string
}

interface StageOfferSummaryDto {
  baseSalary: number
  months: number
  bonus: string
  city: string
  issuedAt: string
  deadline: string
}

interface StageEvaluationDto {
  total: number
  passScore: number
  passed: boolean
  summary: string
  dimensions: DimensionEvaluationDto[]
  offer?: StageOfferSummaryDto
}

interface InterviewResponseDto {
  application: ApplicationDto
  stage: InterviewStageDto
  messages: InterviewMessageDto[]
  evaluation?: StageEvaluationDto
  pendingTransition?: PendingStageTransitionDto
  decision?: 'accepted' | 'declined'
  needsOpening: boolean
  isReview: boolean
}

function toInterviewRoom(dto: InterviewResponseDto): InterviewRoom {
  return {
    application: toApplication(dto.application),
    stage: {
      position: dto.stage.position,
      kind: dto.stage.kind as StageKey,
      title: dto.stage.title,
      role: dto.stage.role,
      minRounds: dto.stage.minRounds,
      maxRounds: dto.stage.maxRounds,
      passScore: dto.stage.passScore,
      focus: dto.stage.focus,
      userRounds: dto.stage.userRounds,
    },
    messages: dto.messages,
    ...(dto.evaluation ? { evaluation: dto.evaluation } : {}),
    ...(dto.pendingTransition
      ? { pendingTransition: toPendingTransition(dto.pendingTransition) }
      : {}),
    ...(dto.decision ? { decision: dto.decision } : {}),
    needsOpening: dto.needsOpening,
    isReview: dto.isReview,
  }
}

export const interviewsApi: InterviewsApi = {
  async load(applicationId: string, position?: number): Promise<InterviewRoom> {
    const query = position !== undefined ? `?position=${position}` : ''
    const payload = await apiFetch<InterviewResponseDto>(
      `/api/v1/applications/${applicationId}/interview${query}`,
    )
    return toInterviewRoom(payload)
  },

  async start(applicationId: string): Promise<InterviewRoom> {
    const payload = await apiFetch<InterviewResponseDto>(
      `/api/v1/applications/${applicationId}/interview/start`,
      { method: 'POST' },
    )
    return toInterviewRoom(payload)
  },

  async sendTurn(applicationId: string, content: string): Promise<InterviewRoom> {
    const payload = await apiFetch<InterviewResponseDto>(
      `/api/v1/applications/${applicationId}/interview/turns`,
      {
        method: 'POST',
        body: JSON.stringify({ content }),
      },
    )
    return toInterviewRoom(payload)
  },
}
