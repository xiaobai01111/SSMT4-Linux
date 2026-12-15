-- 工作区仅记录资源标识符。所属目录及可用性须由读取方核对受信任的工作区声明。
-- 与 valid_id 保持一致。SQLite 的 length 和 GLOB 在 NUL 处停止，必须单独排除。
CREATE TABLE remote_mod_queue (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    game TEXT NOT NULL CHECK (game <> ''),
    install_task INTEGER NOT NULL CHECK (install_task > 0),
    workspace TEXT NOT NULL CHECK (
        length(workspace) BETWEEN 1 AND 96 AND instr(workspace, char(0)) = 0
        AND workspace NOT GLOB '*[^a-z0-9_-]*'
        AND workspace NOT IN ('constructor','__proto__','prototype')
    ),
    provider TEXT NOT NULL CHECK (provider IN ('gamebanana','nexus')),
    item INTEGER NOT NULL CHECK (item > 0),
    file INTEGER NOT NULL CHECK (file > 0),
    name TEXT NOT NULL CHECK (name <> ''),
    phase TEXT NOT NULL CHECK (phase IN ('queued','downloading','cancelling','publishing')),
    UNIQUE (game,install_task,workspace,provider,item,file)
) STRICT;

-- V6 已冻结工作区。保留每个编号和阶段，不结算、不动采样，也不按当前声明重分配任务。
INSERT INTO remote_mod_queue(job_id,game,install_task,workspace,provider,item,file,name,phase)
SELECT job_id,game,install_task,workspace,provider,item,file,name,phase FROM remote_mod_jobs;
DROP TABLE remote_mod_jobs;
ALTER TABLE remote_mod_queue RENAME TO remote_mod_jobs;
