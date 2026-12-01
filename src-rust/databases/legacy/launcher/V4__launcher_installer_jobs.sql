-- 下载引擎保有稳定来源和重试意图；公共回执独立保留安装包身份和结算状态。
CREATE TABLE launcher_installer_jobs (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    release_id TEXT NOT NULL CHECK (release_id <> ''),
    filename TEXT NOT NULL CHECK (filename <> ''),
    size INTEGER NOT NULL CHECK (size > 0),
    phase TEXT CHECK (phase IN ('complete','cancelled','failed')),
    received INTEGER NOT NULL DEFAULT 0 CHECK (received >= 0 AND received <= size),
    error TEXT,
    hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0,1))
) STRICT;
CREATE INDEX launcher_installer_by_release ON launcher_installer_jobs(release_id,job_id DESC)
    WHERE phase IS NULL OR phase='complete';
CREATE INDEX launcher_installer_active ON launcher_installer_jobs(job_id) WHERE phase IS NULL;
CREATE INDEX launcher_installer_visible ON launcher_installer_jobs(job_id DESC) WHERE phase IS NOT NULL AND hidden=0;
