DROP INDEX applications_user_job_uq;

CREATE UNIQUE INDEX applications_user_job_active_uq
    ON applications (user_id, job_id)
    WHERE status = 'active';
