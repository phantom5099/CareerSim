import { ref } from 'vue'
import { defineStore } from 'pinia'

import { applicationsApi } from '@/api/endpoints/applications'
import type { Application, Company, Job } from '@/domain/types'

export const useApplicationsStore = defineStore('applications', () => {
  const applications = ref<Application[]>([])

  let initPromise: Promise<void> | null = null

  function init(): Promise<void> {
    if (!initPromise) {
      initPromise = applicationsApi
        .list()
        .then((value) => {
          applications.value = value
        })
        .catch((error) => {
          initPromise = null
          throw error
        })
    }
    return initPromise
  }

  function byId(id: string): Application | undefined {
    return applications.value.find((application) => application.id === id)
  }

  function forCompany(companyId: string): Application[] {
    return applications.value.filter((application) => application.companyId === companyId)
  }

  function syncApplication(updated: Application): void {
    const exists = applications.value.some((application) => application.id === updated.id)
    if (exists) {
      applications.value = applications.value.map((application) =>
        application.id === updated.id ? updated : application,
      )
    } else {
      applications.value = [updated, ...applications.value]
    }
  }

  async function applyToJob(
    company: Company,
    job: Job,
    resumeId: string,
    resumeTitle: string,
  ): Promise<Application> {
    const existing = applications.value.find(
      (application) =>
        application.companyId === company.id &&
        application.jobId === job.id &&
        application.status === 'active',
    )
    if (existing) {
      return existing
    }

    const created = await applicationsApi.apply(company, job, resumeId, resumeTitle)
    applications.value = [created, ...applications.value]
    return created
  }

  async function advanceStage(id: string): Promise<Application> {
    const updated = await applicationsApi.advance(id)
    syncApplication(updated)
    return updated
  }

  async function declineStage(id: string): Promise<Application> {
    const updated = await applicationsApi.decline(id)
    syncApplication(updated)
    return updated
  }

  return {
    applications,
    init,
    byId,
    forCompany,
    syncApplication,
    applyToJob,
    advanceStage,
    declineStage,
  }
})
