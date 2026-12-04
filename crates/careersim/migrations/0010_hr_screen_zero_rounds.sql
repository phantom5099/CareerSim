ALTER TABLE pipeline_stages
    DROP CONSTRAINT pipeline_stages_rounds;

UPDATE pipeline_stages
SET min_rounds = 0,
    max_rounds = 0
WHERE kind = 'hr_screen';

ALTER TABLE pipeline_stages
    ADD CONSTRAINT pipeline_stages_rounds CHECK (
        (kind = 'hr_screen' AND min_rounds = 0 AND max_rounds = 0)
        OR (kind <> 'hr_screen' AND min_rounds BETWEEN 1 AND 10 AND max_rounds BETWEEN min_rounds AND 20)
    );
