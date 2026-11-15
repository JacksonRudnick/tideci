-- Which saved version each commit's job file matches. Content is saved once per job, so a commit
-- whose file matches an earlier commit's has no version of its own; this table finds it.
CREATE TABLE job_commits (
    job_id INTEGER NOT NULL REFERENCES jobs (id),
    commit_sha TEXT NOT NULL,
    version_id INTEGER NOT NULL REFERENCES job_file_versions (id),
    PRIMARY KEY (job_id, commit_sha)
);

INSERT OR IGNORE INTO job_commits (job_id, commit_sha, version_id)
SELECT job_id, commit_sha, id FROM job_file_versions;
