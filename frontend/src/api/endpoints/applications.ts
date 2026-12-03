import { apiFetch } from '@/api/http'

import type { Application, Company, Job, PendingStageTransition, StageKey } from '@/domain/types'

export interface ApplicationsApi {
  list(): Promise<Application[]>
  /** resumeId + resumeTitle 一起传入：与历史调用签名一致。 */
  apply(company: Company, job: Job, resumeId: string, resumeTitle: string): Promise<Application>
  advance(id: string): Promise<Application>
  decline(id: string): Promise<Application>
}

interface ApplicationStageDto {
  position: number
  kind: string
  title: string
  state: 'done' | 'current' | 'pending' | 'failed'
}

export interface PendingStageTransitionDto {
  fromPosition: number
  fromKind: string
  nextStagePosition: number
  nextStageKind: string
  nextStageTitle: string
  score: number
  passScore: number
  summary: string
}

export interface ApplicationDto {
  id: string
  companyId: string
  jobId: string
  jobTitle: string
  resumeId: string
  resumeTitle: string
  appliedAt: string
  status: Application['status']
  currentStage: string
  currentStagePosition: number
  stages: ApplicationStageDto[]
  nextAction: string
  score?: number
  pendingTransition?: PendingStageTransitionDto
}

export function toPendingTransition(dto: PendingStageTransitionDto): PendingStageTransition {
  return {
    fromPosition: dto.fromPosition,
    fromKind: dto.fromKind as StageKey,
    nextStagePosition: dto.nextStagePosition,
    nextStageKind: dto.nextStageKind as StageKey,
    nextStageTitle: dto.nextStageTitle,
    score: dto.score,
    passScore: dto.passScore,
    summary: dto.summary,
  }
}

export function toApplication(dto: ApplicationDto): Application {
  return {
    id: dto.id,
    companyId: dto.companyId,
    jobId: dto.jobId,
    jobTitle: dto.jobTitle,
    resumeId: dto.resumeId,
    resumeTitle: dto.resumeTitle,
    appliedAt: dto.appliedAt,
    status: dto.status,
    currentStage: dto.currentStage as StageKey,
    currentStagePosition: dto.currentStagePosition,
    stages: dto.stages.map((stage) => ({
      position: stage.position,
      key: stage.kind as StageKey,
      state: stage.state,
      note: stage.title,
    })),
    nextAction: dto.nextAction,
    ...(dto.score !== undefined ? { score: dto.score } : {}),
    pendingTransition: dto.pendingTransition
      ? toPendingTransition(dto.pendingTransition)
      : null,
  }
}

export const applicationsApi: ApplicationsApi = {
  async list(): Promise<Application[]> {
    const payload = await apiFetch<ApplicationDto[]>('/api/v1/applications')
    return payload.map(toApplication)
  },

  async apply(
    _company: Company,
    job: Job,
    resumeId: string,
    _resumeTitle: string,
  ): Promise<Application> {
    const payload = await apiFetch<ApplicationDto>('/api/v1/applications', {
      method: 'POST',
      body: JSON.stringify({ jobId: job.id, resumeId }),
    })
    return toApplication(payload)
  },

  async advance(id: string): Promise<Application> {
    const payload = await apiFetch<ApplicationDto>(`/api/v1/applications/${id}/advance`, {
      method: 'POST',
    })
    return toApplication(payload)
  },

  async decline(id: string): Promise<Application> {
    const payload = await apiFetch<ApplicationDto>(`/api/v1/applications/${id}/decline`, {
      method: 'POST',
    })
    return toApplication(payload)
  },
}
